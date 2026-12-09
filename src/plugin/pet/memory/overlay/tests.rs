use classicube_sys::{PackedCol_A, PackedCol_G, PackedCol_R};

use super::{super::Seen, *};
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

/// Checkerboard of fresh walls spanning `radius` cells around the origin: never
/// merges, so every cell stays its own box.
fn checkerboard(radius: i32) -> Memory {
    let mut m = Memory::new();
    for x in -radius..=radius {
        for y in -radius..=radius {
            for z in -radius..=radius {
                if (x + y + z) % 2 == 0 {
                    m.cells.insert(cell(x, y, z), (Seen::Solid, 0.0));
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
        merge(&m, v(0.5, 1.0, 0.5)),
        vec![slab((0, 1, 0), (1, 2, 1), STEPS - 1)]
    );
}

#[test]
fn adjacent_cells_merge_into_one_slab() {
    let m = memory_with_solid(&[(0, 1, 0), (1, 1, 0), (0, 1, 1), (1, 1, 1)]);
    assert_eq!(
        merge(&m, v(1.0, 1.5, 1.0)),
        vec![slab((0, 1, 0), (2, 2, 2), STEPS - 1)],
        "2x2 of the same freshness must collapse into a single box"
    );
}

#[test]
fn a_wall_column_merges_along_y() {
    let m = memory_with_solid(&[(0, 1, 0), (0, 2, 0), (0, 3, 0)]);
    assert_eq!(
        merge(&m, v(0.5, 2.0, 0.5)),
        vec![slab((0, 1, 0), (1, 4, 1), STEPS - 1)]
    );
}

#[test]
fn a_gap_splits_the_slab() {
    let m = memory_with_solid(&[(0, 1, 0), (2, 1, 0)]);
    assert_eq!(merge(&m, v(1.0, 1.5, 0.5)).len(), 2);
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
        merge(&m, v(0.5, 1.0, 0.5)).is_empty(),
        "forgotten walls must vanish from the overlay"
    );
}

#[test]
fn distant_cells_are_culled() {
    let m = memory_with_solid(&[(0, 1, 0)]);

    let far = merge(&m, v(0.5 + VIEW_RADIUS + 1.0, 1.0, 0.5));
    assert!(far.is_empty(), "cells past VIEW_RADIUS must not be drawn");

    let near = merge(&m, v(0.5 + VIEW_RADIUS - 1.0, 1.0, 0.5));
    assert_eq!(near.len(), 1, "cells inside VIEW_RADIUS must be drawn");
}

#[test]
fn the_vertex_list_is_never_overrun() {
    // Every remembered cell stays its own box here, so the vertex budget has
    // to kick in.
    let m = checkerboard(13);
    let center = v(0.5, 1.0, 0.5);

    let verts = vertices(&m, center, &VecDeque::new(), center);
    assert_eq!(verts.len(), MAX_BOXES * VERTICES_PER_BOX);
}

#[test]
fn the_cap_keeps_the_nearest_boxes() {
    let center = v(0.5, 1.0, 0.5);
    let m = checkerboard(13);

    let mut all: Vec<f32> = merge(&m, center)
        .iter()
        .map(|s| dist2(middle(s.min, s.max), center))
        .collect();
    all.sort_unstable_by(f32::total_cmp);

    let kept = capped(boxes(&m, center, &VecDeque::new()), center);
    assert_eq!(kept.len(), MAX_BOXES);
    let limit = all[MAX_BOXES - 1];
    for (min, max, _) in &kept {
        assert!(
            dist2(middle(*min, *max), center) <= limit + 0.001,
            "every kept box must be among the nearest ones"
        );
    }
}

#[test]
fn boxes_are_drawn_back_to_front() {
    let m = memory_with_solid(&[(0, 1, 0), (0, 1, 10)]);
    let eye = v(0.5, 1.5, 0.5);

    let verts = vertices(&m, eye, &VecDeque::new(), eye);
    assert_eq!(verts.len(), 2 * VERTICES_PER_BOX);
    assert!(
        verts[0].z > 5.0,
        "the far box must be streamed first so it blends underneath"
    );
    assert!(verts[VERTICES_PER_BOX].z < 5.0);
}

#[test]
fn a_box_draws_six_faces_around_its_cell() {
    let mut verts = Vec::new();
    let color = box_color(STEPS - 1);
    push_faces(&mut verts, cell(1, 2, 3), cell(2, 3, 4), color);

    assert_eq!(verts.len(), VERTICES_PER_BOX);
    for vert in &verts {
        assert_eq!(vert.Col, color);
        assert!((1.0 - FACE_OFFSET..=2.0 + FACE_OFFSET).contains(&vert.x));
        assert!((2.0 - FACE_OFFSET..=3.0 + FACE_OFFSET).contains(&vert.y));
        assert!((3.0 - FACE_OFFSET..=4.0 + FACE_OFFSET).contains(&vert.z));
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
fn the_path_sits_on_the_floor_the_cells_stand_on() {
    let m = memory_with_solid(&[(0, 1, 0)]);
    let path = VecDeque::from([v(2.5, 1.0, 0.5), v(3.5, 1.0, 0.5)]);

    let boxes = boxes(&m, v(0.5, 1.0, 0.5), &path);
    assert_eq!(
        boxes[0],
        (cell(2, 0, 0), cell(3, 1, 1), PATH_COLOR),
        "path waypoints come first, one box per cell, one block lower"
    );
    assert_eq!(boxes[1], (cell(3, 0, 0), cell(4, 1, 1), PATH_COLOR));
    assert_eq!(
        boxes[2],
        (cell(0, 1, 0), cell(1, 2, 1), box_color(STEPS - 1)),
        "walls follow the path"
    );
    assert_eq!(boxes.len(), 3);
}

#[test]
fn the_path_draws_after_the_memory_boxes() {
    let m = memory_with_solid(&[(0, 1, 0)]);
    let path = VecDeque::from([v(9.5, 1.0, 0.5)]);

    let drawn = capped(boxes(&m, v(0.5, 1.0, 0.5), &path), v(0.5, 1.0, 0.5));
    assert_eq!(
        drawn.last().map(|b| b.2),
        Some(PATH_COLOR),
        "the path blends on top of the floor slab it coincides with"
    );
}
