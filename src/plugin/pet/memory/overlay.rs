//! Debug visualization of the pet's remembered map: one translucent box per
//! run of fresh remembered wall cells, tinted by how much of the TTL is left
//! (green = just seen, orange = about to be forgotten), plus a cyan box on
//! every cell of the path the pet is currently walking.
//!
//! The boxes are drawn by our own [`OwnedScreen`], just below the HUD. A GUI
//! screen renders inside the 2D pass, i.e. *after* the map has filled the
//! depth buffer, so re-loading the 3D camera matrices the frame was drawn with
//! and turning depth testing back on gives the same result the engine's
//! selection list has (boxes are depth-tested against the world and sit under
//! the held item, the nametags and the HUD) without the list's 256-id cap and
//! without clobbering other plugins' selection boxes. The 2D projection has to
//! be rebuilt afterwards, see [`ortho_matrix`]. Drawing from the pet's own
//! render hook is not an option: that runs before the map, so writing depth
//! there erases the world behind each box.
//!
//! The pure [`merge`]/[`vertices`] passes are what the tests exercise.

#[cfg(test)]
mod tests;

use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    ffi::c_void,
    ptr,
};

use classicube_sys::{
    Camera, Game, Gfx, Gfx_DrawVb_IndexedTris, Gfx_LoadMatrix, Gfx_LockDynamicVb,
    Gfx_SetAlphaBlending, Gfx_SetAlphaTest, Gfx_SetDepthTest, Gfx_SetDepthWrite,
    Gfx_SetVertexFormat, Gfx_UnlockDynamicVb, GfxResourceID, Matrix, MatrixType__MATRIX_PROJ,
    MatrixType__MATRIX_VIEW, OwnedGfxVertexBuffer, OwnedScreen, PackedCol, PackedCol_Make, Vec3,
    VertexColoured, VertexFormat__VERTEX_FORMAT_COLOURED, screen::Priority,
};

use super::{Cell, Memory};

/// Cells farther than this from the pet are not drawn.
const VIEW_RADIUS: f32 = 24.0;
const ALPHA: u8 = 100;
/// Path cells are a soft violet (170, 120, 255). The memory boxes own the
/// red-green range (green fresh -> orange stale), and cyan was a near-match for
/// sky and water, so violet is the one hue nothing else in the scene uses.
const PATH_COLOR: PackedCol = PackedCol_Make(170, 120, 255, 50);
/// Freshness steps: cells in the same step merge into one slab and share a
/// tint. Eight steps keep the green -> orange gradient readable while still
/// letting a whole wall collapse into a single box.
const STEPS: u8 = 8;
/// Boxes are grown by this much so a cell-sized box doesn't z-fight the block
/// it hugs -- the same trick the engine's selection boxes use.
const FACE_OFFSET: f32 = 1.0 / 32.0;
/// Vertex budget. The dynamic VB is allocated once for this many boxes, and
/// boxes past it are dropped (the farthest ones).
const MAX_BOXES: usize = 1024;
const VERTICES_PER_BOX: usize = 24;
const MAX_VERTICES: i32 = (MAX_BOXES * VERTICES_PER_BOX) as i32;

/// The six faces of a box, as vertex-index flags: bit 0 picks the max X, bit 1
/// the max Y, bit 2 the max Z. Same table as the engine's selection-box
/// `BuildFaces`, so the quads wind identically (both sides draw: face culling
/// is off outside the map pass).
const FACES: [u8; VERTICES_PER_BOX] = [
    0, 4, 5, 1, // y min
    2, 6, 7, 3, // y max
    0, 2, 3, 1, // z min
    4, 6, 7, 5, // z max
    0, 2, 6, 4, // x min
    1, 3, 7, 5, // x max
];

/// A merged run of remembered cells, in cell coordinates. `max` is exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Slab {
    min: Cell,
    max: Cell,
    step: u8,
}

/// One frame's boxes, snapshotted by the 3D pass for the GUI screen to draw.
struct Frame {
    vertices: Vec<VertexColoured>,
    /// The 3D camera matrices the vertices belong to: `Gfx_Begin2D` replaces
    /// both with the 2D ortho before the GUI screen runs.
    proj: Matrix,
    view: Matrix,
}

struct Overlay {
    enabled: bool,
    /// Taken by the GUI screen, so a frame whose 3D pass never ran (a menu
    /// blocks the world) draws nothing.
    pending: Option<Frame>,
    vb: Option<OwnedGfxVertexBuffer>,
}

thread_local! {
    // On by default: the overlay is the only way to see what the pet actually
    // remembers. `/client pet overlay` turns it off.
    static OVERLAY: RefCell<Overlay> = const {
        RefCell::new(Overlay { enabled: true, pending: None, vb: None })
    };
}

/// Flip the overlay on/off; returns the new state.
pub fn toggle() -> bool {
    OVERLAY.with_borrow_mut(|o| {
        o.enabled = !o.enabled;
        if !o.enabled {
            o.pending = None;
        }
        o.enabled
    })
}

/// Full teardown (plugin unload). The thread-local survives Init -> Free ->
/// Init, so this restores the startup state (enabled) rather than turning it
/// off.
pub fn shutdown() {
    OVERLAY.with_borrow_mut(|o| {
        o.enabled = true;
        o.pending = None;
        o.vb = None;
    });
}

/// Build and register the draw screen. The caller owns the handle: dropping it
/// unregisters the screen (`Gui_Remove`).
pub fn install() -> OwnedScreen {
    let mut screen = OwnedScreen::new();
    screen.on_render(render);
    screen.on_context_lost(drop_vb);
    screen.on_context_recreated(drop_vb);
    // `Gui_Add` keeps one screen per priority and evicts the incumbent, so
    // stay clear of the slots the other overlay plugins sit in (chat bubbles
    // at UnderHud, LiveSplit at UnderHud - 1). Still below the HUD, so the
    // hotbar, the chat and the crosshair draw on top of the boxes.
    screen.add(Priority::Custom(Priority::UnderHud.to_u8() - 2));
    screen
}

/// Snapshot the boxes for this frame. Called from the 3D pass (the pet's
/// render hook), so the camera matrices are the ones the map was drawn with.
pub fn update(memory: &Memory, center: Vec3, path: &VecDeque<Vec3>) {
    OVERLAY.with_borrow_mut(|o| {
        if !o.enabled {
            return;
        }
        // SAFETY: plain reads of C globals on the render thread, both written
        // earlier in this same 3D pass.
        let (proj, view, eye) = unsafe { (Gfx.Projection, Gfx.View, Camera.CurrentPos) };
        o.pending = Some(Frame {
            vertices: vertices(memory, center, path, eye),
            proj,
            view,
        });
    });
}

unsafe extern "C" fn render(_elem: *mut c_void, _delta: f32) {
    OVERLAY.with_borrow_mut(|o| {
        // Nothing is drawable while the device is gone.
        // SAFETY: plain read of a C global.
        if unsafe { Gfx.LostContext } != 0 {
            o.vb = None;
            o.pending = None;
            return;
        }
        let Some(frame) = o.pending.take() else {
            return;
        };
        // Created lazily: the plugin can be loaded before the graphics context
        // exists, and the buffer dies with the context.
        if o.vb.is_none() {
            o.vb = OwnedGfxVertexBuffer::new(VertexFormat__VERTEX_FORMAT_COLOURED, MAX_VERTICES);
        }
        let Some(vb) = o.vb.as_ref().map(|b| b.resource_id) else {
            return;
        };
        // SAFETY: runs on the render thread between Gfx_Begin2D and Gfx_End2D,
        // with a live VB and a vertex count that fits its allocation.
        unsafe { draw(vb, &frame) };
    });
}

unsafe fn draw(vb: GfxResourceID, frame: &Frame) {
    if frame.vertices.is_empty() {
        return;
    }
    // SAFETY: caller guarantees a live graphics context and VB.
    unsafe {
        Gfx_LoadMatrix(MatrixType__MATRIX_PROJ, &frame.proj);
        Gfx_LoadMatrix(MatrixType__MATRIX_VIEW, &frame.view);
        Gfx_SetVertexFormat(VertexFormat__VERTEX_FORMAT_COLOURED);
        // Same state the engine's own selection boxes draw with.
        Gfx_SetDepthTest(1);
        Gfx_SetDepthWrite(0);
        Gfx_SetAlphaBlending(1);
        Gfx_SetAlphaTest(0);

        #[expect(
            clippy::cast_possible_truncation,
            reason = "the vertex list is capped at MAX_VERTICES"
        )]
        let count = frame.vertices.len() as i32;
        let dst = Gfx_LockDynamicVb(vb, VertexFormat__VERTEX_FORMAT_COLOURED, count);
        if !dst.is_null() {
            ptr::copy_nonoverlapping(
                frame.vertices.as_ptr(),
                dst.cast::<VertexColoured>(),
                frame.vertices.len(),
            );
            Gfx_UnlockDynamicVb(vb);
            Gfx_DrawVb_IndexedTris(count);
        }

        // Hand the 2D projection back so the HUD and the screens after us
        // still draw in screen space.
        #[expect(
            clippy::cast_precision_loss,
            reason = "window dimensions are small positive ints"
        )]
        let ortho = ortho_matrix(Game.Width as f32, Game.Height as f32);
        Gfx_LoadMatrix(MatrixType__MATRIX_PROJ, &ortho);
        Gfx_LoadMatrix(MatrixType__MATRIX_VIEW, &Matrix::IDENTITY);
        Gfx_SetDepthTest(0);
        Gfx_SetDepthWrite(0);
        Gfx_SetAlphaBlending(1);
        Gfx_SetAlphaTest(0);
    }
}

/// The projection `Gfx_Begin2D` loaded, rebuilt: the engine keeps that matrix
/// only in the backend, `Gfx.Projection` still holds the 3D camera's. Mirrors
/// the backend's `Gfx_CalcOrthoMatrix` -- Direct3D offsets by half a pixel and
/// maps z to 0..=1, OpenGL does neither.
fn ortho_matrix(width: f32, height: f32) -> Matrix {
    const Z_NEAR: f32 = -100.0;
    const Z_FAR: f32 = 1000.0;
    // CC_GFX_BACKEND_D3D9 / CC_GFX_BACKEND_D3D11.
    const D3D_BACKENDS: [u8; 2] = [4, 5];

    let mut m = Matrix::IDENTITY;
    m.row1.x = 2.0 / width;
    m.row2.y = -2.0 / height;
    // SAFETY: plain read of a C global, set once when the backend is created.
    if D3D_BACKENDS.contains(&unsafe { Gfx.BackendType }) {
        m.row3.z = 1.0 / (Z_NEAR - Z_FAR);
        m.row4.x = -1.0 - 1.0 / width;
        m.row4.y = 1.0 + 1.0 / height;
        m.row4.z = Z_NEAR / (Z_NEAR - Z_FAR);
    } else {
        m.row3.z = -2.0 / (Z_FAR - Z_NEAR);
        m.row4.x = -1.0;
        m.row4.y = 1.0;
        m.row4.z = -(Z_FAR + Z_NEAR) / (Z_FAR - Z_NEAR);
    }
    m
}

/// The vertex buffer is owned by the graphics context: forget it (and the
/// stale frame) on both loss and recreation, [`render`] re-creates it lazily.
unsafe extern "C" fn drop_vb(_elem: *mut c_void) {
    OVERLAY.with_borrow_mut(|o| {
        o.vb = None;
        o.pending = None;
    });
}

/// The vertices to draw this frame: one box per path waypoint cell plus one per
/// remembered wall slab, farthest first so the translucent faces blend back to
/// front. Pure: no FFI, safe in tests.
fn vertices(
    memory: &Memory,
    center: Vec3,
    path: &VecDeque<Vec3>,
    eye: Vec3,
) -> Vec<VertexColoured> {
    let boxes = capped(boxes(memory, center, path), eye);
    let mut out = Vec::with_capacity(boxes.len() * VERTICES_PER_BOX);
    for (min, max, color) in boxes {
        push_faces(&mut out, min, max, color);
    }
    out
}

/// Every box to draw, as `(min, max, color)`.
fn boxes(memory: &Memory, center: Vec3, path: &VecDeque<Vec3>) -> Vec<(Cell, Cell, PackedCol)> {
    let mut boxes: Vec<_> = path
        .iter()
        .map(|&w| {
            let feet = Cell::from_pos(w);
            // One block lower than the cell the pet stands in: the floor block
            // the route runs over, so the path reads as the ground it walks on
            // instead of cubes at body height.
            let min = Cell {
                y: feet.y - 1,
                ..feet
            };
            let max = Cell {
                x: min.x + 1,
                y: min.y + 1,
                z: min.z + 1,
            };
            (min, max, PATH_COLOR)
        })
        .collect();
    boxes.extend(
        merge(memory, center)
            .into_iter()
            .map(|s| (s.min, s.max, box_color(s.step))),
    );
    boxes
}

/// Keep the boxes nearest the eye when the vertex budget can't hold them all,
/// then order them farthest first for alpha blending.
fn capped(mut boxes: Vec<(Cell, Cell, PackedCol)>, eye: Vec3) -> Vec<(Cell, Cell, PackedCol)> {
    boxes.sort_unstable_by(|a, b| {
        dist2(middle(a.0, a.1), eye).total_cmp(&dist2(middle(b.0, b.1), eye))
    });
    boxes.truncate(MAX_BOXES);
    boxes.reverse();
    // Path boxes are drawn last so they always blend on top of the memory
    // slabs they now sit inside (the floor the route runs over).
    boxes.sort_by_key(|b| b.2 == PATH_COLOR);
    boxes
}

/// Append the six faces of `min..max` as quads.
#[expect(
    clippy::cast_precision_loss,
    reason = "world coordinates are small enough for f32"
)]
fn push_faces(out: &mut Vec<VertexColoured>, min: Cell, max: Cell, color: PackedCol) {
    let lo = [
        min.x as f32 - FACE_OFFSET,
        min.y as f32 - FACE_OFFSET,
        min.z as f32 - FACE_OFFSET,
    ];
    let hi = [
        max.x as f32 + FACE_OFFSET,
        max.y as f32 + FACE_OFFSET,
        max.z as f32 + FACE_OFFSET,
    ];

    for flags in FACES {
        out.push(VertexColoured {
            x: if flags & 1 != 0 { hi[0] } else { lo[0] },
            y: if flags & 2 != 0 { hi[1] } else { lo[1] },
            z: if flags & 4 != 0 { hi[2] } else { lo[2] },
            Col: color,
        });
    }
}

/// Greedy 3D merge of fresh remembered cells into box runs: extend along X,
/// then whole rows along Z, then whole slabs along Y.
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

/// Center of the box spanning `min..max`.
#[expect(
    clippy::cast_precision_loss,
    reason = "world coordinates are small enough for f32"
)]
fn middle(min: Cell, max: Cell) -> Vec3 {
    Vec3 {
        x: ((min.x + max.x) as f32) / 2.0,
        y: ((min.y + max.y) as f32) / 2.0,
        z: ((min.z + max.z) as f32) / 2.0,
    }
}

fn dist2(a: Vec3, b: Vec3) -> f32 {
    let (dx, dy, dz) = (a.x - b.x, a.y - b.y, a.z - b.z);
    dx * dx + dy * dy + dz * dz
}

#[expect(
    clippy::cast_precision_loss,
    reason = "world coordinates are small enough for f32"
)]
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
