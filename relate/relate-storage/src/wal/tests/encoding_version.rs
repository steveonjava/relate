//! ADR-XXXZ: WAL version 2. A store whose active segment is WAL version 1
//! (`MDBWAL01`, or its ontology twin `MDBWAL02`) replays it unchanged —
//! element-list vectors decode packed — and rotates to a fresh WAL version
//! 2 segment (`MDBWAL03`/`MDBWAL04`) before its first append, even with no
//! commits yet, so a compact record never lands where an older binary would
//! replay it. A read-only open never rotates.

use std::collections::BTreeMap;

use relate_core::{PropertyMap, Value, VectorCoordKind};
use relate_model::VectorCoords;

use super::*;

const COORDINATES: [f32; 3] = [0.5, -0.25, 1.0];

/// The vector every test expects back: the coordinates, packed as FLOAT32.
fn packed() -> Value {
    Value::vector(
        VectorCoordKind::Float32,
        VectorCoords::from_f32(COORDINATES.to_vec()),
    )
}

fn vector_node(id: i64) -> RedoOp {
    let mut properties = BTreeMap::new();
    properties.insert("e".to_string(), packed());
    RedoOp::CreateNode {
        id,
        labels: Arc::new(vec!["V".to_string()]),
        properties: Arc::new(PropertyMap::from(properties)),
    }
}

/// `payload` with every compact vector rewritten to the WAL version 1
/// element list (`"v"` of tagged floats), as an older binary wrote it.
fn as_element_list(payload: &[u8]) -> Vec<u8> {
    fn walk(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(map) => {
                if map.get("t").and_then(|t| t.as_str()) == Some("vector")
                    && map.remove("b").is_some()
                {
                    let list = COORDINATES
                        .iter()
                        .map(|c| serde_json::json!({"t": "float", "v": f64::from(*c)}))
                        .collect();
                    map.insert("v".to_string(), serde_json::Value::Array(list));
                }
                map.values_mut().for_each(walk);
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(walk),
            _ => {}
        }
    }
    let mut value: serde_json::Value = serde_json::from_slice(payload).unwrap();
    walk(&mut value);
    serde_json::to_vec(&value).unwrap()
}

/// A WAL version 1 segment as an older binary wrote it: the legacy magic
/// and, unless `empty`, one record whose vector is the element list.
fn plant_legacy_segment(vfs: &dyn Vfs, magic: &[u8; 8], empty: bool) {
    write_magic(vfs, "wal/00000001.log", magic, true).unwrap();
    if empty {
        return;
    }
    let record = WalRecord {
        lsn: 1,
        commit_ts: 1,
        ops: vec![vector_node(0)],
    };
    let payload = as_element_list(&serde_json::to_vec(&record).unwrap());
    assert!(
        String::from_utf8_lossy(&payload).contains(r#""v":[{"#),
        "the planted record carries the element-list form"
    );
    write_frame(vfs, "wal/00000001.log", &payload);
}

fn segment_magic(vfs: &dyn Vfs, path: &str) -> [u8; 8] {
    crate::vfs::read_to_vec(vfs, path).unwrap()[..8]
        .try_into()
        .unwrap()
}

fn vector_of(op: &RedoOp) -> Value {
    match op {
        RedoOp::CreateNode { properties, .. } => properties.get("e").cloned().unwrap(),
        other => panic!("expected a node create, got {other:?}"),
    }
}

fn assert_packed(value: &Value) {
    let Value::Vector { coords, .. } = value else {
        panic!("expected a vector, got {value:?}");
    };
    assert!(
        matches!(coords, VectorCoords::F32(_)),
        "{value:?} decodes into the FLOAT32 family"
    );
    assert_eq!(value, &packed());
}

#[test]
fn a_wal_version_1_segment_replays_and_the_first_append_rotates_past_it() {
    let vfs = Arc::new(MemoryVfs::new());
    plant_legacy_segment(&*vfs, crate::version::wal::MIN_READABLE_MAGIC, false);

    let mut wal = Wal::open(Arc::clone(&vfs) as Arc<dyn Vfs>, "wal", 0).unwrap();
    // Opening rotates nothing: an untouched store stays readable by the
    // binary that wrote it.
    assert_eq!(list_segment_ids(&*vfs, "wal").unwrap(), vec![1]);
    let replayed = wal.replay(0).unwrap();
    assert_eq!(replayed.len(), 1);
    assert_packed(&vector_of(&replayed[0].ops[0]));

    // The first append rotates to WAL version 2 and writes the compact form
    // there; the legacy segment keeps its magic and its record.
    wal.append_commit(2, &[vector_node(1)]).unwrap();
    assert_eq!(list_segment_ids(&*vfs, "wal").unwrap(), vec![1, 2]);
    assert_eq!(
        segment_magic(&*vfs, "wal/00000001.log"),
        *crate::version::wal::MIN_READABLE_MAGIC
    );
    assert_eq!(segment_magic(&*vfs, "wal/00000002.log"), *MAGIC);
    let current = crate::vfs::read_to_vec(&*vfs, "wal/00000002.log").unwrap();
    assert!(String::from_utf8_lossy(&current).contains(r#""b":""#));

    let replayed = wal.replay(0).unwrap();
    assert_eq!(replayed.len(), 2);
    for record in &replayed {
        assert_packed(&vector_of(&record.ops[0]));
    }

    // A reopen reads both versions and appends in place.
    drop(wal);
    let mut wal = Wal::open(Arc::clone(&vfs) as Arc<dyn Vfs>, "wal", 0).unwrap();
    assert_eq!(wal.replay(0).unwrap().len(), 2);
    wal.append_commit(3, &[]).unwrap();
    assert_eq!(list_segment_ids(&*vfs, "wal").unwrap(), vec![1, 2]);
}

#[test]
fn an_empty_wal_version_1_segment_still_rotates_before_the_first_append() {
    let vfs = Arc::new(MemoryVfs::new());
    plant_legacy_segment(&*vfs, crate::version::wal::MIN_READABLE_MAGIC, true);
    let mut wal = Wal::open(Arc::clone(&vfs) as Arc<dyn Vfs>, "wal", 0).unwrap();
    wal.append_commit(1, &[vector_node(0)]).unwrap();
    assert_eq!(list_segment_ids(&*vfs, "wal").unwrap(), vec![1, 2]);
    assert_eq!(segment_magic(&*vfs, "wal/00000002.log"), *MAGIC);
    assert_eq!(wal.replay(0).unwrap().len(), 1);
}

#[test]
fn a_legacy_ontology_segment_rotates_to_the_current_ontology_twin() {
    let vfs = Arc::new(MemoryVfs::new());
    plant_legacy_segment(&*vfs, crate::version::wal::LEGACY_ONTOLOGY_MAGIC, false);
    let mut wal = Wal::open(Arc::clone(&vfs) as Arc<dyn Vfs>, "wal", 0).unwrap();
    assert!(
        wal.ontology_held(),
        "an MDBWAL02 tail still holds the ontology"
    );
    wal.append_commit(2, &[]).unwrap();
    assert_eq!(segment_magic(&*vfs, "wal/00000002.log"), *ONTOLOGY_MAGIC);
    assert_eq!(wal.replay(0).unwrap().len(), 2);
}

#[test]
fn a_read_only_open_of_a_wal_version_1_store_never_rotates() {
    let vfs = Arc::new(MemoryVfs::new());
    plant_legacy_segment(&*vfs, crate::version::wal::MIN_READABLE_MAGIC, false);
    let wal = Wal::open_readonly(
        Arc::clone(&vfs) as Arc<dyn Vfs>,
        "wal",
        0,
        Error::WAL_PAYLOAD_CAP_BYTES,
    )
    .unwrap();
    let replayed = wal.replay(0).unwrap();
    assert_packed(&vector_of(&replayed[0].ops[0]));
    assert_eq!(list_segment_ids(&*vfs, "wal").unwrap(), vec![1]);
    assert_eq!(
        segment_magic(&*vfs, "wal/00000001.log"),
        *crate::version::wal::MIN_READABLE_MAGIC
    );
}
