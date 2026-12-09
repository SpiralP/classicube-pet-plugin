#[cfg(test)]
mod tests;

use std::collections::VecDeque;

use classicube_sys::{
    Blocks, CollideType, CollideType_COLLIDE_ICE, CollideType_COLLIDE_SLIPPERY_ICE,
    CollideType_COLLIDE_SOLID, Vec3, World, World_GetBlock,
};

/// Most the pet's feet may rise in one frame: one block, matching the
/// planner's `cell_successors` step-up rule.
pub const STEP_UP: f32 = 1.0;
/// Fall acceleration, blocks/sec^2. ClassiCube's player gravity is 0.08
/// blocks/tick^2 at 20 ticks/sec.
pub const FALL_GRAVITY: f32 = 0.08 * 20.0 * 20.0;
use pathfinding::prelude::astar;

pub const WALK_SPEED: f32 = 2.0; // blocks/sec
/// Degrees per second the pet turns its body and head toward the direction of
/// travel. A 90 degree corner at `WALK_SPEED` is turned in half a block, so
/// the pet reads as turning into the corner instead of snapping around it.
pub const TURN_RATE: f32 = 360.0;
pub const MAX_STEP_PER_FRAME: f32 = 0.9; // blocks; < 1 cell prevents tunneling on large delta
pub const MAX_FALL: i32 = 3; // cells
pub const MAX_PATH_DISTANCE: i32 = 64; // horizontal Manhattan cap before teleport fallback
pub const MAX_EXPLORED_NODES: usize = 20_000;

/// A grid cell. `y` is the **feet cell**: the pet's feet rest at world-y == `y`,
/// standing on the solid block at `y - 1`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct Cell {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

impl Cell {
    /// The cell containing world position `p`.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "ClassiCube world coordinates fit in i32"
    )]
    pub fn from_pos(p: Vec3) -> Self {
        Self {
            x: p.x.floor() as i32,
            y: p.y.floor() as i32,
            z: p.z.floor() as i32,
        }
    }
}

/// World-space waypoint centers for a cell path: cell centers in XZ, feet at
/// the cell's own floor level in Y.
#[expect(
    clippy::cast_precision_loss,
    reason = "world coordinates (< 65536) fit exactly in f32"
)]
pub fn waypoints(cells: &[Cell]) -> VecDeque<Vec3> {
    cells
        .iter()
        .map(|c| Vec3 {
            x: c.x as f32 + 0.5,
            y: c.y as f32,
            z: c.z as f32 + 0.5,
        })
        .collect()
}

/// Abstraction over the world's block grid for use by pathfinding logic.
/// `is_solid` must return `false` for out-of-bounds coordinates so callers
/// need not bounds-check before every call.
pub trait Grid {
    fn is_solid(&self, x: i32, y: i32, z: i32) -> bool;

    /// Whether the cell counts as a standable surface beneath a feet cell.
    /// Default: the cell itself is solid. Memory-backed grids override this to
    /// assume ground under cells the pet has not mapped.
    fn has_floor(&self, x: i32, y: i32, z: i32) -> bool {
        self.is_solid(x, y, z)
    }

    /// World-Y of the top face of the (assumed solid) block in cell (x, y, z).
    /// Default = full cube (`y + 1.0`). `WorldGrid` overrides with `Blocks.MaxBB[block].y`
    /// so slabs (0.5), snow (0.25), etc. sit at their true surface.
    fn surface_top(&self, _x: i32, y: i32, _z: i32) -> f32 {
        y as f32 + 1.0
    }

    /// World-Y of the surface the pet's feet rest on this frame, given its
    /// horizontal footprint `[min_x, max_x] x [min_z, max_z]` (world coords),
    /// its current `feet_y`, and the distance `drop` its feet fall this frame.
    ///
    /// Scans every cell column the footprint overlaps for the highest solid
    /// top in `feet_y - drop ..= feet_y + STEP_UP` -- so the pet climbs at most
    /// one block and only lands on ground it actually reached this frame -- and
    /// returns the **maximum** across columns, mirroring
    /// `Respawn_HighestSolidY` (World.c). Taking the max makes the pet step up
    /// as soon as its footprint reaches a higher block (no model-into-riser
    /// clip) and stay supported on a ledge until the footprint fully clears it.
    /// `None` when no column has anything to stand on in range: the pet keeps
    /// falling.
    ///
    /// A surface above the feet is a step up, accepted only when the body cell
    /// above the supporting block is clear. Otherwise a pet walking into a
    /// wall would climb it: the column it overlaps offers the wall's top as the
    /// highest surface, and each frame another block of the wall enters reach.
    /// The check is per column, so a footprint straddling a step and a wall can
    /// still clip the wall's corner.
    fn ground_surface_y(
        &self,
        min_x: f32,
        max_x: f32,
        min_z: f32,
        max_z: f32,
        feet_y: f32,
        drop: f32,
    ) -> Option<f32> {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "ClassiCube world coordinates fit in i32"
        )]
        let (cx0, cx1, cz0, cz1) = (
            min_x.floor() as i32,
            max_x.floor() as i32,
            min_z.floor() as i32,
            max_z.floor() as i32,
        );
        let lowest = feet_y - drop;
        let highest = feet_y + STEP_UP;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "ClassiCube world coordinates fit in i32"
        )]
        let (lo, hi) = (lowest.floor() as i32 - 1, highest.floor() as i32);

        let mut best: Option<f32> = None;
        for cx in cx0..=cx1 {
            for cz in cz0..=cz1 {
                if let Some(s) = (lo..=hi).rev().find_map(|cy| {
                    if !self.is_solid(cx, cy, cz) {
                        return None;
                    }
                    let top = self.surface_top(cx, cy, cz);
                    if top < lowest || top > highest {
                        return None;
                    }
                    // Stepping up: the pet's body would occupy the cell above
                    // the block it stands on, so a block stacked there is a
                    // wall, not a step.
                    if top > feet_y && self.is_solid(cx, cy + 1, cz) {
                        return None;
                    }
                    Some(top)
                }) {
                    best = Some(best.map_or(s, |b| b.max(s)));
                }
            }
        }
        best
    }
}

/// Result of one frame of gravity.
pub struct Fall {
    /// Feet height after this frame.
    pub y: f32,
    /// Fall velocity, blocks/sec (negative = down). Zero once grounded.
    pub vy: f32,
}

/// Apply gravity for one frame: accelerate, move the feet down by at most
/// `MAX_STEP_PER_FRAME` so a stalled frame can't tunnel through a floor, then
/// rest on the ground under the footprint. `vy` is <= 0 and is returned as 0
/// on landing.
#[expect(
    clippy::too_many_arguments,
    reason = "footprint, feet height, fall speed and frame delta are independent inputs"
)]
pub fn step_fall<G: Grid>(
    g: &G,
    min_x: f32,
    max_x: f32,
    min_z: f32,
    max_z: f32,
    feet_y: f32,
    vy: f32,
    delta: f32,
) -> Fall {
    let vy = vy - FALL_GRAVITY * delta;
    let drop = (-vy * delta).min(MAX_STEP_PER_FRAME);
    match g.ground_surface_y(min_x, max_x, min_z, max_z, feet_y, drop) {
        Some(surface) => Fall {
            y: surface,
            vy: 0.0,
        },
        None => Fall {
            y: feet_y - drop,
            vy,
        },
    }
}

fn is_passable<G: Grid>(g: &G, x: i32, y: i32, z: i32) -> bool {
    !g.is_solid(x, y, z)
}

/// True when the pet can stand in cell `c`: solid ground at `c.y - 1`, and
/// both the body cell (`c.y`) and headroom cell (`c.y + 1`) are passable.
pub fn can_stand<G: Grid>(g: &G, c: Cell) -> bool {
    g.has_floor(c.x, c.y - 1, c.z)
        && is_passable(g, c.x, c.y, c.z)
        && is_passable(g, c.x, c.y + 1, c.z)
}

/// The first standable cell around `owner`: where a teleporting pet lands so
/// it appears beside the player instead of inside them. Flattest first, then
/// one up, then one down. Falls back to `owner`'s own cell when every
/// neighbour is blocked (a player boxed into a 1-wide hole still gets a pet).
pub fn beside<G: Grid>(g: &G, owner: Cell) -> Cell {
    const DIRS: [(i32, i32); 8] = [
        (1, 0),
        (-1, 0),
        (0, 1),
        (0, -1),
        (1, 1),
        (1, -1),
        (-1, 1),
        (-1, -1),
    ];
    for dy in [0, 1, -1] {
        for (dx, dz) in DIRS {
            let c = Cell {
                x: owner.x + dx,
                y: owner.y + dy,
                z: owner.z + dz,
            };
            if can_stand(g, c) {
                return c;
            }
        }
    }
    owner
}

/// Snap `c` down to the nearest standable cell within `MAX_FALL`, or return
/// `None` if no such cell exists.
///
/// A continuous feet position floored into a partial block (slab at `N+0.5`,
/// snow at `N+0.25`, etc.) lands `cell.y == N` -- inside that solid block, not
/// the air cell above it. If the cell is solid, bump it up one so the partial
/// block becomes the `cell.y - 1` support, exactly like a full block.
fn snap_to_ground<G: Grid>(g: &G, c: Cell) -> Option<Cell> {
    // A feet_y = N + frac (0 < frac < 1) floors to N -- the block's own cell,
    // not the standable cell above it. Bump up so can_stand sees the right
    // cell. Full blocks put feet at an integer y, which floors correctly (no
    // bump needed). A block's MaxBB.y is always <= 1, so one step is enough.
    let c = if g.is_solid(c.x, c.y, c.z) {
        Cell { y: c.y + 1, ..c }
    } else {
        c
    };
    if can_stand(g, c) {
        return Some(c);
    }
    for dy in 1..=MAX_FALL {
        let candidate = Cell {
            x: c.x,
            y: c.y - dy,
            z: c.z,
        };
        if can_stand(g, candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Return standable neighbors of `c` for A*. For each of the 4 orthogonal
/// horizontal directions, find the first standable `y'` searching from
/// step-up (+1) down to `MAX_FALL` below the current y.
pub fn cell_successors<G: Grid>(g: &G, c: Cell) -> Vec<(Cell, u32)> {
    const DIRS: [(i32, i32); 4] = [(1, 0), (-1, 0), (0, 1), (0, -1)];
    let mut out = Vec::new();

    for (dx, dz) in DIRS {
        let tx = c.x + dx;
        let tz = c.z + dz;

        // Flat first, then step up, then fall; stop at the first standable y.
        // Flat must come before step-up: on a memory grid every unmapped cell
        // counts as standable, so trying step-up first would plan a staircase
        // into the sky instead of walking along the ground.
        for dy in (0..=1).chain((-MAX_FALL..=-1).rev()) {
            // Stepping up: the source also needs headroom at y+2 so the pet's
            // head clears the ceiling while lifting.
            if dy == 1 && !is_passable(g, c.x, c.y + 2, c.z) {
                continue;
            }
            // Falling: the body descends the target column, so every cell it
            // sweeps through must be free. Without this the planner drops the
            // pet through a solid floor into whatever cave is below it.
            if dy < 0 && !(c.y + dy + 2..=c.y + 1).all(|y| is_passable(g, tx, y, tz)) {
                continue;
            }

            let ty = c.y + dy;
            let target = Cell {
                x: tx,
                y: ty,
                z: tz,
            };
            if can_stand(g, target) {
                // Prefer flat routes; add a small vertical penalty so A* avoids
                // unnecessary climbing or falling.
                let cost = 10 + 4 * dy.unsigned_abs();
                out.push((target, cost));
                break;
            }
        }
    }

    out
}

/// Compute an A* path from `start` to `goal` using the given grid. Both
/// endpoints are snapped to standable ground first. Returns `None` when
/// there is no path, the endpoints can't be grounded, or the search exceeds
/// `max_explored` node expansions (teleport-fallback signal).
///
/// Returns the full cell path including both endpoints.
pub fn find_path<G: Grid>(
    g: &G,
    start: Cell,
    goal: Cell,
    max_explored: usize,
) -> Option<Vec<Cell>> {
    let start = snap_to_ground(g, start)?;
    let goal = snap_to_ground(g, goal)?;

    if start == goal {
        return Some(vec![start]);
    }

    let mut explored = 0usize;

    astar(
        &start,
        |&c| {
            if explored >= max_explored {
                return Vec::new();
            }
            explored += 1;
            cell_successors(g, c)
        },
        |&c| {
            let dx = (c.x - goal.x).unsigned_abs();
            let dz = (c.z - goal.z).unsigned_abs();
            10 * (dx + dz)
        },
        |&c| c == goal,
    )
    .map(|(path, _)| path)
}

/// Result of a single `step_walk` call.
///
/// ClassiCube draws an entity with two independent rotations (see
/// `Entity_GetTransform` + `Model.c`): the whole model is rotated by `RotY`
/// (the **body** yaw), and head parts get an extra `Yaw - RotY` so the head's
/// absolute facing is `Yaw`. While walking both turn toward the direction of
/// travel, each eased at `TURN_RATE` so corners read as the pet turning rather
/// than snapping.
pub struct WalkResult {
    /// XZ advanced toward the next waypoint; **Y is left equal to the input
    /// `position.y`** -- the caller is responsible for snapping feet to the
    /// block surface via `Grid::ground_surface_y`.
    pub position: Vec3,
    /// `entity.Pitch` -- head pitch, eased toward level.
    pub head_pitch: f32,
    /// `entity.Yaw` -- head yaw, eased toward the direction of travel.
    pub head_yaw: f32,
    /// `entity.RotY` -- body yaw, eased toward the direction of travel.
    pub body_yaw: f32,
}

/// The yaw that faces horizontal direction `(dx, dz)`.
///
/// Matches ClassiCube's `Vec3_GetDirVector` convention (`Vectors.c`): for a
/// facing of `(x, z)` it computes `x = sin(yaw)`, `z = -cos(yaw)`, so the yaw
/// that points along `(dx, dz)` is `atan2(dx, -dz)`. The `-dz` is what makes +Z
/// face yaw 180 (forward) rather than 0 (backward).
fn facing_yaw(dx: f32, dz: f32) -> f32 {
    dx.atan2(-dz).to_degrees()
}

/// The pitch that tilts toward vertical delta `dy` over horizontal distance
/// `horiz`. ClassiCube's dir vector has `y = -sin(pitch)` with horizontal
/// magnitude `cos(pitch)`, so `pitch = atan2(-dy, horiz)`: a goal below (dy < 0)
/// yields positive pitch (looking down), a goal above yields negative (up).
fn facing_pitch(dy: f32, horiz: f32) -> f32 {
    (-dy).atan2(horiz).to_degrees()
}

/// Ease `from` toward `to` by at most `max_step` degrees along the shorter way
/// around the circle.
fn turn_toward(from: f32, to: f32, max_step: f32) -> f32 {
    let delta = (to - from + 180.0).rem_euclid(360.0) - 180.0;
    from + delta.clamp(-max_step, max_step)
}

/// The `(pitch, yaw)` that aims from `from` at `target`, in the convention
/// above. `None` when both points coincide (the direction is undefined).
pub(super) fn aim_at(from: Vec3, target: Vec3) -> Option<(f32, f32)> {
    let (dx, dy, dz) = (target.x - from.x, target.y - from.y, target.z - from.z);
    let horiz = (dx * dx + dz * dz).sqrt();
    (horiz > f32::EPSILON || dy.abs() > f32::EPSILON)
        .then(|| (facing_pitch(dy, horiz), facing_yaw(dx, dz)))
}

/// Advance `position` horizontally toward the front of `path` over one frame
/// of `delta` seconds, popping reached waypoints. Caps the per-frame move to
/// `MAX_STEP_PER_FRAME` so a stalled frame can't tunnel through walls.
///
/// **Y is not written.** The returned `position.y` equals the input. The
/// caller is responsible for the vertical motion via `step_fall`; this keeps
/// the pet on top of steps and partial blocks instead of gliding diagonally
/// through block corners.
///
/// Turns the **body** (`body_yaw` -> `entity.RotY`) and the **head**
/// (`head_yaw` -> `entity.Yaw`) toward the direction of travel, each eased by
/// at most `TURN_RATE * delta` degrees along the shorter way around the
/// circle, and levels the head pitch (`head_pitch`) the same way. A frame that
/// leaves the pet standing in the same horizontal direction (a purely-vertical
/// waypoint, an empty path) leaves the angles at the passed-in current values.
pub fn step_walk(
    position: Vec3,
    current_pitch: f32,
    current_yaw: f32,
    current_body_yaw: f32,
    path: &mut VecDeque<Vec3>,
    delta: f32,
) -> WalkResult {
    let mut pos = position;
    let mut travel: Option<f32> = None;
    let mut budget = (WALK_SPEED * delta).min(MAX_STEP_PER_FRAME);

    while budget > f32::EPSILON {
        let Some(&target) = path.front() else { break };

        let dx = target.x - pos.x;
        let dz = target.z - pos.z;
        let horiz = (dx * dx + dz * dz).sqrt();

        if horiz < f32::EPSILON {
            // No horizontal component (duplicate or purely-vertical waypoint);
            // pop without consuming budget. Y is owned by the ground snap.
            path.pop_front();
            continue;
        }

        travel = Some(facing_yaw(dx, dz));
        if horiz <= budget {
            // Reach this waypoint and snap XZ to it.
            pos.x = target.x;
            pos.z = target.z;
            budget -= horiz;
            path.pop_front();
        } else {
            // Partial move toward waypoint (XZ only).
            let t = budget / horiz;
            pos.x += dx * t;
            pos.z += dz * t;
            break;
        }
    }

    let step = TURN_RATE * delta;
    let (head_pitch, head_yaw, body_yaw) = match travel {
        Some(travel) => (
            turn_toward(current_pitch, 0.0, step),
            turn_toward(current_yaw, travel, step).rem_euclid(360.0),
            turn_toward(current_body_yaw, travel, step).rem_euclid(360.0),
        ),
        None => (current_pitch, current_yaw, current_body_yaw),
    };

    WalkResult {
        position: pos,
        head_pitch,
        head_yaw,
        body_yaw,
    }
}

// ---------------------------------------------------------------------------
// FFI-backed real-world grid -- NOT test-reachable.
// WorldGrid reads ClassiCube's extern statics (World, Blocks) and calls
// World_GetBlock; --gc-sections drops all of this from the test binary because
// nothing reachable from #[test] ever calls these functions.
// ---------------------------------------------------------------------------

/// A `Grid` implementation backed by ClassiCube's live world data.
pub struct WorldGrid;

impl Grid for WorldGrid {
    fn is_solid(&self, x: i32, y: i32, z: i32) -> bool {
        // SAFETY: World and Blocks are valid ClassiCube globals. Bounds check
        // prevents World_GetBlock from panicking on out-of-range coordinates.
        // ICE and SLIPPERY_ICE are stored as COLLIDE_SOLID in Blocks.Collide
        // (ClassiCube's Block.c normalises them), so one comparison suffices.
        unsafe {
            if x < 0 || y < 0 || z < 0 || x >= World.Width || y >= World.Height || z >= World.Length
            {
                return false;
            }
            let id = World_GetBlock(x, y, z);
            if id == 0 {
                return false;
            }

            let c = Blocks.Collide[id as usize] as CollideType;
            c == CollideType_COLLIDE_SOLID
                || c == CollideType_COLLIDE_ICE
                || c == CollideType_COLLIDE_SLIPPERY_ICE
        }
    }

    fn surface_top(&self, x: i32, y: i32, z: i32) -> f32 {
        // SAFETY: ground_surface_y only calls surface_top for cells where
        // is_solid returned true, so (x,y,z) is already bounds-checked and
        // non-air. Mirrors ClassiCube Entity.c spawn logic: feet rest at
        // cell_y + Blocks.MaxBB[block].y (slabs = 0.5, snow = 0.25, etc.).
        unsafe { y as f32 + Blocks.MaxBB[World_GetBlock(x, y, z) as usize].y }
    }
}

/// Returns `true` when the world is loaded and it is safe to call
/// `World_GetBlock`.
pub fn world_is_loaded() -> bool {
    // SAFETY: World is a valid global.
    unsafe { World.Loaded != 0 }
}
