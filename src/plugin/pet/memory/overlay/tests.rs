use classicube_sys::{PackedCol_A, PackedCol_G, PackedCol_R};

use super::{
    super::{OBSERVE_DOWN, OBSERVE_RADIUS, OBSERVE_UP, Seen},
    *,
};
use crate::plugin::pet::memory::WALL_TTL;

fn cell(x: i32, y: i32, z: i32) -> Cell {
    Cell { x, y, z }
}

fn v(x: f32, y: f32, z: f32) -> Vec3 {
    Vec3 { x, y, z }
}

fn slab(min: (i32, i32, i32), max: (i32, i32, i32), step: u8) -> Slab {
    Slab {
        min: cell(min.0, min.1, min.2),
        max: cell(max.0, max.1, max.2),
        step,
    }
}

/// Fresh solid cells written straight into the memory. Perception is line of
/// sight, so observing an arbitrary shape would hide most of it; these tests are
/// about merging and drawing, not about what the pet can see (that lives in the
/// memory tests).
fn memory_with_solid(solid: &[(i32, i32, i32)]) -> Memory {
    let mut m = Memory::new();
    for &(x, y, z) in solid {
        m.cells.insert(cell(x, y, z), (Seen::Solid, 0.0));
    }
    m
}

/// Checkerboard of fresh walls filling the observed cylinder: never merges
/// along X, so every cell stays its own box.
fn checkerboard() -> Memory {
    let mut m = Memory::new();
    let center = cell(0, 1, 0);
    for dx in -OBSERVE_RADIUS..=OBSERVE_RADIUS {
        for dz in -OBSERVE_RADIUS..=OBSERVE_RADIUS {
            for dy in -OBSERVE_DOWN..=OBSERVE_UP {
                let c = cell(center.x + dx, center.y + dy, center.z + dz);
                if (c.x + c.y + c.z) % 2 == 0 {
                    m.cells.insert(c, (Seen::Solid, 0.0));
                }
            }
        }
    }
    m
}

#[test]
fn a_single_wall_becomes_one_box() {
    let m = memory_with_solid(&[(0, 1, 0)]);
    assert_eq!(
        visible_slabs(&m, v(0.5, 1.0, 0.5)),
        vec![slab((0, 1, 0), (1, 2, 1), STEPS - 1)]
    );
}

#[test]
fn adjacent_cells_merge_into_one_slab() {
    let m = memory_with_solid(&[(0, 1, 0), (1, 1, 0), (0, 1, 1), (1, 1, 1)]);
    assert_eq!(
        visible_slabs(&m, v(1.0, 1.5, 1.0)),
        vec![slab((0, 1, 0), (2, 2, 2), STEPS - 1)],
        "2x2 of the same freshness must collapse into a single box"
    );
}

#[test]
fn a_wall_column_merges_along_y() {
    let m = memory_with_solid(&[(0, 1, 0), (0, 2, 0), (0, 3, 0)]);
    assert_eq!(
        visible_slabs(&m, v(0.5, 2.0, 0.5)),
        vec![slab((0, 1, 0), (1, 4, 1), STEPS - 1)]
    );
}

#[test]
fn a_gap_splits_the_slab() {
    let m = memory_with_solid(&[(0, 1, 0), (2, 1, 0)]);
    assert_eq!(visible_slabs(&m, v(1.0, 1.5, 0.5)).len(), 2);
}

#[test]
fn different_freshness_steps_do_not_merge() {
    assert_ne!(step(1.0), step(0.1));
    assert_eq!(step(1.0), STEPS - 1);
    assert_eq!(step(0.0), 0);
}

#[test]
fn stale_walls_are_not_drawn() {
    let mut m = memory_with_solid(&[(0, 1, 0)]);
    m.advance(WALL_TTL + 0.1);
    assert!(
        visible_slabs(&m, v(0.5, 1.0, 0.5)).is_empty(),
        "forgotten walls must vanish from the overlay"
    );
}

#[test]
fn distant_cells_are_culled() {
    let m = memory_with_solid(&[(0, 1, 0)]);

    let far = visible_slabs(&m, v(0.5 + VIEW_RADIUS + 1.0, 1.0, 0.5));
    assert!(far.is_empty(), "cells past VIEW_RADIUS must not be drawn");

    let near = visible_slabs(&m, v(0.5 + VIEW_RADIUS - 1.0, 1.0, 0.5));
    assert_eq!(near.len(), 1, "cells inside VIEW_RADIUS must be drawn");
}

#[test]
fn the_render_list_is_never_overrun() {
    // A checkerboard never merges along X, so every remembered cell stays its
    // own box and the cap has to kick in.
    let m = checkerboard();

    let slabs = visible_slabs(&m, v(0.5, 1.0, 0.5));
    assert_eq!(slabs.len(), ID_COUNT);
}

#[test]
fn the_cap_keeps_the_nearest_slabs() {
    let center = v(0.5, 1.0, 0.5);
    let m = checkerboard();

    let mut all: Vec<f32> = merge(&m, center)
        .iter()
        .map(|s| dist2(s.middle(), center))
        .collect();
    all.sort_unstable_by(f32::total_cmp);

    let kept = visible_slabs(&m, center);
    assert_eq!(kept.len(), ID_COUNT);
    let limit = all[ID_COUNT - 1];
    for slab in &kept {
        assert!(
            dist2(slab.middle(), center) <= limit + 0.001,
            "every kept slab must be among the nearest ones"
        );
    }
}

#[test]
fn freshness_color_goes_green_to_orange() {
    let fresh = box_color(STEPS - 1);
    let old = box_color(0);

    assert_eq!(PackedCol_A(fresh), ALPHA);
    assert_eq!(PackedCol_A(old), ALPHA);
    assert!(PackedCol_G(fresh) > PackedCol_G(old), "fresh is greener");
    assert!(PackedCol_R(old) > PackedCol_R(fresh), "expiring is redder");
}

#[test]
fn the_path_is_drawn_before_the_walls() {
    let m = memory_with_solid(&[(0, 1, 0)]);
    let path = VecDeque::from([v(2.5, 1.0, 0.5), v(3.5, 1.0, 0.5)]);

    let boxes = boxes(&m, v(0.5, 1.0, 0.5), &path);
    assert_eq!(
        boxes[0],
        (cell(2, 1, 0), cell(3, 2, 1), PATH_COLOR),
        "path waypoints come first, one box per cell"
    );
    assert_eq!(boxes[1], (cell(3, 1, 0), cell(4, 2, 1), PATH_COLOR));
    assert_eq!(
        boxes[2],
        (cell(0, 1, 0), cell(1, 2, 1), box_color(STEPS - 1)),
        "walls follow the path"
    );
    assert_eq!(boxes.len(), 3);
}

#[test]
fn a_full_path_leaves_no_room_for_walls() {
    let m = memory_with_solid(&[(0, 1, 0)]);
    let path: VecDeque<Vec3> = std::iter::repeat(v(0.5, 1.0, 0.5)).take(ID_COUNT).collect();

    let boxes = boxes(&m, v(0.5, 1.0, 0.5), &path);
    assert_eq!(boxes.len(), ID_COUNT);
    assert!(
        boxes.iter().all(|b| b.2 == PATH_COLOR),
        "the path must survive the id cap"
    );
}
