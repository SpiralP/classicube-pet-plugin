//! Debug visualization of the pet's remembered map: one translucent box per
//! run of fresh remembered wall cells, tinted by how much of the TTL is left
//! (green = just seen, orange = about to be forgotten), plus a cyan box on
//! every cell of the path the pet is currently walking.
//!
//! The boxes are queued into ClassiCube's selection-box list (`Selections_Add`)
//! from the pet's render hook, and the engine draws that list inside the 3D
//! pass, after the map. Letting the engine draw means every box is
//! depth-tested against the world, blended, and layered under the held item,
//! the nametags and the HUD for free. Drawing our own quads from the render
//! hook would run *before* the map (`Entities_RenderModels` ordering) and erase
//! the world behind each box, and the 2D pass runs after the held item, so
//! anything drawn there paints over it.
//!
//! The list is a shared engine resource with one box per id, so the cells are
//! merged into slabs first - a wall collapses into one box - before filling it.
//! The pure [`visible_slabs`] pass is what the tests exercise.

#[cfg(test)]
mod tests;

use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
};

use classicube_sys::{IVec3, PackedCol, PackedCol_Make, Selections_Add, Selections_Remove, Vec3};

use super::{Cell, Memory};

/// Cells farther than this from the pet are not drawn.
const VIEW_RADIUS: f32 = 24.0;
/// Ids we hand to the engine: the whole list (0..=255). Other plugins and the
/// server's CPE SelectionBox extension share it, so their boxes are clobbered
/// while the overlay is on; merging keeps us from needing the space anyway.
const ID_COUNT: usize = 256;
const ALPHA: u8 = 100;
/// Path cells are tinted cyan, opaque enough to stand out over the walls.
const PATH_COLOR: PackedCol = PackedCol_Make(0, 200, 255, 180);
/// Freshness steps: cells in the same step merge into one slab and share a
/// tint. Eight steps keep the green -> orange gradient readable while still
/// letting a whole wall collapse into a single box.
const STEPS: u8 = 8;

/// A merged run of remembered cells, in cell coordinates. `max` is exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Slab {
    min: Cell,
    max: Cell,
    step: u8,
}

struct Overlay {
    enabled: bool,
    /// Boxes filled last frame; ids `used..previous` are removed this frame.
    used: usize,
}

thread_local! {
    // On by default: the overlay is the only way to see what the pet actually
    // remembers. `/client pet overlay` turns it off.
    static OVERLAY: RefCell<Overlay> = const {
        RefCell::new(Overlay { enabled: true, used: 0 })
    };
}

/// Flip the overlay on/off; returns the new state.
pub fn toggle() -> bool {
    OVERLAY.with_borrow_mut(|o| {
        o.enabled = !o.enabled;
        if !o.enabled {
            clear(o);
        }
        o.enabled
    })
}

/// Full teardown (plugin unload). The thread-local survives Init -> Free ->
/// Init, so this restores the startup state (enabled) rather than turning it
/// off.
pub fn shutdown() {
    OVERLAY.with_borrow_mut(|o| {
        clear(o);
        o.enabled = true;
    });
}

/// Drop every box we own.
fn clear(o: &mut Overlay) {
    for i in 0..o.used {
        // SAFETY: ids below ID_COUNT; removing a missing id is a no-op.
        unsafe { Selections_Remove(box_id(i)) };
    }
    o.used = 0;
}

/// Reconcile the engine's selection list with the fresh remembered walls
/// around `center` (the pet's position) and the current walk `path`. Called
/// from the 3D pass (the pet's render hook), so `Selections_Render` later in
/// the same frame draws them.
pub fn update(memory: &Memory, center: Vec3, path: &VecDeque<Vec3>) {
    OVERLAY.with_borrow_mut(|o| {
        let mut used = 0;
        if o.enabled {
            for (min, max, color) in boxes(memory, center, path) {
                add_box(used, min, max, color);
                used += 1;
            }
        }
        // Walls expired, the overlay shrank, or it was turned off: release the
        // ids we no longer fill.
        for i in used..o.used {
            // SAFETY: ids below ID_COUNT; removing a missing id is a no-op.
            unsafe { Selections_Remove(box_id(i)) };
        }
        o.used = used;
    });
}

/// The boxes to queue this frame, as `(min, max, color)`: one per path
/// waypoint cell first -- the path is what the pet is doing right now and must
/// survive the id cap -- then the remembered walls. Pure: no FFI, safe in
/// tests.
fn boxes(memory: &Memory, center: Vec3, path: &VecDeque<Vec3>) -> Vec<(Cell, Cell, PackedCol)> {
    let mut boxes: Vec<_> = path
        .iter()
        .take(ID_COUNT)
        .map(|&w| {
            let min = Cell::from_pos(w);
            let max = Cell {
                x: min.x + 1,
                y: min.y + 1,
                z: min.z + 1,
            };
            (min, max, PATH_COLOR)
        })
        .collect();
    let room = ID_COUNT - boxes.len();
    boxes.extend(
        visible_slabs(memory, center)
            .into_iter()
            .take(room)
            .map(|s| (s.min, s.max, box_color(s.step))),
    );
    boxes
}

/// Fresh remembered walls within `VIEW_RADIUS` of `center`, merged into slabs,
/// nearest first and capped at `ID_COUNT`. Pure: no FFI, safe in tests.
fn visible_slabs(memory: &Memory, center: Vec3) -> Vec<Slab> {
    let mut slabs = merge(memory, center);
    // Nearest first, so the cap keeps what surrounds the pet.
    slabs.sort_unstable_by(|a, b| dist2(a.middle(), center).total_cmp(&dist2(b.middle(), center)));
    slabs.truncate(ID_COUNT);
    slabs
}

/// Greedy 3D merge of adjacent same-freshness cells into box runs: extend along
/// X, then whole rows along Z, then whole slabs along Y.
fn merge(memory: &Memory, center: Vec3) -> Vec<Slab> {
    let mut pending: HashMap<Cell, u8> = memory
        .fresh_walls()
        .filter(|(cell, _)| in_view(*cell, center))
        .map(|(cell, remaining)| (cell, step(remaining)))
        .collect();

    // Deterministic seed order, so the merge is reproducible.
    let mut seeds: Vec<Cell> = pending.keys().copied().collect();
    seeds.sort_unstable_by_key(|c| (c.y, c.z, c.x));

    let mut slabs = Vec::new();
    for seed in seeds {
        let Some(&step) = pending.get(&seed) else {
            continue;
        };
        let mut max = seed;

        while pending.get(&Cell {
            x: max.x + 1,
            ..max
        }) == Some(&step)
        {
            max.x += 1;
        }
        'z: loop {
            for x in seed.x..=max.x {
                if pending.get(&Cell {
                    x,
                    y: max.y,
                    z: max.z + 1,
                }) != Some(&step)
                {
                    break 'z;
                }
            }
            max.z += 1;
        }
        'y: loop {
            for x in seed.x..=max.x {
                for z in seed.z..=max.z {
                    if pending.get(&Cell { x, y: max.y + 1, z }) != Some(&step) {
                        break 'y;
                    }
                }
            }
            max.y += 1;
        }

        for x in seed.x..=max.x {
            for y in seed.y..=max.y {
                for z in seed.z..=max.z {
                    pending.remove(&Cell { x, y, z });
                }
            }
        }
        slabs.push(Slab {
            min: seed,
            max: Cell {
                x: max.x + 1,
                y: max.y + 1,
                z: max.z + 1,
            },
            step,
        });
    }
    slabs
}

impl Slab {
    fn middle(self) -> Vec3 {
        Vec3 {
            x: ((self.min.x + self.max.x) as f32) / 2.0,
            y: ((self.min.y + self.max.y) as f32) / 2.0,
            z: ((self.min.z + self.max.z) as f32) / 2.0,
        }
    }
}

fn dist2(a: Vec3, b: Vec3) -> f32 {
    let (dx, dy, dz) = (a.x - b.x, a.y - b.y, a.z - b.z);
    dx * dx + dy * dy + dz * dz
}

fn in_view(cell: Cell, center: Vec3) -> bool {
    let dx = cell.x as f32 + 0.5 - center.x;
    let dy = cell.y as f32 + 0.5 - center.y;
    let dz = cell.z as f32 + 0.5 - center.z;
    dx * dx + dy * dy + dz * dz <= VIEW_RADIUS * VIEW_RADIUS
}

/// Which freshness step a remaining-TTL fraction falls in.
fn step(remaining: f32) -> u8 {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "t is clamped to 0..=1 and scaled by STEPS, so it fits in a u8"
    )]
    let s = (remaining.clamp(0.0, 1.0) * f32::from(STEPS - 1)).round() as u8;
    s.min(STEPS - 1)
}

/// Green when just seen, orange as the TTL runs out.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "t is clamped to 0..=1, so the product is a valid 0..=255 byte"
)]
fn freshness_color(t: f32) -> PackedCol {
    let t = t.clamp(0.0, 1.0);
    PackedCol_Make(((1.0 - t) * 255.0) as u8, (t * 255.0) as u8, 0, ALPHA)
}

fn box_color(step: u8) -> PackedCol {
    freshness_color(f32::from(step) / f32::from(STEPS - 1))
}

fn box_id(i: usize) -> u8 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "i < ID_COUNT = 256, so the cast is exact"
    )]
    let id = i as u8;
    id
}

fn add_box(i: usize, min: Cell, max: Cell, color: PackedCol) {
    let p1 = IVec3 {
        x: min.x,
        y: min.y,
        z: min.z,
    };
    let p2 = IVec3 {
        x: max.x,
        y: max.y,
        z: max.z,
    };
    // SAFETY: ids below ID_COUNT; p1/p2 outlive the call.
    unsafe { Selections_Add(box_id(i), &p1, &p2, color) };
}
