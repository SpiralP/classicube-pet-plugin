use std::{
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

use super::*;
use crate::plugin::{
    storage::{CapturedModel, PetStore, Record},
    test_payloads,
};

// Unique temp file per test call so parallel tests never collide on one path.
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn tmp_path() -> String {
    let n = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("pet_store_test_{}_{n}.bin", std::process::id()));
    let _ = std::fs::remove_file(&p); // best-effort cleanup from a prior run
    p.to_string_lossy().into_owned()
}

#[test]
fn roundtrip_captured_model_through_petstore() {
    let model = CapturedModel {
        define: test_payloads::make_define_payload(7, "model_a", 2),
        parts: vec![
            test_payloads::make_part_payload(7),
            test_payloads::make_part_payload(7),
        ],
    };
    let store = PetStore {
        records: [("alpha".to_string(), Record::Model(model.clone()))].into(),
    };

    let buf = borsh::to_vec(&store).expect("serialize");
    let back: PetStore = borsh::from_slice(&buf).expect("deserialize");

    assert_eq!(store, back, "PetStore round-trips byte-for-byte via borsh");
    let restored = back.records.get("alpha").expect("record present");
    assert_eq!(restored, &Record::Model(model), "stored model matches");
}

#[test]
fn version_byte_written_and_unknown_version_rejected() {
    let p = tmp_path();
    // A fresh save writes FORMAT_VERSION as the first byte.
    save_to(&p, &PetStore::default()).expect("save empty store");
    let bytes = std::fs::read(&p).expect("read back");
    assert_eq!(bytes[0], FORMAT_VERSION, "first byte is the format version");

    // Corrupt the version byte to something higher than we know.
    let mut corrupted = bytes;
    corrupted[0] = FORMAT_VERSION.wrapping_add(1);
    std::fs::write(&p, &corrupted).expect("write corrupted version");
    let err = load_from(&p).expect_err("unknown version is rejected");
    assert!(
        err.to_string().contains("incompatible save file version"),
        "error explains the version mismatch: {err}"
    );
}

#[test]
fn missing_file_loads_as_empty_store() {
    let p = tmp_path();
    assert!(!Path::new(&p).exists(), "precondition: no file yet");
    let store = load_from(&p).expect("missing file => empty store");
    assert!(store.records.is_empty(), "empty records map");
}

#[test]
fn garbage_existing_file_load_errors_and_save_refuses_to_overwrite() {
    let p = tmp_path();
    // Valid version byte but an unparseable body (borsh will reject it).
    let garbage = [FORMAT_VERSION, 0xDE, 0xAD, 0xBE, 0xEF];
    std::fs::write(&p, garbage).expect("write garbage");

    let load_err = load_from(&p).expect_err("garbage body fails to parse");
    assert!(
        load_err.to_string().contains("corrupt"),
        "load reports corruption: {load_err}"
    );

    // `save_to` must refuse to clobber it (load_from guard inside save_to).
    let save_err = save_to(&p, &PetStore::default()).expect_err("refuse to overwrite garbage");
    assert!(
        save_err.to_string().contains("corrupt"),
        "save refuses: {save_err}"
    );

    // File is unchanged (still the original garbage, not the new store).
    assert_eq!(
        std::fs::read(&p).unwrap(),
        garbage,
        "garbage file untouched"
    );
}

#[test]
fn save_load_list_delete_model_cycle() {
    let p = tmp_path();
    let model = CapturedModel {
        define: test_payloads::make_define_payload(3, "sword", 1),
        parts: vec![test_payloads::make_part_payload(3)],
    };

    // Nothing saved yet.
    assert_eq!(list_saved_models_from(&p).unwrap(), Vec::<String>::new());
    assert!(load_model_from(&p, "sword").unwrap().is_none());

    // Save, then load it back.
    save_model_to(&p, "sword", &model).expect("save model");
    let loaded = load_model_from(&p, "sword")
        .unwrap()
        .expect("model present after save");
    assert_eq!(loaded, model, "round-tripped model matches");

    // Listed by key.
    let mut names = list_saved_models_from(&p).unwrap();
    names.sort();
    assert_eq!(names, vec!["sword".to_string()]);

    // Delete removes it.
    delete_model_from(&p, "sword").expect("delete model");
    assert!(load_model_from(&p, "sword").unwrap().is_none());
    assert_eq!(list_saved_models_from(&p).unwrap(), Vec::<String>::new());
}

#[test]
fn save_refuses_when_existing_file_has_unknown_version() {
    let p = tmp_path();
    let mut bytes = borsh::to_vec(&PetStore::default()).unwrap();
    let mut buf = vec![FORMAT_VERSION.wrapping_add(1)];
    buf.append(&mut bytes);
    std::fs::write(&p, &buf).expect("seed higher-version file");

    let err = save_model_to(
        &p,
        "x",
        &CapturedModel {
            define: test_payloads::make_define_payload(1, "x", 0),
            parts: vec![],
        },
    )
    .expect_err("refuse to overwrite higher-version file");
    assert!(
        err.to_string().contains("incompatible save file version"),
        "save_model refuses: {err}"
    );
}
