use std::collections::HashSet;

use classicube_sys::{PackedCol_A, PackedCol_G, PackedCol_R};

use super::*;
use crate::plugin::pet::memory::WALL_TTL;

fn cell(x: i32, y: i32, z: i32) -> Cell {
    Cell { x, y, z }
}

fn v(x: f32, y: f32, z: f32) -> Vec3 {
    Vec3 { x, y, z }
}

/// Memory observed from the origin with exactly `solid` reported solid.
fn memory_with_solid(solid: &[(i32, i32, i32)]) -> Memory {
    let solid: HashSet<_> = solid.iter().copied().collect();
    let mut m = Memory::new();
    m.observe_area(cell(0, 1, 0), move |x, y, z| solid.contains(&(x, y, z)));
    m
}

#[test]
fn single_cell_emits_six_faces() {
    let m = memory_with_solid(&[(0, 1, 0)]);
    let mut out = Vec::new();
    build_cells(&m, v(0.5, 1.0, 0.5), &mut out);

    assert_eq!(out.len(), VERTS_PER_CELL);
    for vert in &out {
        assert!(
            (-EXPAND..=1.0 + EXPAND).contains(&vert.x),
            "x out of the expanded cell: {}",
            vert.x
        );
        assert!(
            (1.0 - EXPAND..=2.0 + EXPAND).contains(&vert.y),
            "y out of the expanded cell: {}",
            vert.y
        );
        assert!(
            (-EXPAND..=1.0 + EXPAND).contains(&vert.z),
            "z out of the expanded cell: {}",
            vert.z
        );
    }
}

#[test]
fn adjacent_cells_hide_the_shared_face() {
    let m = memory_with_solid(&[(0, 1, 0), (1, 1, 0)]);
    let mut out = Vec::new();
    build_cells(&m, v(0.5, 1.0, 0.5), &mut out);

    // 6 faces each, minus the shared pair.
    assert_eq!(out.len(), 10 * VERTS_PER_FACE);
}

#[test]
fn stale_walls_are_not_drawn() {
    let mut m = memory_with_solid(&[(0, 1, 0)]);
    m.advance(WALL_TTL + 0.1);
    let mut out = Vec::new();
    build_cells(&m, v(0.5, 1.0, 0.5), &mut out);
    assert!(
        out.is_empty(),
        "forgotten walls must vanish from the overlay"
    );
}

#[test]
fn distant_cells_are_culled() {
    let m = memory_with_solid(&[(0, 1, 0)]);
    let mut out = Vec::new();

    build_cells(&m, v(0.5 + VIEW_RADIUS + 1.0, 1.0, 0.5), &mut out);
    assert!(out.is_empty(), "cells past VIEW_RADIUS must not be drawn");

    build_cells(&m, v(0.5 + VIEW_RADIUS - 1.0, 1.0, 0.5), &mut out);
    assert!(!out.is_empty(), "cells inside VIEW_RADIUS must be drawn");
}

#[test]
fn freshness_color_goes_green_to_orange() {
    let fresh = freshness_color(1.0);
    let old = freshness_color(0.01);

    assert_eq!(PackedCol_A(fresh), ALPHA);
    assert_eq!(PackedCol_A(old), ALPHA);
    assert!(PackedCol_G(fresh) > PackedCol_G(old), "fresh is greener");
    assert!(PackedCol_R(old) > PackedCol_R(fresh), "expiring is redder");
}
