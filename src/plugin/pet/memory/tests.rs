use std::{cell::RefCell, collections::HashSet};

use super::*;
use crate::plugin::pet::pathfind::{MAX_EXPLORED_NODES, find_path};

fn cell(x: i32, y: i32, z: i32) -> Cell {
    Cell { x, y, z }
}

/// Cells touched by one all-round scan.
fn scan_len() -> usize {
    ((2 * OBSERVE_RADIUS + 1).pow(2) * (OBSERVE_DOWN + OBSERVE_UP + 1)) as usize
}

/// Observe from `center` in every direction. The cones are offset so no integer
/// cell direction sits exactly on a cone edge; tests that are not about the
/// field of view want the whole cylinder seen.
fn observe_all(m: &mut Memory, center: Cell, sample: impl Fn(i32, i32, i32) -> bool) {
    for yaw in [22.5, 67.5, 112.5, 157.5, 202.5, 247.5, 292.5, 337.5] {
        m.observe_area(center, yaw, &sample);
    }
}

/// A memory observed from each of `spots` (as a pet that walked between them):
/// solid floor at `y == 0` everywhere, plus the given solid cells.
fn room_with_walls(spots: &[Cell], walls: &[(i32, i32, i32)]) -> Memory {
    let walls: HashSet<(i32, i32, i32)> = walls.iter().copied().collect();
    let mut m = Memory::new();
    for &spot in spots {
        observe_all(&mut m, spot, |x, y, z| y == 0 || walls.contains(&(x, y, z)));
    }
    m
}

/// A 2-high wall: too tall to climb, so a route must go around it.
const WALL: [(i32, i32, i32); 2] = [(2, 1, 2), (2, 2, 2)];
/// The pet's start, plus one step aside so the wall's shadow does not hide the
/// goal and the way around it.
const SPOTS: [Cell; 2] = [Cell { x: 0, y: 1, z: 2 }, Cell { x: 0, y: 1, z: 0 }];

// ---------------------------------------------------------------------------
// observation + decay
// ---------------------------------------------------------------------------

#[test]
fn observe_solid_then_air_flips_state() {
    let mut m = Memory::new();
    let c = cell(0, 1, 0);
    observe_all(&mut m, c, |_, _, _| true);
    assert!(m.is_wall(c));
    assert!(!m.is_air(c));

    m.advance(OBSERVE_INTERVAL);
    observe_all(&mut m, c, |_, _, _| false);
    assert!(!m.is_wall(c));
    assert!(m.is_air(c));
}

#[test]
fn wall_expires_after_ttl() {
    let mut m = Memory::new();
    let c = cell(0, 1, 0);
    observe_all(&mut m, c, |_, _, _| true);
    m.advance(WALL_TTL - 0.1);
    assert!(m.is_wall(c));
    m.advance(0.2);
    assert!(!m.is_wall(c));
    assert!(
        !m.is_air(c),
        "forgotten cells are unknown, not remembered air"
    );
}

#[test]
fn reobservation_refreshes_timestamp() {
    let mut m = Memory::new();
    let c = cell(0, 1, 0);
    observe_all(&mut m, c, |_, _, _| true);
    m.advance(40.0);
    observe_all(&mut m, c, |_, _, _| true);
    m.advance(WALL_TTL - 0.1); // 59.9 s since the refresh
    assert!(m.is_wall(c));
    m.advance(0.2);
    assert!(!m.is_wall(c));
}

#[test]
fn sweep_drops_only_stale_entries() {
    let mut m = Memory::new();
    let near = cell(0, 1, 0);
    let far = cell(100, 1, 0);
    // All air: nothing occludes, so every cell of the cylinder is seen.
    observe_all(&mut m, near, |_, _, _| false);
    m.advance(50.0);
    observe_all(&mut m, far, |_, _, _| false); // disjoint cylinder
    assert_eq!(m.cells.len(), 2 * scan_len());

    m.advance(WALL_TTL - 50.0 + 0.1); // first scan is now stale
    m.sweep();

    assert_eq!(
        m.cells.len(),
        scan_len(),
        "only the stale scan is reclaimed"
    );
    assert!(!m.cells.contains_key(&near));
    assert!(m.is_air(far));
    assert!(!m.sweep_due());
}

#[test]
fn observe_area_covers_exact_cylinder() {
    let mut m = Memory::new();
    m.advance(1.0);
    let center = cell(10, 20, 30);
    // Line-of-sight rays re-sample cells, so count each sampled cell once.
    let seen = RefCell::new(HashSet::new());
    observe_all(&mut m, center, |x, y, z| {
        seen.borrow_mut().insert((x, y, z));
        false
    });
    let seen = seen.into_inner();

    assert_eq!(seen.len(), scan_len());
    for &(x, y, z) in &seen {
        assert!((x - center.x).abs() <= OBSERVE_RADIUS, "x out of cylinder");
        assert!((z - center.z).abs() <= OBSERVE_RADIUS, "z out of cylinder");
        assert!(
            (center.y - OBSERVE_DOWN..=center.y + OBSERVE_UP).contains(&y),
            "y out of band"
        );
    }

    assert!(!m.observe_due(), "scan schedule is pushed out");
    m.advance(OBSERVE_INTERVAL);
    assert!(m.observe_due());
}

#[test]
fn observe_area_only_sees_the_fov_cone() {
    let mut m = Memory::new();
    // Yaw 90 faces +X: forward is (sin 90, -cos 90) = (1, 0).
    m.observe_area(cell(0, 1, 0), 90.0, |_, _, _| false);

    assert!(m.is_air(cell(4, 1, 0)), "straight ahead is seen");
    assert!(
        m.is_air(cell(4, 1, 3)),
        "37 degrees off the axis is in view"
    );
    assert!(m.is_air(cell(0, 4, 0)), "the column it stands in");
    assert!(!m.is_air(cell(3, 1, 4)), "53 degrees off is out of view");
    assert!(!m.is_air(cell(-4, 1, 0)), "nothing behind the pet");
}

#[test]
fn observe_area_follows_the_facing() {
    let mut m = Memory::new();
    let center = cell(0, 1, 0);

    m.observe_area(center, 0.0, |_, _, _| false);
    assert!(m.is_air(cell(0, 1, -4)), "yaw 0 faces -Z");
    assert!(!m.is_air(cell(0, 1, 4)), "yaw 0 is blind to +Z");

    m.clear();
    m.observe_area(center, 180.0, |_, _, _| false);
    assert!(m.is_air(cell(0, 1, 4)), "yaw 180 faces +Z");
    assert!(!m.is_air(cell(0, 1, -4)));
}

#[test]
fn observe_area_does_not_see_through_walls() {
    let mut m = Memory::new();
    let center = cell(0, 1, 0);
    let wall = cell(2, 1, 0);
    let behind = cell(3, 1, 0);
    observe_all(&mut m, center, |x, y, z| {
        (x, y, z) == (wall.x, wall.y, wall.z)
    });

    assert!(m.is_wall(wall), "the wall itself is seen");
    assert!(!m.is_wall(behind), "a wall hides what is behind it");
    assert!(
        !m.is_air(behind),
        "hidden cells stay unknown, not remembered as air"
    );
    assert!(m.is_air(cell(3, 1, 2)), "sight goes around the wall");
}

#[test]
fn a_visible_wall_face_is_remembered_whole() {
    // Wall face at x == 2, z == 0..=3, two high, seen from (0, 1, 0). The
    // farther cells are only grazed by their own center ray, so the seen-air
    // neighbour rule has to remember the whole face.
    let wall: Vec<(i32, i32, i32)> = (0..=3).flat_map(|z| [(2, 1, z), (2, 2, z)]).collect();
    let mut m = Memory::new();
    observe_all(&mut m, cell(0, 1, 0), |x, y, z| wall.contains(&(x, y, z)));

    for &(x, y, z) in &wall {
        assert!(m.is_wall(cell(x, y, z)), "({x}, {y}, {z}) not remembered");
    }
}

#[test]
fn a_wall_behind_a_wall_stays_unknown() {
    let mut m = Memory::new();
    observe_all(&mut m, cell(0, 1, 0), |x, y, _| {
        (x == 2 || x == 3) && y == 1
    });

    assert!(m.is_wall(cell(2, 1, 0)));
    assert!(
        !m.is_wall(cell(3, 1, 0)) && !m.is_air(cell(3, 1, 0)),
        "the second wall layer is hidden by the first"
    );
}

#[test]
fn clear_forgets_everything() {
    let mut m = Memory::new();
    let c = cell(0, 1, 0);
    observe_all(&mut m, c, |_, _, _| true);
    m.clear();
    assert!(!m.is_wall(c));
    assert!(m.cells.is_empty());
}

// ---------------------------------------------------------------------------
// MemoryGrid policy
// ---------------------------------------------------------------------------

#[test]
fn memory_grid_only_walks_mapped_air() {
    let mut m = Memory::new();
    let center = cell(0, 1, 0);
    let wall = cell(2, 1, 0);
    observe_all(&mut m, center, |x, y, z| {
        (x, y, z) == (wall.x, wall.y, wall.z)
    });
    let g = MemoryGrid(&m);

    // Remembered wall: blocks the body, and is a valid floor.
    assert!(g.is_solid(wall.x, wall.y, wall.z));
    assert!(g.has_floor(wall.x, wall.y, wall.z));

    // Seen air at feet level: passable, but not a floor (a remembered hole).
    assert!(!g.is_solid(center.x, center.y, center.z));
    assert!(!g.has_floor(center.x, center.y, center.z));

    // Unmapped cell: not walkable, but assumed to have ground -- the pet will
    // not plan through it, and does not treat it as a pit either.
    assert!(g.is_solid(500, 1, 500));
    assert!(g.has_floor(500, 1, 500));
}

// ---------------------------------------------------------------------------
// planner over MemoryGrid
// ---------------------------------------------------------------------------

#[test]
fn planner_routes_around_remembered_wall() {
    let m = room_with_walls(&SPOTS, &WALL);
    let path = find_path(
        &MemoryGrid(&m),
        cell(0, 1, 2),
        cell(4, 1, 2),
        MAX_EXPLORED_NODES,
    )
    .expect("expected a path around the remembered wall");

    assert!(
        !path.iter().any(|c| (c.x, c.z) == (2, 2)),
        "path must not cross the remembered wall: {path:?}"
    );
}

#[test]
fn forgotten_wall_opens_the_direct_route() {
    let mut m = room_with_walls(&SPOTS, &WALL);
    // Forget everything, then re-observe the start with the wall gone: the wall
    // cells are now seen as air, so the direct route opens.
    m.advance(WALL_TTL + 0.1);
    observe_all(&mut m, cell(0, 1, 2), |_, y, _| y == 0);

    let path = find_path(
        &MemoryGrid(&m),
        cell(0, 1, 2),
        cell(4, 1, 2),
        MAX_EXPLORED_NODES,
    )
    .expect("expected a path");

    // 4 moves for a Manhattan distance of 4 == a straight line along z = 2.
    assert_eq!(path.len(), 5, "expected the direct route: {path:?}");
    assert!(path.iter().all(|c| c.z == 2 && c.y == 1), "{path:?}");
}

#[test]
fn planner_refuses_unmapped_ground() {
    // Nothing seen at all: no ground to plan over.
    let m = Memory::new();
    assert!(
        find_path(
            &MemoryGrid(&m),
            cell(0, 1, 0),
            cell(4, 1, 4),
            MAX_EXPLORED_NODES
        )
        .is_none(),
        "unmapped ground is not walkable"
    );

    // Goal outside the mapped disc: unreachable, so the follow loop plans to
    // the frontier instead. A goal inside it still works.
    let m = room_with_walls(&[cell(2, 1, 2)], &[]);
    let g = MemoryGrid(&m);
    assert!(
        find_path(&g, cell(2, 1, 2), cell(20, 1, 2), MAX_EXPLORED_NODES).is_none(),
        "the goal is beyond known space"
    );
    assert!(
        find_path(&g, cell(2, 1, 2), cell(6, 1, 2), MAX_EXPLORED_NODES).is_some(),
        "a mapped goal is reachable"
    );
}

#[test]
fn remembered_pit_is_not_a_floor() {
    // Hole at (5, 5): the whole observed band there is air, so the pet knows
    // it cannot stand above it and cannot climb out if it went in.
    let mut m = Memory::new();
    observe_all(&mut m, cell(5, 1, 5), |x, y, z| {
        if (x, z) == (5, 5) { false } else { y == 0 }
    });
    let g = MemoryGrid(&m);
    assert!(
        !g.has_floor(5, 0, 5),
        "seen air under the rim is not a floor"
    );

    let path = find_path(&g, cell(0, 1, 5), cell(10, 1, 5), MAX_EXPLORED_NODES)
        .expect("expected a path around the pit");
    assert!(
        !path.iter().any(|c| (c.x, c.z) == (5, 5)),
        "path must not enter the pit: {path:?}"
    );
}
