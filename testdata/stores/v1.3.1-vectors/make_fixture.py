"""Write the v1.3.1 vector golden store: a v5 Parquet snapshot with vectors, then an
MDBWAL01 tail with vectors, left un-checkpointed (the process exits hard).

Run with relate-db built from relatedb/relate main at 55aa45ed (1.3.1); see testdata/stores/README.md:
  python make_fixture.py OUT_DIR
"""

import json
import os
import sys

import relate

out = sys.argv[1]
if os.path.exists(out) and os.listdir(out):
    sys.exit(f"{out} is not empty; a golden set is never regenerated in place")
os.makedirs(out, exist_ok=True)
store = os.path.join(out, "parquet")
db = relate.connect(store)
db.execute(
    "CREATE VECTOR INDEX doc_embedding FOR (n:Doc) ON (n.e) WITH [n.grp] "
    "OPTIONS {indexConfig: {`vector.dimensions`: 4, `vector.similarity_function`: 'cosine'}}"
)
# Checkpointed rows: every packed kind, plus a FLOAT64 coordinate that is not
# an exact f32 and a FLOAT32 vector built from an f32-exact list.
db.execute(
    "CREATE (:Doc {id: 1, grp: 'a', e: vector([0.5, -0.25, 1.0, 0.0], 4, FLOAT32)}), "
    "(:Doc {id: 2, grp: 'b', e: vector([0.1, 0.2, 0.3, 0.4], 4, FLOAT64)}), "
    "(:Doc {id: 3, grp: 'a', e: vector([-128, 0, 1, 127], 4, INT8)}), "
    "(:Doc {id: 4, grp: 'b', e: vector([70000, -3, 0, 1], 4, INT32)}), "
    "(:Doc {id: 5, grp: 'a', e: vector([0.1, 0.2, 0.3, 0.4], 4, FLOAT32)})"
)
db.flush()  # checkpoint: these rows live in the v5 snapshot
# The WAL tail: a new vector node, a vector rewrite, an unrelated write.
db.execute("CREATE (:Doc {id: 6, grp: 'b', e: vector([1.0, 2.0, 3.0, 4.0], 4, FLOAT32)})")
db.execute("MATCH (n:Doc {id: 1}) SET n.e = vector([0.75, 0.5, -1.0, 2.0], 4, FLOAT32)")
db.execute("MATCH (n:Doc {id: 3}) SET n.grp = 'c'")
rows = db.execute(
    "MATCH (n:Doc) RETURN n.id AS id, n.grp AS grp, n.e AS e ORDER BY id"
).fetchall()
expected = [
    {"id": r["id"], "grp": r["grp"], "e": [float(x) for x in r["e"].values]}
    for r in rows
]
with open(os.path.join(out, "expected.json"), "w") as f:
    json.dump({"relate_db": relate.__version__, "rows": expected}, f, indent=2)
    f.write("\n")
print(json.dumps(expected))
sys.stdout.flush()
os._exit(0)  # no close, no drop: the tail stays WAL-only
