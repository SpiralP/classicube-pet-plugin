use super::*;

/// One second of walking at `speed` blocks/sec, in frames of `frame_rate` Hz.
fn walk_for(anim: &mut WalkAnim, speed: f32, seconds: f32, frame_rate: f32) {
    let delta = 1.0 / frame_rate;
    for _ in 0..(seconds * frame_rate) as u32 {
        anim.advance(speed * delta, delta);
    }
}

#[test]
fn walking_swings_the_legs_and_wings() {
    let mut anim = WalkAnim::default();
    walk_for(&mut anim, 2.0, 1.0, 60.0);

    // Swing ramps at 3/sec, so a second of walking is at full strength.
    assert!(anim.swing > 0.99, "swing {}", anim.swing);
    // 2 radians per block walked (the engine's cadence).
    assert!((anim.walk_time - 4.0).abs() < 1e-3, "t {}", anim.walk_time);

    let mid_stride = anim.joints(0.0);
    assert!(mid_stride.left_leg_x.abs() > 0.5, "legs barely moved");
    assert!(mid_stride.left_arm_x.abs() > 0.5, "arms barely moved");
}

#[test]
fn the_legs_and_arms_swing_opposite_each_other() {
    let anim = WalkAnim {
        walk_time: 0.0,
        swing: 1.0,
    };
    let j = anim.joints(0.0);
    // At walk_time 0 both legs are at the same extreme, mirrored.
    assert!((j.left_leg_x + LEG_MAX).abs() < 1e-4);
    assert!((j.left_leg_x + j.right_leg_x).abs() < 1e-4);
    assert!((j.left_arm_x - ARM_MAX).abs() < 1e-4);
    assert!((j.left_arm_x + j.right_arm_x).abs() < 1e-4);
    // ... and half a stride later they are at the other extreme.
    let half = WalkAnim {
        walk_time: PI,
        swing: 1.0,
    }
    .joints(0.0);
    assert!((half.left_leg_x - LEG_MAX).abs() < 1e-4);
    assert!((half.left_arm_x + ARM_MAX).abs() < 1e-4);
}

#[test]
fn the_walk_cycle_depends_on_distance_not_frame_rate() {
    let mut coarse = WalkAnim::default();
    walk_for(&mut coarse, 2.0, 1.0, 10.0);
    let mut fine = WalkAnim::default();
    walk_for(&mut fine, 2.0, 1.0, 120.0);

    assert!((coarse.walk_time - fine.walk_time).abs() < 1e-3);
    assert!((coarse.swing - fine.swing).abs() < 1e-3);
}

#[test]
fn standing_still_settles_the_legs() {
    let mut anim = WalkAnim::default();
    walk_for(&mut anim, 2.0, 1.0, 60.0);
    walk_for(&mut anim, 0.0, 1.0, 60.0);

    assert_eq!(anim.swing, 0.0);
    let j = anim.joints(0.0);
    assert_eq!(j.left_leg_x, 0.0);
    assert_eq!(j.bobbing, 0.0);
    // Only the engine's tiny idle arm sway remains, well under 1 degree.
    assert!(j.left_arm_x.abs() < 1e-6);
}

#[test]
fn crawling_below_walk_speed_does_not_swing_the_legs() {
    let mut anim = WalkAnim::default();
    walk_for(&mut anim, 0.5, 1.0, 60.0);

    assert_eq!(anim.swing, 0.0);
    assert_eq!(anim.walk_time, 0.0);
}
