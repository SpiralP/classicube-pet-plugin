//! The pet's walk cycle, mirroring ClassiCube's `AnimatedComp`.
//!
//! The engine animates only the entities it ticks: `Entity_Tick` advances
//! `Entity.Anim` and the entity's `RenderModel` callback fills in the joint
//! angles. The pet is a standalone entity rendered from our own hook, so
//! nothing would ever move its `Anim` and every model -- the built-in chicken
//! and humanoid alike, plus any custom-model animation that reads `WalkTime` --
//! would slide around stiff-legged. These two pieces reproduce the engine's
//! math, once per render frame, into `Entity.Anim`.

#[cfg(test)]
mod tests;

use std::f32::consts::{PI, TAU};

/// Max leg swing at full walk speed, radians (`ANIM_LEG_MAX`).
const LEG_MAX: f32 = 80.0 * PI / 180.0;
/// Max arm/wing swing, radians (`ANIM_ARM_MAX`).
const ARM_MAX: f32 = 60.0 * PI / 180.0;
/// Idle arm sway, radians (`ANIM_IDLE_MAX`).
const IDLE_MAX: f32 = 3.0 * PI / 180.0;
/// Idle sway speeds, radians/sec (`ANIM_IDLE_XPERIOD`/`ZPERIOD`).
const IDLE_X_PERIOD: f32 = TAU / 5.0;
const IDLE_Z_PERIOD: f32 = TAU / 3.5;
/// Speed, blocks/sec, at which the legs start swinging. Matches the engine's
/// `distance > 0.05` blocks per 1/20 s tick.
const WALK_THRESHOLD_SPEED: f32 = 1.0;

/// Walk cycle state: how far through the stride the legs are and how strongly
/// they swing (0 = standing still, 1 = full swing).
#[derive(Default)]
pub struct WalkAnim {
    walk_time: f32,
    swing: f32,
}

/// Joint angles for one frame, radians, laid out like `AnimatedComp_GetCurrent`.
pub struct WalkJoints {
    /// Fed to custom-model animations (`CustomModelAnimType_Spin` etc.).
    pub walk_time: f32,
    /// Fed to custom-model animations (`SinRotate` etc.).
    pub swing: f32,
    pub left_leg_x: f32,
    pub right_leg_x: f32,
    pub left_arm_x: f32,
    pub right_arm_x: f32,
    pub left_arm_z: f32,
    pub right_arm_z: f32,
    /// Vertical model bob, blocks.
    pub bobbing: f32,
}

impl WalkAnim {
    /// Advance one frame: `distance` is the horizontal movement in blocks and
    /// `delta` the frame time in seconds. The engine feeds this from tick
    /// positions; the pet moves per frame, so it passes the frame's own
    /// displacement.
    pub fn advance(&mut self, distance: f32, delta: f32) {
        if distance > delta * WALK_THRESHOLD_SPEED {
            // 2 radians per block: the engine's `distance * 2 * (20 * delta)`
            // uses a per-tick distance, which cancels back to `distance * 2`.
            self.walk_time += distance * 2.0;
            self.swing = (self.swing + delta * 3.0).min(1.0);
        } else {
            self.swing = (self.swing - delta * 3.0).max(0.0);
        }
    }

    /// This frame's joint angles. `game_time` is seconds (`Game.Time`), used
    /// for the idle arm sway the engine applies to every walking model.
    pub fn joints(&self, game_time: f32) -> WalkJoints {
        let idle_x = (game_time * IDLE_X_PERIOD).sin() * IDLE_MAX;
        let idle_z = (game_time * IDLE_Z_PERIOD).cos() * IDLE_MAX + IDLE_MAX;
        let cos = self.walk_time.cos();
        let left_leg_x = -(cos * self.swing * LEG_MAX);
        let left_arm_x = cos * self.swing * ARM_MAX - idle_x;
        let left_arm_z = -idle_z;
        WalkJoints {
            walk_time: self.walk_time,
            swing: self.swing,
            left_leg_x,
            right_leg_x: -left_leg_x,
            left_arm_x,
            right_arm_x: -left_arm_x,
            left_arm_z,
            right_arm_z: -left_arm_z,
            bobbing: cos.abs() * self.swing * (4.0 / 16.0),
        }
    }
}
