use super::*;
use crate::plugin::pet::{
    memory::{FOV_DEGREES, OBSERVE_RADIUS, WALL_TTL},
    pathfind::step_walk,
};

fn cell(x: i32, y: i32, z: i32) -> Cell {
    Cell { x, y, z }
}

/// Pet standing in cell `c`.
fn pos(c: Cell) -> Vec3 {
    Vec3 {
        x: c.x as f32 + 0.5,
        y: c.y as f32,
        z: c.z as f32 + 0.5,
    }
}

fn wp(c: Cell) -> Vec3 {
    pos(c)
}

/// Observe from `center` in every direction, so the whole cylinder is seen.
fn observe_all(m: &mut Memory, center: Cell, sample: impl Fn(i32, i32, i32) -> bool) {
    for yaw in [22.5, 67.5, 112.5, 157.5, 202.5, 247.5, 292.5, 337.5] {
        m.observe_area(center, yaw, &sample);
    }
}

/// Memory observed from (0,1,0) in every direction: solid floor at `y == 0`
/// everywhere, plus the given solid cells.
fn memory_with(walls: &[(i32, i32, i32)]) -> Memory {
    let mut m = Memory::new();
    observe_all(&mut m, cell(0, 1, 0), move |x, y, z| {
        y == 0 || walls.contains(&(x, y, z))
    });
    m
}

/// A 2-high wall at `x == 2, z == 1..=3` -- too tall to climb, so a route must
/// go around it.
const WALL_COLUMN: [(i32, i32, i32); 6] = [
    (2, 1, 1),
    (2, 2, 1),
    (2, 1, 2),
    (2, 2, 2),
    (2, 1, 3),
    (2, 2, 3),
];

/// The pet's cell plus its four horizontal neighbours walled off 2 high.
const BOX: [(i32, i32, i32); 8] = [
    (1, 1, 0),
    (1, 2, 0),
    (-1, 1, 0),
    (-1, 2, 0),
    (0, 1, 1),
    (0, 2, 1),
    (0, 1, -1),
    (0, 2, -1),
];

fn path_cells(nav: &Nav) -> Vec<Cell> {
    nav.walk_path.iter().map(|&w| Cell::from_pos(w)).collect()
}

// ---------------------------------------------------------------------------
// follow decisions
// ---------------------------------------------------------------------------

#[test]
fn follow_off_is_always_idle() {
    let m = memory_with(&[]);
    let mut nav = Nav::new();
    assert_eq!(
        nav.follow_action(cell(0, 1, 0), cell(10, 1, 0), &m),
        FollowAction::Idle
    );
    // Even a far owner does not teleport the pet while follow is off.
    assert!(!nav.update(pos(cell(0, 1, 0)), Some(cell(80, 1, 0)), &m));
}

#[test]
fn close_owner_is_idle_until_the_resume_distance() {
    let m = memory_with(&[]);
    let mut nav = Nav::new();
    nav.set_follow(true);
    let me = cell(0, 1, 0);

    assert_eq!(nav.follow_action(me, cell(1, 1, 1), &m), FollowAction::Idle);
    assert!(nav.follow_idle);
    // Hysteresis: still idle inside the resume distance.
    assert_eq!(nav.follow_action(me, cell(3, 1, 2), &m), FollowAction::Idle);
    // Past it: back to work.
    assert_eq!(
        nav.follow_action(me, cell(0, 1, 7), &m),
        FollowAction::Replan
    );
}

#[test]
fn walking_owner_keeps_until_the_replan_timer_or_a_move() {
    let mut m = memory_with(&[]);
    let mut nav = Nav::new();
    nav.set_follow(true);
    let me = cell(0, 1, 0);
    let owner = cell(10, 1, 0);

    nav.update(pos(me), Some(owner), &m);
    assert_eq!(nav.follow_goal, Some(owner));

    m.advance(0.1);
    assert_eq!(nav.follow_action(me, owner, &m), FollowAction::Keep);
    assert_eq!(
        nav.follow_action(me, cell(11, 1, 0), &m),
        FollowAction::Replan,
        "owner changed cell"
    );

    m.advance(FOLLOW_REPLAN_INTERVAL);
    assert_eq!(
        nav.follow_action(me, owner, &m),
        FollowAction::Replan,
        "replan timer elapsed"
    );
}

#[test]
fn newly_seen_wall_on_the_route_replans() {
    let me = cell(0, 1, 0);
    let owner = cell(10, 1, 0);
    let mut nav = Nav::new();
    nav.set_follow(true);
    nav.follow_goal = Some(owner);
    nav.next_replan = f32::MAX;
    nav.walk_path = VecDeque::from([wp(cell(1, 1, 0)), wp(cell(2, 1, 0))]);

    // Not yet perceived: the route is still trusted.
    assert_eq!(
        nav.follow_action(me, owner, &memory_with(&[])),
        FollowAction::Keep
    );
    // Perceived: discovery invalidates the route.
    assert_eq!(
        nav.follow_action(me, owner, &memory_with(&[(1, 1, 0), (1, 2, 0)])),
        FollowAction::Replan
    );
}

#[test]
fn far_owner_teleports() {
    let m = memory_with(&[]);
    let mut nav = Nav::new();
    nav.set_follow(true);
    assert!(nav.update(pos(cell(0, 1, 0)), Some(cell(80, 1, 0)), &m));
}

#[test]
fn no_teleport_to_an_owner_far_above() {
    let m = memory_with(&[]);
    let mut nav = Nav::new();
    nav.set_follow(true);
    let me = pos(cell(0, 1, 0));

    let sky = cell(80, 1 + MAX_TELEPORT_ASCENT + 1, 0);
    assert!(
        !nav.update(me, Some(sky), &m),
        "noclipping high in the sky: no teleport into mid-air"
    );
    assert!(
        nav.update(me, Some(cell(80, 1, 0)), &m),
        "teleports again once the owner is back down"
    );
}

#[test]
fn stuck_pet_does_not_teleport_to_an_owner_high_above() {
    let mut m = memory_with(&BOX);
    let mut nav = Nav::new();
    nav.set_follow(true);
    let me = pos(cell(0, 1, 0));
    let sky = cell(5, 1 + MAX_TELEPORT_ASCENT + 1, 0);

    assert!(!nav.update(me, Some(sky), &m));
    m.advance(FOLLOW_STUCK_TELEPORT + 0.2);
    assert!(
        !nav.update(me, Some(sky), &m),
        "the teleport valve must not fire while the owner is out of reach"
    );
}

#[test]
fn stuck_pet_teleports_only_after_the_timeout() {
    let mut m = memory_with(&BOX);
    let mut nav = Nav::new();
    nav.set_follow(true);
    let me = pos(cell(0, 1, 0));
    let owner = cell(5, 1, 0);

    assert!(!nav.update(me, Some(owner), &m), "no instant teleport");
    assert!(nav.walk_path.is_empty(), "boxed in: no path");

    m.advance(FOLLOW_STUCK_TELEPORT - 0.1);
    assert!(!nav.update(me, Some(owner), &m), "short of the timeout");

    m.advance(0.2);
    assert!(
        !nav.update(me, Some(owner), &m),
        "the timeout is only checked on a retry"
    );

    m.advance(FOLLOW_REPLAN_INTERVAL);
    assert!(nav.update(me, Some(owner), &m), "gives up and teleports");
    // One teleport, not one per frame.
    assert!(!nav.update(me, Some(owner), &m));
}

#[test]
fn a_failing_search_is_retried_on_the_interval_not_every_frame() {
    let mut m = memory_with(&BOX);
    let mut nav = Nav::new();
    nav.set_follow(true);
    let me = cell(0, 1, 0);
    let owner = cell(5, 1, 0);

    assert_eq!(nav.follow_action(me, owner, &m), FollowAction::Replan);
    nav.replan(me, owner, &m);
    assert!(nav.walk_path.is_empty(), "boxed in: no path");

    // The failed search must not re-arm itself: a pet that cannot path has to
    // stand still and retry on the interval, not run A* every frame.
    for _ in 0..60 {
        assert_eq!(nav.follow_action(me, owner, &m), FollowAction::Keep);
    }

    m.advance(FOLLOW_REPLAN_INTERVAL + 0.01);
    assert_eq!(nav.follow_action(me, owner, &m), FollowAction::Replan);
}

#[test]
fn a_stuck_pet_sweeps_its_view_slowly_until_a_route_shows_up() {
    let m = memory_with(&BOX);
    let mut nav = Nav::new();
    nav.set_follow(true);
    let me = pos(cell(0, 1, 0));
    let owner = cell(5, 1, 0);

    assert_eq!(nav.look_yaw(0.0, 1.0), None, "not stuck: never sweeps");
    assert!(
        !nav.update(me, Some(owner), &m),
        "boxed in: no instant teleport"
    );
    assert!(nav.walk_path.is_empty());

    // Stuck: it turns in place. Slow, so consecutive scans overlap instead of
    // skipping ground: several seconds a turn, a frame is a small nudge.
    let yaw = nav.look_yaw(0.0, 0.01).expect("stuck: sweeps the view");
    assert!(yaw > 0.0 && yaw < FOV_DEGREES / 2.0);
    assert!(360.0 / LOOK_AROUND_RATE >= 3.0, "turns slowly");

    // Looking around pays off: a route exists again, so it walks and stops
    // sweeping.
    let mut open = memory_with(&[]);
    open.advance(FOLLOW_REPLAN_INTERVAL);
    assert!(!nav.update(me, Some(owner), &open));
    assert!(nav.is_walking());
    assert_eq!(nav.look_yaw(0.0, 0.1), None);
}

/// Memory seen from (1,1,0) with a 2-high wall across the whole view at
/// `x == 2`: the owner beyond it can be neither reached nor seen, so every
/// mapped cell hugs the wall on the pet's side.
fn walled_off_memory() -> Memory {
    let mut m = Memory::new();
    observe_all(&mut m, cell(1, 1, 0), |x, y, _| {
        y == 0 || (x == 2 && (y == 1 || y == 2))
    });
    m
}

#[test]
fn a_pet_with_no_route_wanders_instead_of_spinning() {
    let m = walled_off_memory();
    let me = cell(1, 1, 0);
    let owner = cell(4, 1, 0);
    let mut nav = Nav::new();
    nav.set_follow(true);
    assert!(plan(&m, me, owner).is_none(), "walled off, as intended");

    assert!(!nav.update(pos(me), Some(owner), &m));
    assert!(nav.is_walking(), "should wander, not stand still");
    assert_eq!(nav.look_yaw(0.0, 0.1), None, "not spinning");

    let goal = Cell::from_pos(*nav.walk_path.back().unwrap());
    assert_ne!(goal, me);
    assert!(
        nav.walk_path.len() >= 4,
        "wandered a few cells instead of actually searching: {:?}",
        path_cells(&nav)
    );
    assert!(
        cell_distance(goal, owner) <= cell_distance(me, owner) + WANDER_RADIUS,
        "wandered away from the player: {goal:?}"
    );
    assert!(
        nav.walk_path.iter().all(|&w| m.is_air(Cell::from_pos(w))),
        "wandered over ground it has not mapped: {:?}",
        path_cells(&nav)
    );
}

#[test]
fn a_pet_does_not_creep_back_to_a_frontier_pressed_against_a_wall() {
    let mut m = walled_off_memory();
    let me = cell(1, 1, 0);
    let owner = cell(4, 1, 0);
    let mut nav = Nav::new();
    nav.set_follow(true);

    nav.update(pos(me), Some(owner), &m);
    assert!(nav.is_walking(), "wanders first");
    let arrived = Cell::from_pos(*nav.walk_path.back().unwrap());
    nav.walk_path.clear();

    // The nearest mapped cell to the owner is still the wall face the pet gave
    // up at: creeping back there maps nothing new, so it searches instead.
    m.advance(FOLLOW_REPLAN_INTERVAL + 0.1);
    nav.update(pos(arrived), Some(owner), &m);
    assert!(nav.is_walking(), "keeps searching");
    assert_eq!(nav.follow_goal, None, "crept back to the wall face");
    assert_ne!(Cell::from_pos(*nav.walk_path.back().unwrap()), me);
}

#[test]
fn a_frontier_pressed_against_a_wall_is_not_crept_to() {
    let m = walled_off_memory();
    let me = cell(1, 1, 0);
    // The nearest mapped cell to this owner is (1,1,3) -- not the pet's cell,
    // but still a wall face on the pet's side of the wall.
    let owner = cell(4, 1, 3);
    let mut nav = Nav::new();
    nav.set_follow(true);

    nav.update(pos(me), Some(owner), &m);
    assert_eq!(nav.follow_goal, None, "crept to the wall face");
    assert!(nav.is_walking(), "wanders instead");
}

#[test]
fn a_far_owner_over_open_ground_is_crept_toward() {
    // Flat mapped ground with the owner past its edge: the frontier is the
    // open edge of knowledge, where creeping maps more, not a dead end.
    let m = memory_with(&[]);
    let mut nav = Nav::new();
    nav.set_follow(true);

    nav.update(pos(cell(0, 1, 0)), Some(cell(20, 1, 0)), &m);
    assert_eq!(
        nav.follow_goal,
        Some(cell(20, 1, 0)),
        "wandered instead of creeping to the map edge"
    );
    assert_eq!(
        Cell::from_pos(*nav.walk_path.back().unwrap()),
        cell(12, 1, 0),
        "the map edge toward the owner"
    );
    assert_eq!(nav.look_yaw(0.0, 0.1), None, "spinning");
}

#[test]
fn a_wander_goal_does_not_need_unseen_ground_beside_it() {
    // Open ground mapped all around: no cell with an unseen neighbour is close
    // enough to pick, but the pet still has somewhere to walk -- an empty pick
    // list here spun the head in place until the teleport valve fired.
    let m = memory_with(&[]);
    let mut nav = Nav::new();
    let me = cell(0, 1, 0);

    assert!(
        nav.wander(me, me, &m).is_some(),
        "spun with nothing to pick"
    );
}

#[test]
fn a_wander_path_is_walked_before_another_one_is_picked() {
    let mut m = walled_off_memory();
    let me = cell(1, 1, 0);
    let owner = cell(4, 1, 0);
    let mut nav = Nav::new();
    nav.set_follow(true);
    nav.update(pos(me), Some(owner), &m);
    let picked = nav.walk_path.clone();
    assert!(!picked.is_empty());

    // Past the retry interval, mid-wander: commit to the picked direction
    // instead of re-rolling a new goal every tick.
    m.advance(FOLLOW_REPLAN_INTERVAL + 0.1);
    assert_eq!(nav.follow_action(me, owner, &m), FollowAction::Keep);
    assert_eq!(nav.walk_path, picked);

    // Path walked to its end: wander somewhere new on the next replan.
    nav.walk_path.clear();
    assert_eq!(nav.follow_action(me, owner, &m), FollowAction::Replan);
}

#[test]
fn owner_moves_replan_immediately_after_a_good_plan() {
    let m = memory_with(&[]);
    let mut nav = Nav::new();
    nav.set_follow(true);
    let me = cell(0, 1, 0);
    nav.replan(me, cell(5, 1, 0), &m);
    assert!(nav.is_walking());

    assert_eq!(
        nav.follow_action(me, cell(6, 1, 0), &m),
        FollowAction::Replan,
        "a planned path for another cell is stale even inside the interval"
    );
}

#[test]
fn idle_head_tracking_only_applies_once_close_and_following() {
    let m = memory_with(&[]);
    let mut nav = Nav::new();
    let me = pos(cell(0, 1, 0));

    assert!(!nav.is_idle(), "not following: head stays put");

    nav.set_follow(true);
    nav.update(me, Some(cell(1, 1, 1)), &m);
    assert!(nav.is_idle(), "close: parked beside the owner");

    nav.update(me, Some(cell(9, 1, 0)), &m);
    assert!(!nav.is_idle(), "out of range: walking again");
}

#[test]
fn stay_parks_the_pet() {
    let m = memory_with(&[]);
    let mut nav = Nav::new();
    nav.set_follow(true);
    nav.update(pos(cell(0, 1, 0)), Some(cell(10, 1, 0)), &m);
    assert!(nav.is_walking());

    nav.set_follow(false);
    assert!(nav.walk_path.is_empty());
    nav.update(pos(cell(0, 1, 0)), Some(cell(10, 1, 0)), &m);
    assert!(nav.walk_path.is_empty(), "follow off: never walks");
}

#[test]
fn reset_clears_follow_and_path() {
    let m = memory_with(&[]);
    let mut nav = Nav::new();
    nav.set_follow(true);
    nav.update(pos(cell(0, 1, 0)), Some(cell(10, 1, 0)), &m);
    assert!(nav.is_walking());

    nav.reset();
    assert!(nav.walk_path.is_empty());
    assert!(!nav.follow);
    assert_eq!(nav.follow_goal, None);
}

// ---------------------------------------------------------------------------
// planning over memory
// ---------------------------------------------------------------------------

#[test]
fn replan_routes_around_a_remembered_wall() {
    let m = memory_with(&WALL_COLUMN);
    let mut nav = Nav::new();
    nav.set_follow(true);
    nav.update(pos(cell(0, 1, 2)), Some(cell(4, 1, 2)), &m);

    let cells = path_cells(&nav);
    assert!(cells.len() >= 2, "{cells:?}");
    assert!(
        !cells.iter().any(|c| c.x == 2 && (1..=3).contains(&c.z)),
        "path crosses the remembered wall: {cells:?}"
    );
}

#[test]
fn forgotten_wall_restores_the_direct_route() {
    let mut m = memory_with(&WALL_COLUMN);
    let mut nav = Nav::new();
    nav.set_follow(true);
    let me = pos(cell(0, 1, 2));
    let owner = cell(4, 1, 2);

    nav.update(me, Some(owner), &m);
    let cells = path_cells(&nav);
    assert!(
        !cells.iter().any(|c| c.x == 2 && (1..=3).contains(&c.z)),
        "wall detour first: {cells:?}"
    );

    // The wall is forgotten, along with everything else; re-seeing the spot
    // with the wall gone makes the direct route mapped air again.
    m.advance(WALL_TTL + 0.1);
    observe_all(&mut m, cell(0, 1, 0), |_, y, _| y == 0);
    nav.update(me, Some(owner), &m);

    let cells = path_cells(&nav);
    assert_eq!(cells.len(), 4, "expected the direct route: {cells:?}");
    assert!(cells.iter().all(|c| c.z == 2 && c.y == 1), "{cells:?}");
}

#[test]
fn a_replan_mid_block_does_not_walk_back_to_the_cell_center() {
    let m = memory_with(&[]);
    let me = cell(0, 1, 0);
    // Already past its own cell's center, walking over it toward +x.
    let mid = Vec3 {
        x: 0.9,
        y: 1.0,
        z: 0.5,
    };
    let mut path = plan(&m, me, cell(4, 1, 0)).expect("open ground");
    assert_eq!(
        Cell::from_pos(*path.front().unwrap()),
        cell(1, 1, 0),
        "the plan starts at the next cell, not the one under the pet"
    );

    let moved = step_walk(mid, 0.0, 0.0, 0.0, &mut path, 0.1);
    assert!(
        moved.position.x > mid.x,
        "replan mid-block stepped backwards: {:?}",
        moved.position
    );
}

// ---------------------------------------------------------------------------
// parking
// ---------------------------------------------------------------------------

#[test]
fn pet_parks_next_to_the_owner_and_stays_put() {
    let mut m = memory_with(&[]);
    let mut nav = Nav::new();
    let me = pos(cell(0, 1, 0));
    nav.set_follow(true);

    // Arrived (within the stop distance), owner stays close.
    nav.update(me, Some(cell(1, 1, 1)), &m);
    assert!(!nav.is_walking());

    // No wandering off, no matter how long the owner loiters.
    for _ in 0..600 {
        m.advance(0.1);
        nav.update(me, Some(cell(1, 1, 1)), &m);
        assert!(!nav.is_walking(), "pet left the owner's side");
    }
}

#[test]
fn pet_walks_again_once_the_owner_is_far_enough() {
    let m = memory_with(&[]);
    let mut nav = Nav::new();
    let me = pos(cell(0, 1, 0));
    nav.set_follow(true);

    nav.update(me, Some(cell(0, 1, 0)), &m);
    assert!(!nav.is_walking());

    let owner = cell(0, 1, OBSERVE_RADIUS + 2);
    nav.update(me, Some(owner), &m);
    assert_eq!(nav.follow_goal, Some(owner), "follow resumes");
    // The owner is past the mapped disc, so the walk stops at its edge.
    assert_eq!(
        Cell::from_pos(*nav.walk_path.back().unwrap()),
        cell(0, 1, OBSERVE_RADIUS)
    );
}

#[test]
fn the_plan_only_walks_mapped_ground() {
    let m = memory_with(&[]);
    let mut nav = Nav::new();
    nav.set_follow(true);
    // The owner is far outside the pet's mapping radius.
    nav.update(pos(cell(0, 1, 0)), Some(cell(20, 1, 0)), &m);

    let cells = path_cells(&nav);
    assert!(cells.len() >= 2, "{cells:?}");
    for &c in &cells {
        assert!(m.is_air(c), "planned over unmapped cell {c:?}");
    }
    assert_eq!(
        cells.last().copied(),
        Some(cell(OBSERVE_RADIUS, 1, 0)),
        "stops at the frontier"
    );
}
