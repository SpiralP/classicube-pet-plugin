use super::*;

#[test]
fn model_spec_formats_name_and_scale() {
    assert_eq!(model_spec(PET_MODEL), "chicken|0.5");
}

#[test]
fn model_spec_custom_name() {
    assert_eq!(model_spec("pet_dragon"), "pet_dragon|0.5");
}

#[test]
fn the_body_follows_a_head_that_turns_past_the_neck_limit() {
    // Within the limit the body keeps its own facing.
    assert_eq!(reachable_body_yaw(0.0, 0.0), 0.0);
    assert_eq!(reachable_body_yaw(0.0, 90.0), 0.0);
    assert_eq!(reachable_body_yaw(0.0, -90.0), 0.0);
    // Past it, the body turns to keep the head exactly at the limit.
    assert_eq!(reachable_body_yaw(0.0, 95.0), 95.0 - MAX_HEAD_TURN);
    assert_eq!(reachable_body_yaw(0.0, -170.0), -170.0 + MAX_HEAD_TURN);
    // Angles wrap: 350 -> 100 is +110, so the body lands at 10.
    assert_eq!(reachable_body_yaw(350.0, 100.0), 100.0 - MAX_HEAD_TURN);
}

#[test]
fn the_neck_limit_holds_for_every_head_angle() {
    for head in (-720..=720).step_by(15) {
        let head = head as f32;
        let body = reachable_body_yaw(37.0, head);
        let delta = (head - body + 180.0).rem_euclid(360.0) - 180.0;
        assert!(
            delta.abs() <= MAX_HEAD_TURN + 1e-3,
            "head {head} leaves body {body} {delta} deg apart"
        );
    }
}
