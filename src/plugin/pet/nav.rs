#[cfg(test)]
mod tests;

use std::collections::VecDeque;

use classicube_sys::Vec3;

use super::{
    memory::{Memory, MemoryGrid},
    pathfind::{Cell, MAX_EXPLORED_NODES, MAX_PATH_DISTANCE, can_stand, find_path, waypoints},
};

/// Seconds between follow replans.
pub const FOLLOW_REPLAN_INTERVAL: f32 = 0.5;
/// Horizontal cell distance at which the pet stops closing in on the owner.
pub const FOLLOW_STOP_DISTANCE: f32 = 1.5;
/// Once stopped, the pet stays put until the owner is farther than this --
/// hysteresis so the pet does not jitter around the stop distance.
pub const FOLLOW_RESUME_DISTANCE: f32 = 4.0;
/// Seconds without a path before the pet gives up and teleports to the owner.
/// Long on purpose: while it has anywhere to wander the pet keeps searching,
/// and warping away mid-search reads as a bug rather than a recovery.
pub const FOLLOW_STUCK_TELEPORT: f32 = 30.0;
/// Vertical cells the owner may be above the pet before teleports are refused.
/// An owner noclipping high in the sky is out of reach, and the pet has no
/// floor up there to snap to -- teleporting would leave it hovering.
pub const MAX_TELEPORT_ASCENT: i32 = 4;
/// Degrees per second the pet turns while sweeping its view for a way around.
/// Slow on purpose: a full turn takes 4 s, so each `OBSERVE_INTERVAL` scan only
/// advances the view a fraction of the `FOV_DEGREES` cone and no ground is
/// skipped between scans.
pub const LOOK_AROUND_RATE: f32 = 90.0;
/// How far from where it got stuck the pet searches for a way around: a
/// wander goal must stay inside this radius. Bounded on purpose -- a search
/// that keeps mapping new ground must not walk away from the player.
pub const WANDER_RADIUS: i32 = 12;
/// Longest wander leg in cells, so a picked direction is walked a few blocks
/// before the pet checks for a route again.
pub const WANDER_LEG: i32 = 6;
/// Wander goals come from this many of the farthest candidate cells, so a pet
/// with no route strides across the ground it knows instead of shuffling in
/// place, and consecutive attempts try different vantages.
const WANDER_PICKS: usize = 8;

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

/// Pet navigation state: the follow loop, planning over the pet's own decaying
/// memory. FFI-free -- the caller supplies the owner position, ticks the memory
/// clock, and acts on the returned teleport request.
pub struct Nav {
    /// Remaining world-space waypoint centers. Empty == not walking.
    pub walk_path: VecDeque<Vec3>,
    /// Follow mode: `/client pet come` turns it on, `stay` off.
    follow: bool,
    /// The follow driver has decided the pet need not move right now.
    follow_idle: bool,
    /// Owner cell the current path was planned for; `None` when there is no
    /// path (or the last search failed).
    follow_goal: Option<Cell>,
    /// Memory-clock time the next follow replan is due.
    next_replan: f32,
    /// Memory-clock time planning last started failing; the teleport valve.
    no_path_since: Option<f32>,
    /// The last plan found no route: the pet is sweeping its view in place so
    /// perception maps the ground it has not looked at yet.
    looking_around: bool,
    /// Advances every failed plan so the wander goal differs each time instead
    /// of ping-ponging between the same two cells.
    wander_tick: u32,
    /// Where the pet stood when the current search began: wander goals stay
    /// within `WANDER_RADIUS` of it. Cleared on a planned route.
    search_origin: Option<Cell>,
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
            looking_around: false,
            wander_tick: 0,
            search_origin: None,
        }
    }

    /// Map change: drop the path, follow state and timers. The memory clock
    /// restarts too, so keeping them would be meaningless.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    #[cfg(test)]
    pub fn is_walking(&self) -> bool {
        !self.walk_path.is_empty()
    }

    /// Following and close enough that the pet need not move right now, so it
    /// is parked beside the owner.
    pub fn is_idle(&self) -> bool {
        self.follow && self.follow_idle
    }

    pub fn stop_walk(&mut self) {
        self.walk_path.clear();
        self.follow_goal = None;
        self.looking_around = false;
        self.search_origin = None;
    }

    /// The yaw for this frame when the pet has nowhere to walk, or `None` when
    /// it is not stuck. Sweeping the view (the perception cone follows `Yaw`)
    /// is what maps the ground the pet has not looked at yet -- typically
    /// behind it -- so the next replan can find a way around.
    pub fn look_yaw(&self, yaw: f32, delta: f32) -> Option<f32> {
        self.looking_around
            .then(|| (yaw + LOOK_AROUND_RATE * delta).rem_euclid(360.0))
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
    /// stuck and wants to be teleported to the owner -- never while the owner
    /// is more than `MAX_TELEPORT_ASCENT` cells above the pet.
    pub fn update(&mut self, pos: Vec3, owner: Option<Cell>, memory: &Memory) -> bool {
        let me = Cell::from_pos(pos);
        let mut teleport = false;
        if let Some(owner) = owner {
            match self.follow_action(me, owner, memory) {
                FollowAction::Keep => {}
                // Close enough: stop dead and stay put until the owner leaves
                // the resume radius.
                FollowAction::Idle => self.stop_walk(),
                FollowAction::Teleport => {
                    self.stop_walk();
                    self.no_path_since = None;
                    teleport = true;
                }
                FollowAction::Replan => teleport = self.replan(me, owner, memory),
            }
            // The pet cannot climb to an owner hovering far above it, and a
            // teleport would strand it in mid-air: wait for the owner to come
            // back down instead.
            if owner.y - me.y > MAX_TELEPORT_ASCENT {
                teleport = false;
            }
        }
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
        // a path retries on the interval instead of running A* every frame.
        // Only a goal we actually planned for can invalidate the path --
        // `follow_goal` is `None` after a failed search, and treating that as
        // "the owner moved" would re-search every frame. While wandering
        // (`follow_goal` unset, path non-empty) the picked path is walked to
        // its end first, so the pet commits to a direction instead of
        // re-rolling a new goal every interval mid-step.
        let stale = (memory.now() >= self.next_replan
            && (self.follow_goal.is_some() || self.walk_path.is_empty()))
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
            self.looking_around = false;
            self.search_origin = None;
            return false;
        }
        // Do not teleport straight away: most routes are only missing because
        // the ground on the other side has not been looked at yet. Keep moving
        // instead -- wander to the edge of what it has mapped, which sweeps the
        // view over new ground on the way and reads as searching for a way
        // rather than standing there spinning.
        let origin = *self.search_origin.get_or_insert(me);
        match self.wander(me, origin, memory) {
            Some(path) => {
                self.walk_path = path;
                self.looking_around = false;
            }
            None => {
                // Nothing mapped is walkable: sweep the view in place so the
                // next scan maps a little more of the ground behind the pet.
                self.walk_path.clear();
                self.looking_around = true;
            }
        }
        let since = *self.no_path_since.get_or_insert(now);
        if now - since > FOLLOW_STUCK_TELEPORT {
            self.no_path_since = None;
            // Treated as arrived, so the next replan waits for the owner to
            // move away instead of teleporting every frame.
            self.follow_idle = true;
            self.walk_path.clear();
            self.looking_around = false;
            return true;
        }
        false
    }

    /// A walk to the far edge of what the pet has mapped within
    /// `WANDER_RADIUS`: how a pet with no route keeps looking for one. Walking
    /// replays the perception cone over new ground, and picking a different
    /// cell each failure lets it try another vantage point instead of sweeping
    /// the same view forever.
    fn wander(&mut self, me: Cell, origin: Cell, memory: &Memory) -> Option<VecDeque<Vec3>> {
        let grid = MemoryGrid(memory);
        let mut candidates: Vec<Cell> = memory
            .fresh_air()
            .filter(|&c| c != me && can_stand(&grid, c))
            .filter(|&c| cell_distance(c, me) <= WANDER_LEG)
            .filter(|&c| cell_distance(c, origin) <= WANDER_RADIUS)
            .collect();
        if candidates.is_empty() {
            return None;
        }
        // Cells with an unseen neighbour first: walking there points the cone
        // at ground the pet has no map of yet, so the search maps new ground
        // instead of re-walking what it already knows. Far first within each
        // group, so the pet strides instead of shuffling. The rest stay in the
        // list as fallbacks -- a lone edge cell can be a sliver of air seen
        // over a wall, with no route to it at all.
        candidates.sort_by_key(|&c| (!has_unseen_neighbour(memory, c), -cell_distance(c, me)));
        self.wander_tick = self
            .wander_tick
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        let far = candidates.len().min(WANDER_PICKS);
        let start = self.wander_tick as usize % far;
        // Try the far cells in turn: `plan` falls back to the frontier, but a
        // cell cut off from the pet by unmapped ground has no route at all, and
        // giving up on the first pick would just spin the head for a tick.
        (0..far).find_map(|i| plan(memory, me, candidates[(start + i) % far]))
    }
}

/// Manhattan distance between two cells.
fn cell_distance(a: Cell, b: Cell) -> i32 {
    (a.x - b.x).abs() + (a.y - b.y).abs() + (a.z - b.z).abs()
}

/// Whether any horizontal neighbour of `c` has never been seen: stepping onto
/// `c` and turning that way maps ground the pet has no memory of yet.
fn has_unseen_neighbour(memory: &Memory, c: Cell) -> bool {
    neighbours(c).any(|n| !memory.is_air(n) && !memory.is_wall(n))
}

/// The four horizontal neighbours of `c`.
fn neighbours(c: Cell) -> impl Iterator<Item = Cell> {
    [(1, 0), (-1, 0), (0, 1), (0, -1)]
        .into_iter()
        .map(move |(dx, dz)| Cell {
            x: c.x + dx,
            z: c.z + dz,
            ..c
        })
}

/// Whether `from` is pressed against a wall between it and `goal`: the cell one
/// step toward the goal on an axis it differs on is a solid the pet has already
/// seen. Creeping there cannot open a route -- the ground beyond is hidden
/// behind the wall -- so the follow loop searches instead.
fn wall_toward(memory: &Memory, from: Cell, goal: Cell) -> bool {
    let dx = (goal.x - from.x).signum();
    let dz = (goal.z - from.z).signum();
    (dx != 0
        && memory.is_wall(Cell {
            x: from.x + dx,
            ..from
        }))
        || (dz != 0
            && memory.is_wall(Cell {
                z: from.z + dz,
                ..from
            }))
}

/// A* over the pet's memory from `me` to `goal`, as world-space waypoints.
///
/// The planner only walks mapped ground, so when the goal lies beyond it the
/// route stops at the mapped cell nearest the goal -- the frontier the pet
/// creeps toward, one observation radius at a time. `None` when there is no
/// path, the pet is already at the goal, or nothing mapped is closer to it.
///
/// The start cell is dropped: the pet is already standing in it (a replan can
/// land mid-block, past its center), and walking back to its center first sends
/// the pet backwards for a frame. Every following waypoint is a cardinal
/// neighbour, so the straight line from anywhere in the start cell to the next
/// one stays inside that cell or the neighbour -- no corner cutting.
pub(super) fn plan(memory: &Memory, me: Cell, goal: Cell) -> Option<VecDeque<Vec3>> {
    let grid = MemoryGrid(memory);
    if let Some(path) = to_waypoints(find_path(&grid, me, goal, MAX_EXPLORED_NODES)) {
        return Some(path);
    }
    let frontier = frontier(&grid, memory, goal)?;
    // The frontier is the edge of known ground toward the goal: walking there
    // is how the pet sees further, so it keeps creeping -- even along a wall
    // face, while that face still has unseen cells beside it. A frontier with
    // a wall toward the goal and nothing unseen beside it is a dead end: the
    // ground beyond is hidden and arriving reveals nothing, so the follow loop
    // wanders instead.
    if wall_toward(memory, frontier, goal) && !has_unseen_neighbour(memory, frontier) {
        return None;
    }
    to_waypoints(find_path(&grid, me, frontier, MAX_EXPLORED_NODES))
}

/// The waypoints to walk for a cell `path`: the cell the pet already stands in
/// is dropped, so `None` means there is nothing to walk.
fn to_waypoints(path: Option<Vec<Cell>>) -> Option<VecDeque<Vec3>> {
    let path = path?;
    (path.len() >= 2).then(|| waypoints(&path[1..]))
}

/// The mapped, standable cell nearest `goal`: where the pet walks when the goal
/// itself is outside everything it has seen.
fn frontier(grid: &MemoryGrid<'_>, memory: &Memory, goal: Cell) -> Option<Cell> {
    memory
        .fresh_air()
        .filter(|&c| can_stand(grid, c))
        .min_by_key(|&c| cell_distance(c, goal))
}
