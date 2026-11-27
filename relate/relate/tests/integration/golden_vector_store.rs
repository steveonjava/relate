//! ADR-XXXZ / ADR-0127 Decision 9: the `v1.3.1-vectors` golden store — written
//! by relate-db 1.3.1 with a manifest v5 Parquet snapshot and an `MDBWAL01`
//! tail, both carrying element-list vectors (see `testdata/stores/README.md`)
//! — opens with this binary, keeps every vector value (packed), migrates to
//! manifest v7 on open, and appends only WAL version 2 (`MDBWAL03`) segments
//! that carry the compact form. The fixture is copied before opening, so the
//! committed bytes stay at their generating release's format.

use std::path::{Path, PathBuf};

use relate::{Database, Value};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/stores/v1.3.1-vectors")
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

/// `(id, grp, coordinates)` rows, by id.
fn read_rows(path: &Path) -> Vec<(i64, String, Vec<f64>)> {
    let db = Database::open(path.to_str().unwrap()).unwrap();
    let mut conn = db.connect().unwrap();
    conn.query("MATCH (n:Doc) RETURN n.id AS id, n.grp AS grp, n.e AS e ORDER BY id")
        .unwrap()
        .rows
        .into_iter()
        .map(|row| {
            let (Value::Int(id), Value::String(grp)) = (&row[0], &row[1]) else {
                panic!("unexpected row {row:?}");
            };
            let Value::Vector { values, .. } = &row[2] else {
                panic!("n.e is a vector, got {:?}", row[2]);
            };
            assert!(
                !values.is_unpacked(),
                "id {id}: {:?} reads back packed",
                row[2]
            );
            let coordinates = values
                .iter()
                .map(|v| match v {
                    Value::Int(i) => i as f64,
                    Value::Float(f) => f,
                    other => panic!("a coordinate is a number, got {other:?}"),
                })
                .collect();
            (*id, grp.to_string(), coordinates)
        })
        .collect()
}

fn expected_rows() -> Vec<(i64, String, Vec<f64>)> {
    let expected: serde_json::Value =
        serde_json::from_slice(&std::fs::read(fixture().join("expected.json")).unwrap()).unwrap();
    expected["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["id"].as_i64().unwrap(),
                row["grp"].as_str().unwrap().to_string(),
                row["e"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|x| x.as_f64().unwrap())
                    .collect(),
            )
        })
        .collect()
}

fn manifest_version(store: &Path) -> u64 {
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(store.join("manifest.json")).unwrap()).unwrap();
    manifest["format_version"].as_u64().unwrap()
}

fn wal_segments(store: &Path) -> Vec<(String, Vec<u8>)> {
    let mut segments: Vec<_> = std::fs::read_dir(store.join("wal"))
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".log"))
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().into_owned(),
                std::fs::read(entry.path()).unwrap(),
            )
        })
        .collect();
    segments.sort();
    segments
}

#[test]
fn a_relate_1_3_1_vector_store_opens_migrates_and_keeps_its_vectors() {
    let committed = fixture().join("parquet");
    assert_eq!(
        manifest_version(&committed),
        5,
        "the fixture is manifest v5"
    );
    assert!(
        wal_segments(&committed)
            .iter()
            .all(|(_, bytes)| &bytes[..8] == b"MDBWAL01"),
        "the fixture's tail is WAL version 1"
    );

    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("parquet");
    copy_dir(&committed, &store);

    // Snapshot rows and the element-list WAL tail read back unchanged.
    let expected = expected_rows();
    assert_eq!(read_rows(&store), expected);
    // Migrate-on-open republished the snapshot at the current version.
    assert_eq!(manifest_version(&store), 7);

    // A write lands in a WAL version 2 segment, in the compact form. The
    // WAL is read while the database is open: dropping it checkpoints and
    // recycles the segment.
    {
        let db = Database::open(store.to_str().unwrap()).unwrap();
        let mut conn = db.connect().unwrap();
        conn.query("CREATE (:Doc {id: 7, grp: 'a', e: vector([1.0, 1.0, 1.0, 1.0], 4, FLOAT32)})")
            .unwrap();
        let hits = conn
            .query(
                "MATCH (n:Doc) SEARCH n IN (VECTOR INDEX doc_embedding \
                 FOR [0.75, 0.5, -1.0, 2.0] LIMIT 1) SCORE AS s RETURN n.id AS id",
            )
            .unwrap();
        assert_eq!(
            hits.rows[0][0],
            Value::Int(1),
            "the rewritten tail vector is searchable"
        );
        let segments = wal_segments(&store);
        for (name, bytes) in &segments {
            assert!(
                &bytes[..8] == b"MDBWAL03" || &bytes[..8] == b"MDBWAL01",
                "{name}: unexpected magic"
            );
        }
        let compact = segments
            .iter()
            .filter(|(_, bytes)| String::from_utf8_lossy(bytes).contains(r#""b":""#))
            .collect::<Vec<_>>();
        assert!(!compact.is_empty(), "the new record is compact");
        assert!(
            compact.iter().all(|(_, bytes)| &bytes[..8] == b"MDBWAL03"),
            "compact records live only in WAL version 2 segments"
        );
    }

    // Reopen (replaying the compact record) and checkpoint: still intact.
    let mut with_new = expected;
    with_new.push((7, "a".to_string(), vec![1.0; 4]));
    assert_eq!(read_rows(&store), with_new);
    {
        let db = Database::open(store.to_str().unwrap()).unwrap();
        db.checkpoint().unwrap();
    }
    assert_eq!(read_rows(&store), with_new);
    assert_eq!(manifest_version(&store), 7);
}
