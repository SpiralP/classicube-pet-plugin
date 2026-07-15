//! Test-only helpers for building synthetic CPE model payloads. Shared by
//! `custom_models::tests` and `storage::tests` so payload construction lives
//! in exactly one place. Never compiled into the non-test binary.

use zerocopy::{FromZeros, IntoBytes};

use crate::plugin::custom_models::{DefineModelPartPayload, DefineModelPayload};

/// Build a 115-byte DefineModel payload with `id`, `name` (NUL-padded to 64),
/// and `num_parts` set; the geometry bytes are left zeroed.
pub(crate) fn make_define_payload(id: u8, name: &str, num_parts: u8) -> Vec<u8> {
    let mut pkt = DefineModelPayload::new_zeroed();
    pkt.id = id;
    let name_bytes = name.as_bytes();
    let len = name_bytes.len().min(64);
    pkt.name[..len].copy_from_slice(&name_bytes[..len]);
    pkt.num_parts = num_parts;
    pkt.as_bytes().to_vec()
}

/// Build a 166-byte DefineModelPart v2 payload with `id` set; the rest zeroed.
pub(crate) fn make_part_payload(id: u8) -> Vec<u8> {
    let mut pkt = DefineModelPartPayload::new_zeroed();
    pkt.id = id;
    pkt.as_bytes().to_vec()
}
