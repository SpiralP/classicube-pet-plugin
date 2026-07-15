#[cfg(test)]
mod tests;

use std::{collections::HashMap, path::Path};

use anyhow::{Context, anyhow};
use borsh::{BorshDeserialize, BorshSerialize};

/// On-disk format version. Bump ONLY on an incompatible `PetStore`/`Record`
/// layout change. The running plugin rejects any file whose first byte is a
/// higher version than this (newer-file / older-plugin fails loudly rather
/// than deserializing garbage).
pub const FORMAT_VERSION: u8 = 0;

/// Container file, relative to ClassiCube's CWD. `plugins/` always exists
/// (ClassiCube creates it); we must NOT call `create_dir_all` on it.
pub const PATH: &str = "plugins/pet.bin";

/// A captured custom model, stored in its un-patched (original slot id + name)
/// form. Saving un-patched means applying a saved model later re-runs the same
/// free-slot pick + `pet_`-name patch as a live `/pet copy`, keeping one
/// injection path. The exact values held in `custom_models::State.captured`.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct CapturedModel {
    /// Raw DefineModel payload (un-patched: original slot id + original name).
    pub define: Vec<u8>,
    /// Raw DefineModelPart v2 payloads.
    pub parts: Vec<Vec<u8>>,
}

/// The single on-disk container: named records of any `Record` kind.
#[derive(Default, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct PetStore {
    /// key = user-chosen save name (independent of the model's in-payload name).
    pub records: HashMap<String, Record>,
}

/// A persisted record. `Model` is shipped now; future kinds (pet config,
/// per-server config) are added as new variants WITHOUT a format bump -- an
/// older plugin that meets an unknown discriminant fails to parse and refuses
/// to overwrite (see `load_from`).
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Record {
    /// A captured custom model, stored in its un-patched form.
    Model(CapturedModel),
}

// -- Public API (operates on PATH) ----------------------------------------

#[expect(
    dead_code,
    reason = "whole-store load is part of the public storage API; not yet wired to a command"
)]
pub fn load() -> anyhow::Result<PetStore> {
    load_from(PATH)
}

#[expect(
    dead_code,
    reason = "whole-store load/save are part of the public storage API; not yet wired to a command"
)]
pub fn save(store: &PetStore) -> anyhow::Result<()> {
    save_to(PATH, store)
}

pub fn save_model(name: &str, model: &CapturedModel) -> anyhow::Result<()> {
    save_model_to(PATH, name, model)
}

pub fn load_model(name: &str) -> anyhow::Result<Option<CapturedModel>> {
    load_model_from(PATH, name)
}

#[expect(
    dead_code,
    reason = "delete_model is part of the public storage API; no delete command wired yet"
)]
pub fn delete_model(name: &str) -> anyhow::Result<()> {
    delete_model_from(PATH, name)
}

pub fn list_saved_models() -> anyhow::Result<Vec<String>> {
    list_saved_models_from(PATH)
}

// -- Internal path-taking variants (used by tests against temp paths) -----

fn load_from(path: &str) -> anyhow::Result<PetStore> {
    let p = Path::new(path);
    if !p.exists() {
        // Missing file => empty store; the first save creates it.
        return Ok(PetStore::default());
    }
    let bytes = std::fs::read(p).with_context(|| format!("read save file {path}"))?;
    if bytes.is_empty() {
        return Err(anyhow!("corrupt save file {path}: empty"));
    }
    let version = bytes[0];
    if version != FORMAT_VERSION {
        // Version byte != FORMAT_VERSION => refuse to load. Covers higher
        // versions we don't understand and foreign/garbage version bytes.
        return Err(anyhow!(
            "incompatible save file version (found v{version}, expected v{FORMAT_VERSION})"
        ));
    }
    let store = borsh::from_slice::<PetStore>(&bytes[1..])
        .map_err(|e| anyhow!("corrupt save file {path}: {e}"))?;
    Ok(store)
}

fn save_to(path: &str, store: &PetStore) -> anyhow::Result<()> {
    let p = Path::new(path);
    if p.exists() {
        // Never clobber an existing file we cannot read back: refuse so a
        // possibly-good-but-unparseable (or higher-version) file is never
        // replaced with garbage. `load_from` already rejects version/parse
        // mismatches, so this guard enforces "do not overwrite" for both the
        // public `save` and the convenience writers below.
        load_from(path)?;
    }
    let mut body = borsh::to_vec(store).map_err(|e| anyhow!("serialize save store: {e}"))?;
    let mut buf = Vec::with_capacity(1 + body.len());
    buf.push(FORMAT_VERSION);
    buf.append(&mut body);
    std::fs::write(p, buf).with_context(|| format!("write save file {path}"))?;
    Ok(())
}

fn save_model_to(path: &str, name: &str, model: &CapturedModel) -> anyhow::Result<()> {
    // `load_from` errors (missing => empty store; version/parse mismatch =>
    // refuse) bubble up, so we never overwrite an unreadable file.
    let mut store = load_from(path)?;
    store
        .records
        .insert(name.to_string(), Record::Model(model.clone()));
    save_to(path, &store)
}

fn load_model_from(path: &str, name: &str) -> anyhow::Result<Option<CapturedModel>> {
    let store = load_from(path)?;
    Ok(store.records.get(name).map(|r| match r {
        Record::Model(m) => m.clone(),
    }))
}

fn delete_model_from(path: &str, name: &str) -> anyhow::Result<()> {
    let mut store = load_from(path)?;
    store.records.remove(name);
    save_to(path, &store)
}

fn list_saved_models_from(path: &str) -> anyhow::Result<Vec<String>> {
    let store = load_from(path)?;
    Ok(store
        .records
        .iter()
        .filter(|(_, r)| matches!(r, Record::Model(_)))
        .map(|(k, _)| k.clone())
        .collect())
}
