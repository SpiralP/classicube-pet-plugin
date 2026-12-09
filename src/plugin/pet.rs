mod anim;
mod entity;
mod memory;
mod nav;
mod pathfind;
mod skin;

use std::{
    cell::RefCell,
    ffi::{CStr, c_char},
    rc::{Rc, Weak},
};

use classicube_helpers::{
    entities::{ENTITY_SELF_ID, Entity},
    events::gfx::{ContextLostEventHandler, ContextRecreatedEventHandler},
    local_player_vtable_hook::{LocalPlayerVTableHook, LocalPlayerVTableHooks},
};
use classicube_sys::OwnedScreen;
use pathfind::Cell;
use tracing::debug;

use self::entity::PetEntity;
use crate::plugin::module::Module;

thread_local!(
    // Weak handle to the live pet so the chat command can reach it. The
    // PetModule field below holds the sole strong Rc; this self-heals to a
    // dead Weak on free, making a command during the reload gap a no-op.
    static PET: RefCell<Weak<RefCell<PetEntity>>> = const { RefCell::new(Weak::new()) };
);

pub struct PetModule {
    /// RAII handle for our chain-safe `RenderModel` hook on the local player.
    /// `None` until the local player entity exists. Dropping it on `free`
    /// restores the prior VTABLE when we are the chain head, or clears our
    /// callback so a buried trampoline forwards transparently. The helper owns
    /// all install/uninstall/reload-safety logic.
    hook: Option<LocalPlayerVTableHook>,
    // Sole strong owner of the pet; render closure + command hold only Weak.
    #[expect(
        dead_code,
        reason = "kept alive to preserve the Weak handles in PET and the render closure"
    )]
    pet: Rc<RefCell<PetEntity>>,
    // Memory overlay draw screen; dropping it unregisters from the GUI.
    _overlay: OwnedScreen,
    // RAII graphics context event handlers for pet skin texture lifecycle.
    _ctx_lost: ContextLostEventHandler,
    _ctx_recreated: ContextRecreatedEventHandler,
}

impl PetModule {
    pub fn init() -> Self {
        let pet = Rc::new(RefCell::new(PetEntity::new()));
        PET.with_borrow_mut(|slot| *slot = Rc::downgrade(&pet));
        let weak = Rc::downgrade(&pet);
        let hooks = LocalPlayerVTableHooks {
            render_model: Some(Box::new(move |local_player, delta, t, original| {
                // Forward to the original first so the local player (and
                // anything chained below us) renders, then draw the pet.
                // SAFETY: `original` is the next-in-chain RenderModel fn the
                // helper saved at push time; `local_player` is the live,
                // non-null entity the engine passed into this dispatch.
                unsafe { original(local_player, delta, t) };
                // SAFETY: the hook only runs for the live local player entity.
                let local = pathfind::world_is_loaded().then(|| unsafe { &*local_player });
                let owner = local.map(|p| Cell::from_pos(p.Position));
                // The pet's head follows the owner's eyes while parked.
                let owner_eye = local.map(|p| {
                    let mut eye = p.Position;
                    eye.y += entity::eye_height(p);
                    eye
                });
                if let Some(pet) = weak.upgrade() {
                    let teleport = pet.borrow_mut().update_and_render(delta, owner, owner_eye);
                    if teleport {
                        // Pet is stuck: fall back to a teleport. Drops the pet
                        // borrow first (bring_pet_to_player re-borrows PET).
                        bring_pet_to_player();
                    }
                    // Debug overlay: snapshot the remembered cells for our
                    // GUI screen to draw after the map.
                    let pet = pet.borrow();
                    memory::overlay::update(&pet.memory, pet.position(), &pet.nav.walk_path);
                }
            })),
            ..Default::default()
        };
        let (ctx_lost, ctx_recreated) = skin::install_context_handlers();
        Self {
            hook: Some(LocalPlayerVTableHook::install(hooks)),
            pet,
            _overlay: memory::overlay::install(),
            _ctx_lost: ctx_lost,
            _ctx_recreated: ctx_recreated,
        }
    }
}

impl Module for PetModule {
    fn reset(&mut self) {
        // Game_Reset (disconnect / local map load) zeroes every custom-model
        // slot via CustomModel_FreeAll. Revert to the built-in default first so
        // the pet's entity.Model never dangles; built-ins are never freed, so
        // this is safe regardless of whether our reset runs before or after the
        // engine's. Clear the owned skin texture too.
        reset_pet_to_default_model();
        // Discard any in-progress walk path; the old coordinates belong to the
        // previous map and would move the pet to the wrong place if kept.
        if let Some(pet) = PET.with_borrow(Weak::upgrade) {
            let mut pet = pet.borrow_mut();
            // Cells seen on the previous map are meaningless here, and the
            // follow timers run on the memory clock that restarts with them.
            pet.nav.reset();
            pet.memory.clear();
            // A new map starts without a pet; `/client pet come`/`here`
            // brings it back.
            pet.spawned = false;
        }
    }

    fn free(&mut self) {
        self.hook = None;
        // Releases the overlay's vertex buffer and resets its state.
        memory::overlay::shutdown();
        // Release the owned GPU texture and unsubscribe context handlers (done
        // automatically when _ctx_lost/_ctx_recreated drop after this fn).
        skin::clear();
    }
}

/// Revert the pet to its built-in default model and drop the owned skin
/// texture. Safe to call without a live world. Returns `false` (no-op) if the
/// pet is gone (between Free and the next Init).
pub fn reset_pet_to_default_model() -> bool {
    let Some(pet) = PET.with_borrow(Weak::upgrade) else {
        return false;
    };
    pet.borrow_mut().reset_to_default_model();
    skin::clear();
    true
}

/// Apply `model_name` to the pet and kick off an async download of the skin
/// from `skin_source_id` to build an owned GPU texture. Returns `false` if the
/// pet or the source entity is not available.
pub fn set_pet_model(model_name: &str, skin_source_id: u8) -> bool {
    let Some(pet) = PET.with_borrow(Weak::upgrade) else {
        return false;
    };
    pet.borrow_mut().set_model(model_name);

    // DeleteSkin-equivalent: drop the old owned texture + reset the pet's skin
    // fields so the new model shows its default texture until the new skin
    // downloads (mirrors Entity_SetSkin's leading DeleteSkin call). Must run
    // with no outstanding pet borrow -- skin::clear borrows the same PET cell.
    skin::clear();

    // Mirror the source entity's skin fields (SkinRaw + NonHumanSkin) and
    // ModelBlock onto the pet, then capture the skin name for the async
    // re-fetch.
    //
    // NonHumanSkin: makes the pet honour its own TextureId exactly when the
    // source model does (Model_ApplyTexture uses
    // `model.usesHumanSkin || e.NonHumanSkin`); otherwise a non-human/custom
    // model would ignore the pet's downloaded skin.
    //
    // ModelBlock: for a block model (`/model stone`) the block id lives only in
    // this field -- the model name is always the generic "block". Without the
    // mirror the pet's ModelBlock stays BLOCK_AIR (from Entity_SetModel's reset)
    // and BlockModel_Draw returns immediately, rendering nothing. For non-block
    // models ModelBlock is BLOCK_AIR on the source too, so the copy is a no-op.
    // Must run after set_model (which resets ModelBlock to BLOCK_AIR first).
    // Same pattern as HeldBlockRenderer.c: `held_entity.ModelBlock = held_block`.
    //
    // SAFETY: skin_source_id names a live entity in-world; the borrow is
    // transient.
    let skin_name = unsafe {
        let Some(source) = Entity::from_id(skin_source_id) else {
            return false;
        };
        let inner = source.get_inner();
        pet.borrow_mut().copy_skin_from(inner);
        pet.borrow_mut().copy_model_block_from(inner);
        // SkinRaw is a NUL-terminated char[64]; treat bytes as a C string.
        let ptr = inner.SkinRaw.as_ptr() as *const c_char;
        CStr::from_ptr(ptr).to_string_lossy().into_owned()
        // source (and the inner borrow) dropped here
    };

    skin::request_player_skin(skin_name);
    true
}

/// Apply `model_name` to the pet without copying a skin from any in-world
/// entity. Used when loading a model from disk (`/pet load`), where no source
/// entity exists to read a skin from. The pet renders with its default texture
/// until (if ever) a skin is supplied. Returns `false` if the pet is gone.
pub fn set_pet_model_no_skin(model_name: &str) -> bool {
    let Some(pet) = PET.with_borrow(Weak::upgrade) else {
        return false;
    };
    pet.borrow_mut().set_model(model_name);
    // Drop any prior owned skin texture so the new model shows its default
    // texture rather than a stale one from a previous model.
    skin::clear();
    true
}

/// Turn follow mode on (`/client pet come`: walk to the owner, then keep up)
/// or off (`/client pet stay`: park). Returns `false` if the pet is gone.
pub fn set_pet_follow(follow: bool) -> bool {
    let Some(pet) = PET.with_borrow(Weak::upgrade) else {
        return false;
    };
    pet.borrow_mut().nav.set_follow(follow);
    true
}

/// Toggle the debug overlay that draws the cells the pet remembers. Returns
/// the new state (true = on).
pub fn toggle_memory_overlay() -> bool {
    memory::overlay::toggle()
}

/// Teleport the pet to the local player's current position and view angles.
/// Returns `false` if the pet is gone (between Free and the next Init) or
/// there is no local player entity yet (e.g. at the main menu).
pub fn bring_pet_to_player() -> bool {
    let Some(pet) = PET.with_borrow(Weak::upgrade) else {
        return false;
    };
    // SAFETY: ENTITY_SELF_ID always exists in-world; the borrow is transient
    // and the wrapped in-game entity outlives this call.
    let Some(local_player) = (unsafe { Entity::from_id(ENTITY_SELF_ID) }) else {
        return false;
    };
    let position = local_player.get_position();
    let [pitch, yaw] = local_player.get_head();
    let rot = local_player.get_rot();
    // Land beside the player, never inside them; the pet's cell center is one
    // block off with the same facing.
    let destination = if pathfind::world_is_loaded() {
        let cell = pathfind::beside(&pathfind::WorldGrid, Cell::from_pos(position));
        pathfind::waypoints(&[cell])[0]
    } else {
        position
    };
    let mut pet = pet.borrow_mut();
    pet.spawned = true;
    pet.set_transform(destination, pitch, yaw, rot);
    true
}

/// Make the pet walk to the local player's current position via A* pathfinding.
/// Snapshots the player's position at call time (one-shot walk). Falls back to
/// an instant teleport (`bring_pet_to_player`) when:
/// - the world is not loaded,
/// - the player is more than `MAX_PATH_DISTANCE` cells away (Manhattan),
/// - no walkable path exists.
///
/// Returns `false` if the pet or local player is not available.
pub fn walk_pet_to_player() -> bool {
    let Some(pet) = PET.with_borrow(Weak::upgrade) else {
        return false;
    };
    // SAFETY: ENTITY_SELF_ID always exists in-world; the borrow is transient.
    let Some(local_player) = (unsafe { Entity::from_id(ENTITY_SELF_ID) }) else {
        return false;
    };
    let player_pos = local_player.get_position();

    // A hidden pet has no meaningful position to walk from (it sits at the
    // origin), so `come` spawns it directly at the owner.
    if !pet.borrow().spawned {
        return bring_pet_to_player();
    }

    if !pathfind::world_is_loaded() {
        debug!("walk_pet_to_player: world not loaded, teleporting pet to player");
        return bring_pet_to_player();
    }

    let pet_pos = pet.borrow().position();
    let pet_cell = Cell::from_pos(pet_pos);
    let goal_cell = Cell::from_pos(player_pos);

    let horiz_dist = (pet_cell.x - goal_cell.x).abs() + (pet_cell.z - goal_cell.z).abs();
    if horiz_dist > pathfind::MAX_PATH_DISTANCE {
        debug!(
            horiz_dist,
            max = pathfind::MAX_PATH_DISTANCE,
            "walk_pet_to_player: pet too far from player, teleporting"
        );
        return bring_pet_to_player();
    }

    // Plan over the pet's own decaying memory, not the omniscient world grid:
    // it only walks ground it has personally seen, creeping toward the player
    // when they are past it. Scoped so the borrow is released before
    // `set_walk_path` below.
    let found = {
        let pet = pet.borrow();
        nav::plan(&pet.memory, pet_cell, goal_cell)
    };
    match found {
        Some(path) => {
            pet.borrow_mut().set_walk_path(path);
            true
        }
        // No path found (walled off, out of mapped ground, search budget).
        None => {
            debug!(
                pet_cell = ?pet_cell,
                goal_cell = ?goal_cell,
                "walk_pet_to_player: no path found, teleporting pet to player"
            );
            bring_pet_to_player()
        }
    }
}
