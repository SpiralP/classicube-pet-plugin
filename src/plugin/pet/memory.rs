#[cfg(test)]
mod tests;

pub(super) mod overlay;

use std::collections::{HashMap, HashSet};

use super::pathfind::{Cell, Grid};

/// Seconds a seen cell stays remembered before it is forgotten and must be
/// re-observed.
pub const WALL_TTL: f32 = 60.0;
/// Seconds between local scans.
pub const OBSERVE_INTERVAL: f32 = 0.25;
/// Seconds between stale-entry sweeps (memory reclamation only; expiry itself
/// is lazy).
pub const SWEEP_INTERVAL: f32 = 10.0;
/// Half-extent of the scanned cylinder in X/Z.
pub const OBSERVE_RADIUS: i32 = 12;
/// Cells scanned below the pet's feet cell.
pub const OBSERVE_DOWN: i32 = 2;
/// Cells scanned above the pet's feet cell.
pub const OBSERVE_UP: i32 = 3;
/// Horizontal field of view of the pet's perception, in degrees. It only maps
/// what it faces; the column it stands in is always in view.
pub const FOV_DEGREES: f32 = 90.0;

/// The six face neighbours of a cell.
const NEIGHBORS: [(i32, i32, i32); 6] = [
    (1, 0, 0),
    (-1, 0, 0),
    (0, 1, 0),
    (0, -1, 0),
    (0, 0, 1),
    (0, 0, -1),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Seen {
    Air,
    Solid,
}

/// The pet's own decaying map of cells it has personally observed.
///
/// Not SLAM in the localization sense -- ClassiCube gives the exact position.
/// This is purely the pet's personal, partial, forgetful view of the world that
/// path *planning* runs over; locomotion still reads the real world grid for
/// ground snapping.
pub struct Memory {
    /// `(state, time last seen)`. Only seen cells are stored.
    cells: HashMap<Cell, (Seen, f32)>,
    now: f32,
    next_observe: f32,
    next_sweep: f32,
}

impl Memory {
    pub fn new() -> Self {
        Self {
            cells: HashMap::new(),
            now: 0.0,
            // 0 makes the very first frame observe immediately.
            next_observe: 0.0,
            next_sweep: SWEEP_INTERVAL,
        }
    }

    /// Forget everything (map change: old coordinates are meaningless).
    pub fn clear(&mut self) {
        *self = Self::new();
    }

    pub fn advance(&mut self, delta: f32) {
        self.now += delta;
    }

    /// Seconds since the memory was created or last cleared. Timers that must
    /// survive across frames tick on this clock.
    pub fn now(&self) -> f32 {
        self.now
    }

    pub fn observe_due(&self) -> bool {
        self.now >= self.next_observe
    }

    /// Sample every cell of the cylinder centered on `center` (the pet's feet
    /// cell) and record the ones it can see. `sample` is injected so tests never
    /// touch the world; production passes `WorldGrid::is_solid`.
    ///
    /// Only cells inside a `FOV_DEGREES` horizontal cone around `yaw`
    /// (degrees, ClassiCube convention: `(sin yaw, -cos yaw)` is forward --
    /// `Vec3_GetDirVector`) are in view, so the pet is blind behind itself.
    ///
    /// Perception is line of sight: air is only seen where nothing solid stands
    /// between it and the pet, and a solid is only seen when it touches seen
    /// air. The pet never maps the far side of a wall, while a wall face it can
    /// plainly see is remembered whole -- not just the cells a center ray
    /// happens to reach before grazing the face.
    pub fn observe_area(&mut self, center: Cell, yaw: f32, sample: impl Fn(i32, i32, i32) -> bool) {
        let now = self.now;
        let (sin, cos) = yaw.to_radians().sin_cos();
        let (fwd_x, fwd_z) = (sin, -cos);
        let fov_cos = (FOV_DEGREES * 0.5).to_radians().cos();
        let in_fov = |dx: i32, dz: i32| {
            if dx == 0 && dz == 0 {
                return true;
            }
            #[expect(
                clippy::cast_precision_loss,
                reason = "cell offsets are a few cells and exact in f32"
            )]
            let (dx, dz) = (dx as f32, dz as f32);
            dx * fwd_x + dz * fwd_z >= (dx * dx + dz * dz).sqrt() * fov_cos
        };
        let mut visible_air = HashSet::new();
        let mut solids = Vec::new();
        for dx in -OBSERVE_RADIUS..=OBSERVE_RADIUS {
            for dz in -OBSERVE_RADIUS..=OBSERVE_RADIUS {
                if !in_fov(dx, dz) {
                    continue;
                }
                for dy in -OBSERVE_DOWN..=OBSERVE_UP {
                    let c = Cell {
                        x: center.x + dx,
                        y: center.y + dy,
                        z: center.z + dz,
                    };
                    if c == center {
                        continue;
                    }
                    if sample(c.x, c.y, c.z) {
                        solids.push(c);
                    } else if in_line_of_sight(center, c, &sample) {
                        visible_air.insert(c);
                    }
                }
            }
        }
        // The pet always knows the cell it stands in, even when embedded in a
        // block -- where nothing else is visible.
        if sample(center.x, center.y, center.z) {
            self.cells.insert(center, (Seen::Solid, now));
        } else {
            visible_air.insert(center);
        }
        for c in solids {
            let touches_seen_air = NEIGHBORS.iter().any(|&(ox, oy, oz)| {
                visible_air.contains(&Cell {
                    x: c.x + ox,
                    y: c.y + oy,
                    z: c.z + oz,
                })
            });
            if touches_seen_air {
                self.cells.insert(c, (Seen::Solid, now));
            }
        }
        for c in visible_air {
            self.cells.insert(c, (Seen::Air, now));
        }
        self.next_observe = now + OBSERVE_INTERVAL;
    }

    pub fn sweep_due(&self) -> bool {
        self.now >= self.next_sweep
    }

    /// Drop forgotten entries. Not needed for correctness (freshness is checked
    /// lazily); this only bounds memory over a long session.
    pub fn sweep(&mut self) {
        let now = self.now;
        self.cells.retain(|_, &mut (_, seen)| now - seen < WALL_TTL);
        self.next_sweep = now + SWEEP_INTERVAL;
    }

    fn fresh(&self, c: Cell) -> Option<Seen> {
        let &(seen, at) = self.cells.get(&c)?;
        (self.now - at < WALL_TTL).then_some(seen)
    }

    pub fn is_wall(&self, c: Cell) -> bool {
        self.fresh(c) == Some(Seen::Solid)
    }

    pub fn is_air(&self, c: Cell) -> bool {
        self.fresh(c) == Some(Seen::Air)
    }

    /// Freshly remembered solid cells with the fraction of their TTL still
    /// left (1.0 = just seen, 0.0 = about to be forgotten).
    pub fn fresh_walls(&self) -> impl Iterator<Item = (Cell, f32)> + '_ {
        self.cells.iter().filter_map(move |(&c, &(seen, at))| {
            if seen != Seen::Solid {
                return None;
            }
            let age = self.now - at;
            (age < WALL_TTL).then_some((c, 1.0 - age / WALL_TTL))
        })
    }

    /// Freshly remembered air cells: the only ground the planner may walk on.
    pub fn fresh_air(&self) -> impl Iterator<Item = Cell> + '_ {
        self.cells.iter().filter_map(move |(&c, &(seen, at))| {
            if seen != Seen::Air {
                return None;
            }
            let age = self.now - at;
            (age < WALL_TTL).then_some(c)
        })
    }
}

/// Whether `to` is in `from`'s line of sight: the cells between the two centers
/// are walked (Amanatides & Woo voxel traversal) and any solid one blocks the
/// view. Neither endpoint is tested, so a solid target is not hidden by itself
/// and the pet can be embedded in a block and still see out.
fn in_line_of_sight(from: Cell, to: Cell, is_solid: impl Fn(i32, i32, i32) -> bool) -> bool {
    // Ray parameter in 0..=1 between the two centers: `first` is where the first
    // cell boundary on that axis is crossed, `delta` the distance between
    // boundaries.
    fn axis(d: i32) -> (f32, f32) {
        if d == 0 {
            return (f32::INFINITY, f32::INFINITY);
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "cell distances are a few cells and exact in f32"
        )]
        let n = d.unsigned_abs() as f32;
        (0.5 / n, 1.0 / n)
    }

    let (dx, dy, dz) = (to.x - from.x, to.y - from.y, to.z - from.z);
    let (mut tx, dtx) = axis(dx);
    let (mut ty, dty) = axis(dy);
    let (mut tz, dtz) = axis(dz);
    let (sx, sy, sz) = (dx.signum(), dy.signum(), dz.signum());
    let (mut x, mut y, mut z) = (from.x, from.y, from.z);

    // Each iteration crosses one boundary, so the target is reached after
    // |dx| + |dy| + |dz| steps at most; with all three zero it is the very first
    // check.
    loop {
        if tx <= ty && tx <= tz {
            x += sx;
            tx += dtx;
        } else if ty <= tz {
            y += sy;
            ty += dty;
        } else {
            z += sz;
            tz += dtz;
        }
        if (x, y, z) == (to.x, to.y, to.z) {
            return true;
        }
        if is_solid(x, y, z) {
            return false;
        }
    }
}

/// Planner view over the pet's [`Memory`]. Strict: only cells the pet has seen
/// as air are walkable, so a plan never leaves mapped ground -- when the goal
/// lies beyond it, the follow loop creeps to the nearest mapped cell instead.
/// Unmapped cells still count as floor, so unseen ground is not mistaken for a
/// hole (and a forgotten wall is not walked back through).
pub struct MemoryGrid<'a>(pub &'a Memory);

impl Grid for MemoryGrid<'_> {
    fn is_solid(&self, x: i32, y: i32, z: i32) -> bool {
        !self.0.is_air(Cell { x, y, z })
    }
}
