#[cfg(test)]
mod tests;

use std::collections::VecDeque;

use classicube_sys::Vec3;

use super::{
    memory::{Memory, MemoryGrid},
    pathfind::{Cell, MAX_EXPLORED_NODES, MAX_PATH_DISTANCE, find_path, waypoints},
};

/// Seconds between follow replans.
pub const FOLLOW_REPLAN_INTERVAL: f32 = 0.5;
/// Horizontal cell distance at which the pet stops closing in on the owner.
pub const FOLLOW_STOP_DISTANCE: f32 = 2.0;
/// Once stopped, the pet stays put until the owner is farther than this --
/// hysteresis so idle wandering is not cancelled every frame.
pub const FOLLOW_RESUME_DISTANCE: f32 = 6.0;
/// Seconds without a path before the pet gives up and teleports to the owner.
pub const FOLLOW_STUCK_TELEPORT: f32 = 10.0;
/// Seconds between wander attempts.
pub const WANDER_INTERVAL: f32 = 4.0;
/// Sampled XZ radius of the wander disc.
pub const WANDER_RADIUS: i32 = 12;
/// Random wander goals tried per attempt.
pub const WANDER_TRIES: usize = 8;

/// xorshift64* -- deterministic, tiny, no dependency. Only used to pick wander
/// targets, so statistical quality does not matter.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        // xorshift must never be seeded with zero.
        Self(seed | 1)
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Integer in `lo..=hi`.
    fn range(&mut self, lo: i32, hi: i32) -> i32 {
        let span = u64::from((hi - lo + 1).unsigned_abs());
        #[expect(
            clippy::cast_possible_truncation,
            reason = "remainder is below the span, which fits in i32"
        )]
        let offset = (self.next() % span) as i32;
        lo + offset
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FollowAction {
    /// Nothing to do: no follow, or the owner is close enough.
    Idle,
    /// Keep walking the current follow path.
    Keep,
    /// Plan a new path toward the owner.
    Replan,
    /// The owner is too far or unreachable for too long.
    Teleport,
}

/// Pet navigation state: the follow loop and idle wander, both planning over
/// the pet's own decaying memory. FFI-free -- the caller supplies the owner
/// position, ticks the memory clock, and acts on the returned teleport request.
pub struct Nav {
    /// Remaining world-space waypoint centers. Empty == not walking.
    pub walk_path: VecDeque<Vec3>,
    /// Follow mode: `/client pet come` turns it on, `stay` off.
    follow: bool,
    /// The follow driver has decided the pet need not move right now.
    follow_idle: bool,
    /// Owner cell the current path was planned for; `None` when the path is a
    /// wander path (or there is none).
    follow_goal: Option<Cell>,
    /// Memory-clock time the next follow replan is due.
    next_replan: f32,
    /// Memory-clock time planning last started failing; the teleport valve.
    no_path_since: Option<f32>,
    /// Memory-clock time the next wander attempt is due.
    next_wander: f32,
    rng: Rng,
}

impl Nav {
    pub fn new() -> Self {
        Self {
            walk_path: VecDeque::new(),
            follow: false,
            follow_idle: false,
            follow_goal: None,
            next_replan: 0.0,
            no_path_since: None,
            next_wander: 0.0,
            rng: Rng::new(0x5EED_1234_ABCD_0001),
        }
    }

    /// Map change: drop the path, follow state and timers. The memory clock
    /// restarts too, so keeping them would be meaningless.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub fn is_walking(&self) -> bool {
        !self.walk_path.is_empty()
    }

    pub fn stop_walk(&mut self) {
        self.walk_path.clear();
        self.follow_goal = None;
    }

    /// Follow mode on (`/client pet come`): walk to the owner, then keep up.
    /// Off (`/client pet stay`): park.
    pub fn set_follow(&mut self, follow: bool) {
        self.follow = follow;
        self.follow_idle = false;
        self.no_path_since = None;
        if !follow {
            self.stop_walk();
        }
    }

    /// One frame of navigation. `owner` is the owner's feet cell (`None` when
    /// there is no world or no local player). Returns `true` when the pet is
    /// stuck and wants to be teleported to the owner.
    pub fn update(&mut self, pos: Vec3, owner: Option<Cell>, memory: &Memory) -> bool {
        let me = Cell::from_pos(pos);
        let mut teleport = false;
        if let Some(owner) = owner {
            match self.follow_action(me, owner, memory) {
                FollowAction::Keep => {}
                // Only cancel a follow path: a wander path keeps running while
                // the owner is nearby.
                FollowAction::Idle => {
                    if self.follow_goal.take().is_some() {
                        self.walk_path.clear();
                    }
                }
                FollowAction::Teleport => {
                    self.stop_walk();
                    self.no_path_since = None;
                    teleport = true;
                }
                FollowAction::Replan => teleport = self.replan(me, owner, memory),
            }
        }
        self.wander(me, memory);
        teleport
    }

    fn follow_action(&mut self, me: Cell, owner: Cell, memory: &Memory) -> FollowAction {
        if !self.follow {
            return FollowAction::Idle;
        }
        let dx = me.x - owner.x;
        let dz = me.z - owner.z;
        if dx.abs() + dz.abs() > MAX_PATH_DISTANCE {
            return FollowAction::Teleport;
        }
        // Bounded by MAX_PATH_DISTANCE here, so this is exact in f32.
        #[expect(
            clippy::cast_precision_loss,
            reason = "squared distance is at most 2 * MAX_PATH_DISTANCE^2"
        )]
        let dist2 = (dx * dx + dz * dz) as f32;
        if dist2 <= FOLLOW_STOP_DISTANCE * FOLLOW_STOP_DISTANCE {
            self.follow_idle = true;
            return FollowAction::Idle;
        }
        if self.follow_idle && dist2 <= FOLLOW_RESUME_DISTANCE * FOLLOW_RESUME_DISTANCE {
            return FollowAction::Idle;
        }
        // `next_replan` doubles as the retry throttle: a pet that cannot find
        // a path stands still and retries on the interval instead of running
        // A* every frame. Only a goal we actually planned for can invalidate
        // the path -- `follow_goal` is `None` after a failed search, and
        // treating that as "the owner moved" would re-search every frame.
        let stale = memory.now() >= self.next_replan
            || self.follow_goal.is_some_and(|planned| planned != owner)
            // The pet sees ahead: a newly perceived wall on the route is
            // discovery, not a collision, and invalidates the path.
            || self
                .walk_path
                .front()
                .is_some_and(|&w| memory.is_wall(Cell::from_pos(w)));
        if stale {
            FollowAction::Replan
        } else {
            FollowAction::Keep
        }
    }

    /// Plan toward `owner`; returns `true` when the pet should teleport.
    fn replan(&mut self, me: Cell, owner: Cell, memory: &Memory) -> bool {
        let now = memory.now();
        self.next_replan = now + FOLLOW_REPLAN_INTERVAL;
        self.follow_idle = false;
        self.follow_goal = None;
        if let Some(path) = plan(memory, me, owner) {
            self.walk_path = path;
            self.follow_goal = Some(owner);
            self.no_path_since = None;
            return false;
        }
        // Do not teleport straight away: optimistic memory means most routes
        // exist, so stand still and let the next scan refresh the map.
        self.walk_path.clear();
        let since = *self.no_path_since.get_or_insert(now);
        if now - since > FOLLOW_STUCK_TELEPORT {
            self.no_path_since = None;
            // Treated as arrived, so the next replan waits for the owner to
            // move away instead of teleporting every frame.
            self.follow_idle = true;
            return true;
        }
        false
    }

    /// Roomba mode: while follow has nothing to do, stroll to a random nearby
    /// reachable cell so the scans keep discovering walls.
    fn wander(&mut self, me: Cell, memory: &Memory) {
        if !self.follow || !self.follow_idle || self.is_walking() {
            return;
        }
        let now = memory.now();
        if now < self.next_wander {
            return;
        }
        // Advance even when the pick fails, so a boxed-in pet retries every
        // WANDER_INTERVAL instead of pathing every frame.
        self.next_wander = now + WANDER_INTERVAL;
        if let Some(path) = pick_wander_path(memory, &mut self.rng, me) {
            self.walk_path = path;
        }
    }
}

/// A* over the pet's memory from `me` to `goal`, as world-space waypoints.
/// `None` when there is no path, or the pet is already at the goal.
fn plan(memory: &Memory, me: Cell, goal: Cell) -> Option<VecDeque<Vec3>> {
    let path = find_path(&MemoryGrid(memory), me, goal, MAX_EXPLORED_NODES)?;
    (path.len() >= 2).then(|| waypoints(&path))
}

/// Waypoints to a random reachable cell near `me`. Disc-shaped (not a square)
/// so diagonals do not dominate, and never the pet's own cell.
fn pick_wander_path(memory: &Memory, rng: &mut Rng, me: Cell) -> Option<VecDeque<Vec3>> {
    for _ in 0..WANDER_TRIES {
        let dx = rng.range(-WANDER_RADIUS, WANDER_RADIUS);
        let dz = rng.range(-WANDER_RADIUS, WANDER_RADIUS);
        if (dx == 0 && dz == 0) || dx * dx + dz * dz > WANDER_RADIUS * WANDER_RADIUS {
            continue;
        }
        let goal = Cell {
            x: me.x + dx,
            y: me.y,
            z: me.z + dz,
        };
        if let Some(path) = plan(memory, me, goal) {
            return Some(path);
        }
    }
    None
}
