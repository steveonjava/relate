//! The packed vector matrix (ADR-XXXX) answers every vector SEARCH it
//! serves exactly as the `Value` scan does: the same ids, in the same
//! order, with bit-identical scores. The oracle is the `Value` scan itself:
//! the same statement inside a transaction that holds an unrelated
//! uncommitted write, which the matrix never serves. A seeded walk of
//! writes — creates, vector rewrites, unrelated property writes, label
//! drops and re-adds, property removals, wrong-length and FLOAT64 vectors,
//! deletes, committed multi-write transactions — checks both paths after
//! every step, filtered and unfiltered, and a reader pinned at an older
//! snapshot keeps its own answer while a newer reader refreshes the matrix
//! past it. The `test-hooks` served count proves the matrix side ran.

use std::collections::BTreeMap;

use relate::{Connection, Database, Value};
use relate_executor::take_vector_matrix_serves;

const DIM: usize = 16;

/// Each test indexes its own label, so the process-wide served count the
/// `test-hooks` seam keeps per label is the test's own.
const WALK: &str = "MatrixWalkDoc";
const PIN: &str = "MatrixPinDoc";

struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 11
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// A coordinate exactly representable as f32 (what a FLOAT32 vector
    /// stores), in [-1, 1).
    fn coord(&mut self) -> f64 {
        f64::from((self.below(1 << 16) as f32 / 32768.0) - 1.0)
    }

    fn vector(&mut self, dim: usize) -> Value {
        Value::List(
            (0..dim)
                .map(|_| Value::Float(self.coord()))
                .collect::<Vec<_>>()
                .into(),
        )
    }

    fn group(&mut self) -> Value {
        Value::String(if self.below(2) == 0 { "a" } else { "b" }.into())
    }
}

struct Statements {
    label: &'static str,
}

impl Statements {
    fn index(&self) -> String {
        format!(
            "CREATE VECTOR INDEX doc_e IF NOT EXISTS FOR (n:{}) ON (n.emb) WITH [n.grp] \
             OPTIONS {{indexConfig: {{`vector.dimensions`: {DIM}, \
             `vector.similarity_function`: 'cosine'}}}}",
            self.label
        )
    }

    fn create(&self) -> String {
        format!(
            "CREATE (:{} {{id: $id, grp: $g, hits: 0, emb: vector($v, {DIM}, FLOAT32)}})",
            self.label
        )
    }

    fn unfiltered(&self) -> String {
        format!(
            "MATCH (n:{}) SEARCH n IN (VECTOR INDEX doc_e FOR $q LIMIT $k) SCORE AS s \
             RETURN n.id AS id, s",
            self.label
        )
    }

    fn filtered(&self) -> String {
        format!(
            "MATCH (n:{}) \
             SEARCH n IN (VECTOR INDEX doc_e FOR $q WHERE n.grp = $g LIMIT $k) SCORE AS s \
             RETURN n.id AS id, s",
            self.label
        )
    }
}

fn open(s: &Statements) -> Database {
    let db = Database::open(":memory:").unwrap();
    db.connect().unwrap().query(&s.index()).unwrap();
    db
}

fn params(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), v.clone()))
        .collect()
}

/// `(id, score bits)` rows, in answer order.
fn answer(c: &mut Connection, statement: &str, p: &BTreeMap<String, Value>) -> Vec<(i64, u64)> {
    c.query_with_params(statement, p.clone())
        .unwrap()
        .rows
        .iter()
        .map(|row| match (&row[0], &row[1]) {
            (Value::Int(id), Value::Float(s)) => (*id, s.to_bits()),
            other => panic!("a SEARCH row yields an int id and a float score, got {other:?}"),
        })
        .collect()
}

/// The `Value` scan's answer at `c`'s current snapshot: an unrelated
/// uncommitted write makes the matrix decline, then the transaction rolls
/// back.
fn oracle(c: &mut Connection, statement: &str, p: &BTreeMap<String, Value>) -> Vec<(i64, u64)> {
    c.begin().unwrap();
    c.query("CREATE (:Scratch)").unwrap();
    let rows = answer(c, statement, p);
    c.rollback().unwrap();
    rows
}

fn assert_paths_agree(s: &Statements, c: &mut Connection, rng: &mut Lcg, step: usize) {
    for k in [1i64, 5, 50] {
        let q = rng.vector(DIM);
        let unfiltered = params(&[("q", q.clone()), ("k", Value::Int(k))]);
        assert_eq!(
            answer(c, &s.unfiltered(), &unfiltered),
            oracle(c, &s.unfiltered(), &unfiltered),
            "unfiltered step={step} k={k}"
        );
        let filtered = params(&[("q", q), ("k", Value::Int(k)), ("g", rng.group())]);
        assert_eq!(
            answer(c, &s.filtered(), &filtered),
            oracle(c, &s.filtered(), &filtered),
            "filtered step={step} k={k}"
        );
    }
}

#[test]
fn matrix_answers_match_the_value_scan_through_a_seeded_write_walk() {
    let s = Statements { label: WALK };
    let db = open(&s);
    let mut c = db.connect().unwrap();
    let mut rng = Lcg(0x5eed_0fad_1200);
    let mut next_id = 0i64;
    let create = |c: &mut Connection, rng: &mut Lcg, next_id: &mut i64| {
        let p = params(&[
            ("id", Value::Int(*next_id)),
            ("v", rng.vector(DIM)),
            ("g", rng.group()),
        ]);
        c.query_with_params(&s.create(), p).unwrap();
        *next_id += 1;
    };
    for _ in 0..40 {
        create(&mut c, &mut rng, &mut next_id);
    }
    take_vector_matrix_serves(WALK);
    let steps = 150;
    for step in 0..steps {
        let id = Value::Int(rng.below(next_id as u64) as i64);
        let by_id = |id: &Value| params(&[("id", id.clone())]);
        match rng.below(12) {
            0 | 1 => create(&mut c, &mut rng, &mut next_id),
            2 | 3 => {
                c.query_with_params(
                    &format!("MATCH (n {{id: $id}}) SET n.emb = vector($v, {DIM}, FLOAT32)"),
                    params(&[("id", id), ("v", rng.vector(DIM))]),
                )
                .unwrap();
            }
            4 | 5 => {
                // An unrelated property write: one dirty row, same vector.
                c.query_with_params("MATCH (n {id: $id}) SET n.hits = n.hits + 1", by_id(&id))
                    .unwrap();
            }
            6 => {
                c.query_with_params(
                    &format!("MATCH (n:{WALK} {{id: $id}}) REMOVE n:{WALK}"),
                    by_id(&id),
                )
                .unwrap();
            }
            7 => {
                c.query_with_params(&format!("MATCH (n {{id: $id}}) SET n:{WALK}"), by_id(&id))
                    .unwrap();
            }
            8 => {
                // A wrong length (both paths skip it) or a removed property.
                let statement = if rng.below(2) == 0 {
                    "MATCH (n {id: $id}) SET n.emb = vector($v, 8, FLOAT32)"
                } else {
                    "MATCH (n {id: $id}) REMOVE n.emb"
                };
                c.query_with_params(statement, params(&[("id", id), ("v", rng.vector(8))]))
                    .unwrap();
            }
            9 => {
                c.query_with_params("MATCH (n {id: $id}) DETACH DELETE n", by_id(&id))
                    .unwrap();
            }
            10 => {
                // A FLOAT64 vector the matrix cannot pack exactly: it
                // declines while the vector exists. Rewritten right after
                // the check so the walk keeps exercising the matrix.
                c.query_with_params(
                    &format!("MATCH (n {{id: $id}}) SET n.emb = vector($v, {DIM}, FLOAT64)"),
                    params(&[("id", id.clone()), ("v", rng.vector(DIM))]),
                )
                .unwrap();
                assert_paths_agree(&s, &mut c, &mut rng, step);
                c.query_with_params(
                    &format!("MATCH (n {{id: $id}}) SET n.emb = vector($v, {DIM}, FLOAT32)"),
                    params(&[("id", id), ("v", rng.vector(DIM))]),
                )
                .unwrap();
            }
            _ => {
                // A committed explicit transaction with several writes.
                c.begin().unwrap();
                c.query_with_params(
                    &format!(
                        "MATCH (n {{id: $id}}) SET n.emb = vector($v, {DIM}, FLOAT32), n.hits = 1"
                    ),
                    params(&[("id", id), ("v", rng.vector(DIM))]),
                )
                .unwrap();
                create(&mut c, &mut rng, &mut next_id);
                c.commit().unwrap();
            }
        }
        assert_paths_agree(&s, &mut c, &mut rng, step);
    }
    // Six matrix-eligible searches per step; only the FLOAT64 steps decline.
    let served = take_vector_matrix_serves(WALK);
    assert!(
        served >= (steps * 6 / 2) as u64,
        "the matrix served {served} of {} searches",
        steps * 6
    );
}

#[test]
fn a_pinned_reader_keeps_its_snapshot_after_a_newer_reader_refreshes_the_matrix() {
    let s = Statements { label: PIN };
    let db = open(&s);
    let mut writer = db.connect().unwrap();
    let mut pinned = db.connect().unwrap();
    let mut fresh = db.connect().unwrap();
    let mut rng = Lcg(0xfeed);
    for id in 0..30 {
        writer
            .query_with_params(
                &s.create(),
                params(&[
                    ("id", Value::Int(id)),
                    ("v", rng.vector(DIM)),
                    ("g", rng.group()),
                ]),
            )
            .unwrap();
    }
    let q = params(&[("q", rng.vector(DIM)), ("k", Value::Int(10))]);
    take_vector_matrix_serves(PIN);
    // Build the matrix, then pin a reader at this snapshot. A read-only
    // explicit transaction has no pending writes, so the matrix serves it.
    let before = answer(&mut fresh, &s.unfiltered(), &q);
    pinned.begin().unwrap();
    assert_eq!(answer(&mut pinned, &s.unfiltered(), &q), before);
    assert_eq!(
        take_vector_matrix_serves(PIN),
        2,
        "both reads were matrix reads"
    );

    // Rewrite every vector.
    for id in 0..30 {
        writer
            .query_with_params(
                &format!("MATCH (n {{id: $id}}) SET n.emb = vector($v, {DIM}, FLOAT32)"),
                params(&[("id", Value::Int(id)), ("v", rng.vector(DIM))]),
            )
            .unwrap();
    }
    // A reader at the new snapshot refreshes the matrix past the pin.
    let after = answer(&mut fresh, &s.unfiltered(), &q);
    assert_eq!(after, oracle(&mut fresh, &s.unfiltered(), &q));
    assert_ne!(after, before, "the rewrite changed the answer");

    // The pinned reader still answers from its own snapshot, through the
    // `Value` scan: the matrix never rewinds.
    take_vector_matrix_serves(PIN);
    assert_eq!(answer(&mut pinned, &s.unfiltered(), &q), before);
    assert_eq!(
        take_vector_matrix_serves(PIN),
        0,
        "the pinned read declined"
    );
    pinned.commit().unwrap();
    assert_eq!(answer(&mut pinned, &s.unfiltered(), &q), after);
}
