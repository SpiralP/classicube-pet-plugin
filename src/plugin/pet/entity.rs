#[cfg(test)]
mod tests;

use std::{collections::VecDeque, mem, os::raw::c_int};

use classicube_sys::{
    Entity, Entity_Init, Entity_SetModel, EntityVTABLE, Game, Lighting, LocationUpdate,
    Model_Render, OwnedString, PACKEDCOL_WHITE, PackedCol, Vec3, cc_bool,
};

use super::{
    anim::WalkAnim,
    memory::Memory,
    nav::Nav,
    pathfind::{Cell, Grid as _, aim_at},
};

pub(super) const PET_MODEL: &str = "chicken";
pub(super) const PET_MODEL_SCALE: f32 = 0.5;

/// Max degrees the head may turn away from the body's forward direction.
/// ClassiCube draws head parts rotated by `Yaw - RotY`, so a larger offset
/// visibly breaks the neck.
const MAX_HEAD_TURN: f32 = 90.0;

/// The body yaw that keeps `head_yaw` within `MAX_HEAD_TURN` of it: when the
/// head has turned farther the body follows, rather than the head overshooting.
fn reachable_body_yaw(body_yaw: f32, head_yaw: f32) -> f32 {
    let delta = (head_yaw - body_yaw + 180.0).rem_euclid(360.0) - 180.0;
    if delta > MAX_HEAD_TURN {
        head_yaw - MAX_HEAD_TURN
    } else if delta < -MAX_HEAD_TURN {
        head_yaw + MAX_HEAD_TURN
    } else {
        body_yaw
    }
}

/// The spec passed to `Entity_SetModel`: model name plus a `|scale` suffix
/// that ClassiCube parses into the entity's `ModelScale`.
fn model_spec(name: &str) -> String {
    format!("{name}|{PET_MODEL_SCALE}")
}

pub struct PetEntity {
    pub entity: Box<Entity>,
    // VTABLE must be heap-allocated: the entity holds a raw pointer to it that
    // must remain valid for the lifetime of the PetEntity.
    _vtable: Box<EntityVTABLE>,
    /// The pet's own decaying map of seen cells, used by planning.
    pub memory: Memory,
    /// Follow loop. Owned plain data, dropped with the pet on Free, so reload
    /// safety is free.
    pub nav: Nav,
    /// Fall velocity in blocks/sec (negative = down), 0 while grounded. Owned
    /// plain data, dropped with the pet on Free.
    pub fall_vy: f32,
    /// Walk-cycle state driving the model's leg/arm/wing animation.
    walk_anim: WalkAnim,
    /// Whether the pet is in the world at all. False until the player summons
    /// it (`/client pet come` or `here`); a hidden pet neither renders,
    /// navigates, nor remembers terrain.
    pub spawned: bool,
}

impl PetEntity {
    pub fn new() -> Self {
        let vtable = Box::new(EntityVTABLE {
            Tick: Some(noop_tick),
            Despawn: Some(noop_despawn),
            SetLocation: Some(noop_set_location),
            GetCol: Some(get_col),
            RenderModel: Some(noop_render_model),
            ShouldRenderName: Some(should_render_name),
        });

        let mut entity: Box<Entity> = Box::new(unsafe { mem::zeroed() });

        // SAFETY: entity is a valid, zeroed Entity struct.
        unsafe { Entity_Init(&mut entity) };

        // Give the pet its own model + scale, independent of the local player.
        // Position and rotation default to world origin / no rotation; future
        // movement code mutates entity.Position / entity.Yaw etc. directly.
        let spec = OwnedString::new(model_spec(PET_MODEL));
        // SAFETY: entity is a valid initialized Entity; spec outlives the call.
        unsafe { Entity_SetModel(&mut *entity, spec.as_cc_string()) };

        entity.VTABLE = vtable.as_ref();

        Self {
            entity,
            _vtable: vtable,
            memory: Memory::new(),
            nav: Nav::new(),
            fall_vy: 0.0,
            walk_anim: WalkAnim::default(),
            spawned: false,
        }
    }

    /// Move the pet to a world position + view angles. Pure field writes; the
    /// next `update_and_render` draws it at the new transform.
    pub fn set_transform(&mut self, position: Vec3, pitch: f32, yaw: f32, rot: [f32; 3]) {
        let e = self.entity.as_mut();
        e.Position = position;
        e.Pitch = pitch;
        e.Yaw = yaw;
        let [rot_x, rot_y, rot_z] = rot;
        e.RotX = rot_x;
        e.RotY = rot_y;
        e.RotZ = rot_z;
        // A teleported pet starts at rest; leftover fall speed would make it
        // drop away from the new position immediately.
        self.fall_vy = 0.0;
    }

    /// Swap the pet to a different model. Texture state (`TextureId`,
    /// `SkinType`) is managed by `pet::skin` and the skin fields (`SkinRaw`,
    /// `NonHumanSkin`) by `copy_skin_from`; none are touched here --
    /// `Entity_SetModel` does not modify those fields, so an already-applied
    /// owned skin persists across a model swap.
    pub fn set_model(&mut self, name: &str) {
        let spec = OwnedString::new(model_spec(name));
        // SAFETY: entity is a valid initialized Entity; spec outlives the call.
        unsafe { Entity_SetModel(&mut *self.entity, spec.as_cc_string()) };
    }

    /// Mirror the skin fields ClassiCube's `Entity_SetSkin` writes -- `SkinRaw`
    /// and `NonHumanSkin` -- from the source entity (the player whose model the
    /// pet is copying). `Model_ApplyTexture` honours `e.TextureId` only when
    /// `model.usesHumanSkin || e.NonHumanSkin`, so mirroring `NonHumanSkin`
    /// makes the pet honour its own texture exactly when the source does.
    /// `SkinRaw` is inert on the standalone pet (it's not in `Entities.List`, so
    /// the engine's skin-fetch state machine never runs off it) but is copied to
    /// keep the pet a faithful clone. ClassiCube does the same `NonHumanSkin`
    /// copy when deriving the held-block entity (`HeldBlockRenderer.c`:
    /// `held_entity.NonHumanSkin = p->NonHumanSkin`).
    pub fn copy_skin_from(&mut self, src: &Entity) {
        self.entity.SkinRaw = src.SkinRaw;
        self.entity.NonHumanSkin = src.NonHumanSkin;
    }

    /// Mirror the source entity's `ModelBlock` -- the block id the shared
    /// `"block"` model renders. For a block model (`/model stone`) the id lives
    /// only in `ModelBlock`, never in the model name; without this mirror the
    /// pet's block model renders `BLOCK_AIR` (nothing). For non-block models the
    /// source's `ModelBlock` is `BLOCK_AIR` and this is a no-op.
    ///
    /// Must be called *after* `set_model`, because `Entity_SetModel` resets
    /// `ModelBlock` to `BLOCK_AIR` unconditionally. Mirrors `HeldBlockRenderer.c`:
    /// `held_entity.ModelBlock = held_block`.
    pub fn copy_model_block_from(&mut self, src: &Entity) {
        self.entity.ModelBlock = src.ModelBlock;
    }

    /// Revert the pet to its built-in default model. PET_MODEL is built-in and
    /// never freed by the engine, so after this `entity.Model` can no longer
    /// dangle even when every custom-model slot is freed (Game_Reset's
    /// CustomModel_FreeAll, or the server reusing the slot). Skin is cleared
    /// separately by the caller via `skin::clear()`.
    pub fn reset_to_default_model(&mut self) {
        self.set_model(PET_MODEL);
    }

    pub fn position(&self) -> Vec3 {
        self.entity.Position
    }

    /// Replace the current walk path with `waypoints`. Any in-progress walk is
    /// discarded; the pet immediately starts heading for the first new waypoint.
    pub fn set_walk_path(&mut self, waypoints: VecDeque<Vec3>) {
        self.nav.walk_path = waypoints;
    }

    /// Called every frame from the render hook to advance the walk (if any),
    /// apply gravity, and draw the pet. `delta` is the frame delta in seconds
    /// from ClassiCube's `RenderModel` callback; `owner` is the local player's
    /// feet cell and `owner_eye` their eye position, both `None` when there is
    /// no world. Returns `true` when the pet should be teleported to the owner
    /// (stuck, or fell out of the world). Must run on the render thread.
    pub fn update_and_render(
        &mut self,
        delta: f32,
        owner: Option<Cell>,
        owner_eye: Option<Vec3>,
    ) -> bool {
        if !self.spawned {
            return false;
        }
        self.observe(delta);
        let mut teleport = self.nav.update(self.entity.Position, owner, &self.memory);

        let mut pos = self.entity.Position;
        if !self.nav.walk_path.is_empty() {
            let result = super::pathfind::step_walk(
                pos,
                self.entity.Pitch,
                self.entity.Yaw,
                self.entity.RotY,
                &mut self.nav.walk_path,
                delta,
            );
            // step_walk advances XZ only; Y is step_fall's job below.
            pos = result.position;
            // Body and head both turn toward the travel direction, eased by
            // TURN_RATE; the head pitch levels off.
            self.entity.Pitch = result.head_pitch;
            self.entity.Yaw = result.head_yaw;
            self.entity.RotY = result.body_yaw;
        } else if let Some(yaw) = self.nav.look_yaw(self.entity.Yaw, delta) {
            // No route: sweep only the head. Perception reads `Yaw` and so do
            // ClassiCube's head parts (`Model_SetupState` rotates them by
            // `Yaw - RotY`), so the pet visibly looks around while `RotY` keeps
            // the body planted where it stood. The sweep maps the ground
            // behind the pet so the next plan can route around instead of the
            // pet standing blind until it teleports.
            self.entity.Yaw = yaw;
            self.entity.Pitch = 0.0;
        } else if let (true, Some(eye)) = (self.nav.is_idle(), owner_eye) {
            // Standing beside the owner: the head follows their eyes instead
            // of freezing wherever the walk left it.
            if let Some((pitch, yaw)) = aim_at(self.eye_position(), eye) {
                self.entity.Pitch = pitch;
                self.entity.Yaw = yaw;
            }
        }
        // A neck only turns so far: when the head ends up more than
        // `MAX_HEAD_TURN` from the body (the stuck sweep, an idle look behind),
        // the body follows it.
        self.entity.RotY = reachable_body_yaw(self.entity.RotY, self.entity.Yaw);

        // Gravity runs every frame, walking or not: a pet with no floor under
        // it (walked off a ledge, summoned mid-air, ground broken away) falls
        // instead of hanging there. The footprint is Entity.Size (collision
        // size x ModelScale) centered on Position, matching AABB_Make /
        // Respawn_HighestSolidY; the pre-move feet_y is the search hint.
        if super::pathfind::world_is_loaded() {
            let size = self.entity.Size;
            let (hx, hz) = (size.x * 0.5, size.z * 0.5);
            let fall = super::pathfind::step_fall(
                &super::pathfind::WorldGrid,
                pos.x - hx,
                pos.x + hx,
                pos.z - hz,
                pos.z + hz,
                pos.y,
                self.fall_vy,
                delta,
            );
            pos.y = fall.y;
            self.fall_vy = fall.vy;
            // Fell out of the world: nothing below can ever catch it, so
            // recover like a stuck follow does.
            teleport |= fall.y < 0.0;
        }
        let moved = (pos.x - self.entity.Position.x).hypot(pos.z - self.entity.Position.z);
        self.entity.Position = pos;
        self.animate(moved, delta);

        let e = self.entity.as_mut();
        // SAFETY: entity.Model is set at construction by Entity_SetModel and is
        // never null; entity is a valid Entity.
        unsafe { Model_Render(e.Model, e) };
        teleport
    }

    /// Advance the walk cycle by this frame's horizontal movement and write the
    /// joint angles into `Entity.Anim`, which ClassiCube's models read while
    /// drawing (chicken legs/wings, humanoid limbs, custom-model animations).
    /// The engine does this only for entities it ticks; the pet is not in
    /// `Entities.List`, so it does it itself.
    fn animate(&mut self, moved: f32, delta: f32) {
        self.walk_anim.advance(moved, delta);
        // SAFETY: Game is a valid ClassiCube global, read on the render thread.
        let j = self.walk_anim.joints(unsafe { Game.Time as f32 });
        let anim = &mut self.entity.Anim;
        anim.WalkTime = j.walk_time;
        anim.Swing = j.swing;
        anim.LeftLegX = j.left_leg_x;
        anim.RightLegX = j.right_leg_x;
        anim.LeftArmX = j.left_arm_x;
        anim.RightArmX = j.right_arm_x;
        anim.LeftArmZ = j.left_arm_z;
        anim.RightArmZ = j.right_arm_z;
        anim.BobbingModel = j.bobbing;
    }

    /// `Entity_GetEyePosition`, mirrored: where the pet sees from. The idle
    /// head aim is computed from this rather than from the feet.
    fn eye_position(&self) -> Vec3 {
        let mut eye = self.entity.Position;
        eye.y += eye_height(&self.entity);
        eye
    }

    /// Tick the memory clock and, when due, rescan the local area of the real
    /// world. FFI-touching (`WorldGrid`), so only reachable from the render
    /// hook -- never from tests.
    fn observe(&mut self, delta: f32) {
        self.memory.advance(delta);
        if self.memory.sweep_due() {
            self.memory.sweep();
        }
        if !self.memory.observe_due() || !super::pathfind::world_is_loaded() {
            return;
        }
        let feet = Cell::from_pos(self.entity.Position);
        let yaw = self.entity.Yaw;
        self.memory.observe_area(feet, yaw, |x, y, z| {
            super::pathfind::WorldGrid.is_solid(x, y, z)
        });
    }
}

extern "C" fn noop_tick(_e: *mut Entity, _delta: f32) {}

extern "C" fn noop_despawn(_e: *mut Entity) {}

extern "C" fn noop_set_location(_e: *mut Entity, _update: *mut LocationUpdate) {}

/// `Entity_GetEyeHeight` mirrored: `Model->GetEyeY(e) * ModelScale.y`. Not
/// `CC_API`, and the model is only reachable through the entity's raw pointer.
/// A missing model or `GetEyeY` means no eye offset.
pub(super) fn eye_height(e: &Entity) -> f32 {
    // SAFETY: an entity's `Model` is set by `Entity_SetModel` and only cleared
    // when it is freed; the callback only reads the entity.
    unsafe {
        let Some(get_eye_y) = e.Model.as_ref().and_then(|model| model.GetEyeY) else {
            return 0.0;
        };
        get_eye_y(e as *const Entity as *mut Entity) * e.ModelScale.y
    }
}

/// Mirror ClassiCube's `Entity_GetColor` (`Entity.c`): sample the world
/// lighting engine at the pet's eye position so it darkens in shadow and
/// brightens in light, exactly like a real player/bot. Returning
/// `PACKEDCOL_WHITE` unconditionally made the pet fullbright.
///
/// `Entity_GetEyePosition`/`IVec3_Floor` aren't `CC_API`, so the eye position
/// is computed inline and floored (matches `Entity_GetEyeHeight`).
/// `Lighting.Color` is a `CC_VAR` global installed by the Lighting game
/// component before any world renders; fall back to white if it is somehow
/// unset (e.g. outside a world).
///
/// SAFETY: `e` is the live pet entity ClassiCube passes into `GetCol` on the
/// render thread.
extern "C" fn get_col(e: *mut Entity) -> PackedCol {
    unsafe {
        let ent = &*e;
        let x = ent.Position.x.floor() as c_int;
        let y = (ent.Position.y + eye_height(ent)).floor() as c_int;
        let z = ent.Position.z.floor() as c_int;
        match Lighting.Color {
            Some(color) => color(x, y, z),
            None => PACKEDCOL_WHITE,
        }
    }
}

extern "C" fn noop_render_model(_e: *mut Entity, _delta: f32, _t: f32) {}

extern "C" fn should_render_name(_e: *mut Entity) -> cc_bool {
    0
}
