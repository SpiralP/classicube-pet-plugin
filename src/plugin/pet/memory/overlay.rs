//! Debug visualization of the pet's remembered map: one translucent box per
//! fresh remembered wall cell, tinted by how much of the TTL is left (green =
//! just seen, orange = about to be forgotten).
//!
//! Draws through `Gfx` while the camera matrices are loaded, so it is render
//! hook only -- never test-reachable. The pure part (`build_cells`) is what the
//! tests exercise.

#[cfg(test)]
mod tests;

use std::{cell::RefCell, os::raw::c_int};

use classicube_sys::{
    Gfx, Gfx_DrawVb_IndexedTris, Gfx_LockDynamicVb, Gfx_SetAlphaBlending, Gfx_SetAlphaTest,
    Gfx_SetVertexFormat, Gfx_UnlockDynamicVb, GfxResourceID, OwnedGfxVertexBuffer, PackedCol,
    PackedCol_Make, Vec3, VertexColoured, VertexFormat__VERTEX_FORMAT_COLOURED,
};

use super::{Cell, Memory};

/// Cells farther than this from the pet are not drawn.
const VIEW_RADIUS: f32 = 24.0;
/// Hard cap on boxes per frame; also sizes the dynamic vertex buffer.
const MAX_CELLS: usize = 512;
/// Push every face this far outside the real block surface so the overlay wins
/// the depth test against the world block instead of z-fighting with it.
const EXPAND: f32 = 0.01;
const ALPHA: u8 = 100;

/// Two triangles x three vertices x two windings. Both windings are emitted so
/// the boxes render whether or not face culling happens to be enabled by
/// whatever drew before us in the frame.
const VERTS_PER_FACE: usize = 12;
const VERTS_PER_CELL: usize = 6 * VERTS_PER_FACE;
const MAX_VERTICES: c_int = (MAX_CELLS * VERTS_PER_CELL) as c_int;

/// One cube face: neighbour offset (for hiding internal faces between two
/// remembered cells) and its 4 corners in unit-cube coordinates.
const FACES: [([i32; 3], [[f32; 3]; 4]); 6] = [
    (
        [1, 0, 0],
        [
            [1.0, 0.0, 0.0],
            [1.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
            [1.0, 1.0, 0.0],
        ],
    ),
    (
        [-1, 0, 0],
        [
            [0.0, 0.0, 1.0],
            [0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 1.0, 1.0],
        ],
    ),
    (
        [0, 1, 0],
        [
            [0.0, 1.0, 0.0],
            [1.0, 1.0, 0.0],
            [1.0, 1.0, 1.0],
            [0.0, 1.0, 1.0],
        ],
    ),
    (
        [0, -1, 0],
        [
            [0.0, 0.0, 1.0],
            [1.0, 0.0, 1.0],
            [1.0, 0.0, 0.0],
            [0.0, 0.0, 0.0],
        ],
    ),
    (
        [0, 0, 1],
        [
            [1.0, 0.0, 1.0],
            [0.0, 0.0, 1.0],
            [0.0, 1.0, 1.0],
            [1.0, 1.0, 1.0],
        ],
    ),
    (
        [0, 0, -1],
        [
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
        ],
    ),
];

struct Overlay {
    enabled: bool,
    vb: Option<OwnedGfxVertexBuffer>,
    /// Reused between frames; never exceeds `MAX_CELLS * VERTS_PER_CELL`.
    vertices: Vec<VertexColoured>,
}

thread_local! {
    // On by default: the overlay is the only way to see what the pet actually
    // remembers. `/client pet overlay` turns it off.
    static OVERLAY: RefCell<Overlay> = const {
        RefCell::new(Overlay { enabled: true, vb: None, vertices: Vec::new() })
    };
}

/// Flip the overlay on/off; returns the new state.
pub fn toggle() -> bool {
    OVERLAY.with_borrow_mut(|o| {
        o.enabled = !o.enabled;
        if !o.enabled {
            o.vb = None;
        }
        o.enabled
    })
}

/// Drop the GPU buffer; the graphics context is gone, the id is dead.
pub fn release_buffer() {
    OVERLAY.with_borrow_mut(|o| o.vb = None);
}

/// Full teardown (plugin unload). The thread-local survives Init -> Free ->
/// Init, so this restores the startup state (enabled) rather than turning it
/// off.
pub fn shutdown() {
    OVERLAY.with_borrow_mut(|o| {
        *o = Overlay {
            enabled: true,
            vb: None,
            vertices: Vec::new(),
        };
    });
}

/// Draw the pet's remembered walls around `center` (the pet's position). No-op
/// unless the overlay is enabled.
pub fn draw(memory: &Memory, center: Vec3) {
    OVERLAY.with_borrow_mut(|o| {
        if !o.enabled {
            return;
        }
        // SAFETY: Gfx is a valid global; a lost context means any buffer id we
        // hold is dead, so there is nothing to draw into.
        if unsafe { Gfx.LostContext } != 0 {
            return;
        }

        build_cells(memory, center, &mut o.vertices);
        if o.vertices.is_empty() {
            return;
        }
        if o.vb.is_none() {
            o.vb = OwnedGfxVertexBuffer::new(VertexFormat__VERTEX_FORMAT_COLOURED, MAX_VERTICES);
        }
        let Some(vb) = &o.vb else { return };
        draw_vertices(vb.resource_id, &o.vertices);
    });
}

/// Append the vertices of every fresh remembered wall within `VIEW_RADIUS` of
/// `center` to `out`. Pure: no FFI, safe to call from tests.
fn build_cells(memory: &Memory, center: Vec3, out: &mut Vec<VertexColoured>) {
    out.clear();
    let mut drawn = 0;
    for (cell, remaining) in memory.fresh_walls() {
        if drawn == MAX_CELLS {
            break;
        }
        let dx = cell.x as f32 + 0.5 - center.x;
        let dy = cell.y as f32 + 0.5 - center.y;
        let dz = cell.z as f32 + 0.5 - center.z;
        if dx * dx + dy * dy + dz * dz > VIEW_RADIUS * VIEW_RADIUS {
            continue;
        }
        push_cell(out, cell, memory, freshness_color(remaining));
        drawn += 1;
    }
}

/// Green when just seen, orange as the TTL runs out.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "t is clamped to 0..=1, so the product is a valid 0..=255 byte"
)]
fn freshness_color(remaining: f32) -> PackedCol {
    let t = remaining.clamp(0.0, 1.0);
    PackedCol_Make(((1.0 - t) * 255.0) as u8, (t * 255.0) as u8, 0, ALPHA)
}

/// Emit the visible faces of one remembered cell's box.
fn push_cell(out: &mut Vec<VertexColoured>, cell: Cell, memory: &Memory, col: PackedCol) {
    let base = [cell.x as f32, cell.y as f32, cell.z as f32];
    let scale = 1.0 + 2.0 * EXPAND;

    for ([nx, ny, nz], corners) in FACES {
        // Internal face: the neighbour is remembered solid too, so this face is
        // never visible and would only z-fight with the neighbour's.
        let neighbour = Cell {
            x: cell.x + nx,
            y: cell.y + ny,
            z: cell.z + nz,
        };
        if memory.is_wall(neighbour) {
            continue;
        }

        let vertex = |c: [f32; 3]| VertexColoured {
            x: base[0] - EXPAND + c[0] * scale,
            y: base[1] - EXPAND + c[1] * scale,
            z: base[2] - EXPAND + c[2] * scale,
            Col: col,
        };
        let v = [
            vertex(corners[0]),
            vertex(corners[1]),
            vertex(corners[2]),
            vertex(corners[3]),
        ];
        for [a, b, c] in [[0, 1, 2], [0, 2, 3], [0, 2, 1], [0, 3, 2]] {
            out.push(v[a]);
            out.push(v[b]);
            out.push(v[c]);
        }
    }
}

/// Upload and draw `vertices` as triangles in world space. Must be called
/// inside the 3D render pass (camera matrices loaded), which is why only the
/// local player's `RenderModel` hook calls it.
fn draw_vertices(vb: GfxResourceID, vertices: &[VertexColoured]) {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "vertices.len() is capped at MAX_VERTICES, far below c_int::MAX"
    )]
    let count = vertices.len() as c_int;

    // SAFETY: `vb` is a live dynamic VB of VERTEX_FORMAT_COLOURED sized for
    // MAX_VERTICES >= count, and the caller runs inside the 3D pass.
    unsafe {
        Gfx_SetVertexFormat(VertexFormat__VERTEX_FORMAT_COLOURED);
        // Entities_RenderModels() leaves alpha test on, which would discard
        // most of a 39%-alpha overlay; restore it for the entities after us.
        Gfx_SetAlphaTest(0);
        Gfx_SetAlphaBlending(1);

        let ptr = Gfx_LockDynamicVb(vb, VertexFormat__VERTEX_FORMAT_COLOURED, count)
            .cast::<VertexColoured>();
        ptr.copy_from_nonoverlapping(vertices.as_ptr(), vertices.len());
        Gfx_UnlockDynamicVb(vb);
        Gfx_DrawVb_IndexedTris(count);

        Gfx_SetAlphaBlending(0);
        Gfx_SetAlphaTest(1);
    }
}
