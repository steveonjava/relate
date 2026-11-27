---
type: adr
area: engine
name: XXXY-packed-vector-values
status: proposed
tags:
  - memory
  - perf
title: Packed vector values — typed coordinate buffers in memory, unchanged encodings on disk
REFERENCES:
  - "[[adr/0042-graph-memory-limit]]"
  - "[[adr/0127-store-version-compatibility]]"
  - "[[adr/0170-shared-value-payloads]]"
  - "[[adr/0424-vector-binary-companion]]"
  - "[[adr/0462-value-nesting-depth]]"
---

# XXXY: Packed vector values — typed coordinate buffers in memory, unchanged encodings on disk

> Number unminted: written outside the maintainer team, with no mint
> claim. It builds on the proposed packed vector matrix (ADR-XXXX).

## Context

`Value::Vector` holds `Arc<Vec<Value>>`
([ADR-0170](./0170-shared-value-payloads.md)): every coordinate is a 48-byte
`Value::Float` or `Value::Int`. A 384-dimension FLOAT32 vector is about
18 KB in memory against 1.5 KB of coordinate data — a store of 10,000 such
nodes holds about 180 MB of vector coordinates, and the whole graph is
memory-resident. Agent-memory workloads, the motivating case, keep one
embedding per node.

## Decision

1. `Value::Vector { coord, values: Arc<VectorData> }`. `VectorData` holds
   the coordinates as a typed buffer: `f32` for FLOAT32, FLOAT16 and
   BFLOAT16 (every FLOAT16 and BFLOAT16 value is an exact `f32`), `f64` for
   FLOAT64, and `i8`/`i16`/`i32`/`i64` for the INT kinds.
2. **Packing never changes a value.** A coordinate packs only when it is
   the variant its kind produces and comes back bit for bit. Stores can
   hold vectors that `vector()` would have narrowed but a decoder did not
   (the tagged WAL/Parquet decoder and `relate pull` do not narrow); those,
   and mixed `Int`/`Float` lists, stay in `VectorData::Values` element for
   element and behave exactly as before.
3. **Reads widen to the packed `Value`.** Equality (`-0.0 == 0.0`, NaN
   equals nothing), ordering, group keys, rendering, `Debug`, the depth
   rules ([ADR-0462](./0462-value-nesting-depth.md): a vector stays one container
   level whose coordinates are leaves), the `CypherValue` bridges and the
   tagged JSON encoder all see the `Value`s they saw before.
4. **Encodings are unchanged.** The WAL and the Parquet residual column
   write each coordinate as before, byte for byte, so this change needs no
   segment magic or format version
   ([ADR-0127](./0127-store-version-compatibility.md)).
5. **The logical memory figure is unchanged**
   ([ADR-0042](./0042-graph-memory-limit.md)): 16 per vector plus each
   coordinate's own figure. A memory limit admits exactly what it admitted
   before; the process simply uses less real memory under it.
6. `Value::vector(coord, values)` is the one constructor
   ([ADR-0424](./0424-vector-binary-companion.md) Decision 2).
7. `size_of::<Value>()` stays 48, asserted at compile time.

## Follow-up (not in this decision)

A compact on-disk vector encoding: the WAL and Parquet write about 30–40
bytes per FLOAT32 coordinate as tagged JSON, which dominates snapshot size
and open time for vector-heavy stores. That needs a new segment magic, a
new Parquet `format_version`, legacy readers and golden fixtures under
ADR-0127, and a policy for the non-exact legacy coordinates of Decision 2.

## Consequences

- A FLOAT32 coordinate costs 4 bytes instead of 48 in memory.
- The packed vector matrix (ADR-XXXX) copies FLOAT32 rows instead of
  converting every coordinate.
- Code that read `&[Value]` from a vector now reads coordinates through
  `VectorData` accessors.

## Later references

- Decision 4 (encodings unchanged) is superseded for packed vectors by
  [ADR-XXXZ](./XXXZ-compact-vector-encoding.md): the WAL and the Parquet
  residual column write packed coordinates as one base64 payload, behind a
  new WAL magic and manifest version.
