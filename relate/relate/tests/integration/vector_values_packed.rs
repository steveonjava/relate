//! Packed vector values (ADR-XXXY) survive the WAL, a checkpoint and a
//! reopen with their coordinates packed and their values unchanged: the
//! decoders build vectors through `Value::vector`, which packs whatever
//! comes back exactly.

use relate::{Database, Value};

fn read_vectors(path: &std::path::Path) -> Vec<Value> {
    let db = Database::open(path.to_str().unwrap()).unwrap();
    let mut c = db.connect().unwrap();
    c.query("MATCH (n:V) RETURN n.e AS e ORDER BY n.id")
        .unwrap()
        .rows
        .into_iter()
        .map(|row| row[0].clone())
        .collect()
}

#[test]
fn vectors_reopen_packed_with_the_same_values() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store");
    let written: Vec<Value> = {
        let db = Database::open(path.to_str().unwrap()).unwrap();
        let mut c = db.connect().unwrap();
        c.query(
            "CREATE (:V {id: 0, e: vector([0.5, -0.0, 0.1], 3, FLOAT32)}), \
                    (:V {id: 1, e: vector([0.1, 2.5], 2, FLOAT64)}), \
                    (:V {id: 2, e: vector([-128, 127], 2, INT8)}), \
                    (:V {id: 3, e: vector([70000, -3], 2, INT32)})",
        )
        .unwrap();
        c.query("MATCH (n:V) RETURN n.e AS e ORDER BY n.id")
            .unwrap()
            .rows
            .into_iter()
            .map(|row| row[0].clone())
            .collect()
    };
    // First reopen replays the WAL; the drop between them checkpoints.
    for round in 0..2 {
        let reopened = read_vectors(&path);
        assert_eq!(reopened, written, "round {round}");
        for value in &reopened {
            let Value::Vector { values, .. } = value else {
                panic!("a vector property reads back as a vector, got {value:?}");
            };
            assert!(!values.is_unpacked(), "round {round}: {value:?} is packed");
        }
    }
}
