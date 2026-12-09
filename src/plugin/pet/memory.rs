#[cfg(test)]
mod tests;

pub(super) mod overlay;

use std::collections::HashMap;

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
pub const OBSERVE_RADIUS: i32 = 6;
/// Cells scanned below the pet's feet cell.
pub const OBSERVE_DOWN: i32 = 2;
/// Cells scanned above the pet's feet cell.
pub const OBSERVE_UP: i32 = 3;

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
    /// cell) and record whether it is solid. `sample` is injected so tests never
    /// touch the world; production passes `WorldGrid::is_solid`.
    pub fn observe_area(&mut self, center: Cell, sample: impl Fn(i32, i32, i32) -> bool) {
        for dx in -OBSERVE_RADIUS..=OBSERVE_RADIUS {
            for dz in -OBSERVE_RADIUS..=OBSERVE_RADIUS {
                for dy in -OBSERVE_DOWN..=OBSERVE_UP {
                    let c = Cell {
                        x: center.x + dx,
                        y: center.y + dy,
                        z: center.z + dz,
                    };
                    let seen = if sample(c.x, c.y, c.z) {
                        Seen::Solid
                    } else {
                        Seen::Air
                    };
                    self.cells.insert(c, (seen, self.now));
                }
            }
        }
        self.next_observe = self.now + OBSERVE_INTERVAL;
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
}

/// Planner view over the pet's [`Memory`]. Optimistic: unmapped and forgotten
/// cells are assumed passable and assumed to have ground; only fresh walls
/// block, and only fresh air is known to be a hole.
pub struct MemoryGrid<'a>(pub &'a Memory);

impl Grid for MemoryGrid<'_> {
    fn is_solid(&self, x: i32, y: i32, z: i32) -> bool {
        self.0.is_wall(Cell { x, y, z })
    }

    fn has_floor(&self, x: i32, y: i32, z: i32) -> bool {
        let c = Cell { x, y, z };
        self.0.is_wall(c) || !self.0.is_air(c)
    }
}
