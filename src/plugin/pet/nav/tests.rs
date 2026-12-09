use super::*;
use crate::plugin::pet::memory::WALL_TTL;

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

/// Memory observed from (0,1,0): solid floor at `y == 0` everywhere, plus the
/// given solid cells.
fn memory_with(walls: &[(i32, i32, i32)]) -> Memory {
    let mut m = Memory::new();
    let walls = walls.to_vec();
    m.observe_area(cell(0, 1, 0), move |x, y, z| {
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
    assert_eq!(nav.follow_action(me, cell(4, 1, 4), &m), FollowAction::Idle);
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

    m.advance(WALL_TTL + 0.1); // the wall is forgotten, along with the timer
    nav.update(me, Some(owner), &m);

    let cells = path_cells(&nav);
    assert_eq!(cells.len(), 5, "expected the direct route: {cells:?}");
    assert!(cells.iter().all(|c| c.z == 2 && c.y == 1), "{cells:?}");
}

// ---------------------------------------------------------------------------
// idle wander
// ---------------------------------------------------------------------------

#[test]
fn wander_target_is_inside_the_disc_and_not_the_pet_cell() {
    let m = Memory::new();
    let me = cell(0, 1, 0);
    for seed in 1..=20 {
        let mut rng = Rng::new(seed);
        let path = pick_wander_path(&m, &mut rng, me).expect("open ground: every target reachable");
        let goal = Cell::from_pos(*path.back().unwrap());
        assert_ne!(goal, me);
        assert_eq!(goal.y, me.y, "wander stays on the pet's level");
        let (dx, dz) = (goal.x - me.x, goal.z - me.z);
        assert!(
            dx * dx + dz * dz <= WANDER_RADIUS * WANDER_RADIUS,
            "{goal:?} is outside the wander disc"
        );
    }
}

#[test]
fn wander_gives_up_when_boxed_in() {
    let m = memory_with(&BOX);
    let mut rng = Rng::new(7);
    assert!(pick_wander_path(&m, &mut rng, cell(0, 1, 0)).is_none());
}

#[test]
fn wander_starts_only_once_follow_is_idle() {
    let m = memory_with(&[]);
    let mut nav = Nav::new();
    let me = pos(cell(0, 1, 0));

    // Follow off: parked, no wander.
    nav.update(me, Some(cell(0, 1, 0)), &m);
    assert!(nav.walk_path.is_empty());

    // Follow on with the owner right here: idle, so it goes exploring.
    nav.set_follow(true);
    nav.update(me, Some(cell(0, 1, 0)), &m);
    assert!(nav.is_walking() && nav.follow_goal.is_none());
}

#[test]
fn boxed_pet_advances_the_wander_timer_without_moving() {
    let m = memory_with(&BOX);
    let mut nav = Nav::new();
    nav.set_follow(true);

    nav.update(pos(cell(0, 1, 0)), Some(cell(0, 1, 0)), &m);
    assert!(nav.walk_path.is_empty());
    assert_eq!(
        nav.next_wander, WANDER_INTERVAL,
        "retries on the interval, not every frame"
    );
}

#[test]
fn leaving_the_owner_preempts_the_wander() {
    let m = memory_with(&[]);
    let mut nav = Nav::new();
    let me = pos(cell(0, 1, 0));

    nav.set_follow(true);
    nav.update(me, Some(cell(0, 1, 0)), &m);
    assert!(nav.is_walking() && nav.follow_goal.is_none(), "wandering");

    let owner = cell(0, 1, 8);
    nav.update(me, Some(owner), &m);
    assert_eq!(nav.follow_goal, Some(owner), "follow takes over");
    assert_eq!(Cell::from_pos(*nav.walk_path.back().unwrap()), owner);
}
