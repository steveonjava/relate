---
type: adr
area: engine
name: XXXZ-compact-vector-encoding
status: proposed
tags:
  - storage
  - wal
title: Compact vector encoding — packed coordinates as one base64 payload in the WAL and Parquet residual
REFERENCES:
  - "[[adr/0120-ontology-document-persistence]]"
  - "[[adr/0127-store-version-compatibility]]"
  - "[[adr/0534-wide-column-parquet-shards]]"
  - "[[adr/0553-wide-columns-are-the-parquet-checkpoint-format]]"
  - "[[adr/0706-vector-packed-coordinates]]"
---

# XXXZ: Compact vector encoding — packed coordinates as one base64 payload in the WAL and Parquet residual

> Number unminted: written outside the maintainer team, with no mint
> claim. It is the packed durable encoding that
> [ADR-0706](./0706-vector-packed-coordinates.md) Decision 5 defers to a
> separate follow-up decision.

## Context

The WAL and the Parquet residual column write a vector in the tagged JSON
form, one tagged object per coordinate:
`{"coord":"FLOAT32","t":"vector","v":[{"t":"float","v":0.10000000149011612},…]}`
— 30–40 bytes per FLOAT32 coordinate. For vector-heavy stores this dominates
both the store's size on disk and the time to open it (every coordinate is
parsed as a JSON object). Since ADR-0706 the coordinates are already packed
in memory, one `Arc`-ed slice per coordinate family (`VectorCoords`).

## Decision

1. **Compact form, kind-faithful.** A vector whose buffer is its kind's own
   family (ADR-0706) is written as `{"coord": K, "t": "vector", "b": B}`,
   where `B` is the standard base64 (with padding) of the buffer in
   little-endian byte order: `f32` for FLOAT32, FLOAT16 and BFLOAT16,
   `f64` for FLOAT64, and the kind's own width (1, 2, 4 or 8 bytes) for
   INT8–INT64. The `Int` family under a float kind (legal per ADR-0706)
   and the empty vector keep the `"v"` element list, so no value changes
   on the way through. FLOAT16 and BFLOAT16 keep the `f32` buffer the value
   already holds; a narrower durable width is a separate decision.
2. **One decoder reads every form.** The tagged decoder reads `"b"` back
   through `VectorCoords::from_f32` / `from_f64` / `from_int`, chosen by the
   kind alone, and `"v"` as before. A `"b"` that is not base64, not a whole
   number of coordinates, or holds a coordinate the kind cannot (checked
   with `VectorCoords::invariant_violation`, never the panicking
   constructor) is a typed storage error. Every older store stays readable
   without a separate legacy decoder.
3. **WAL version 2** ([ADR-0127](./0127-store-version-compatibility.md)
   Decision 5): new segments start `MDBWAL03`, or `MDBWAL04` while the
   store holds an ontology ([ADR-0120](./0120-ontology-document-persistence.md)
   §4). `MDBWAL01`/`MDBWAL02` stay readable and are never written. Before
   its first append, a writer whose active segment carries an older magic
   rotates to a fresh current one — unconditionally, even with no commits
   yet, like the ontology rotation — so a compact record never lands where
   an older binary would replay it. A store opened but never written stays
   readable by older binaries; a read-only open never rotates.
4. **Parquet manifest versions 7 and 8** (the ontology twin): v5/v6's wide
   parts ([ADR-0553](./0553-wide-columns-are-the-parquet-checkpoint-format.md)) with compact vectors
   in the residual tail ([ADR-0534](./0534-wide-column-parquet-shards.md)). v5
   and v6 become legacy: migrate-on-open's checkpoint re-encodes every part
   (the one rewrite predicate, `writes_current_parts`, now covers both the
   legacy→wide and the wide→compact upgrade), so no element-list part
   survives under a v7 manifest. v7 and v8 join the readable set; an older
   binary rejects them at the manifest gate before it changes anything.
5. **Where the form reaches.** The tagged form is also how the checkpoint
   theater's index options serialize inside every codec's manifest. Index
   option values are allowlisted scalars (`vector_config`, `ddl_options`),
   so no vector reaches them, and the JSON, rkyv and markdown property
   values use cypher-json, which this decision does not touch.
6. **Dependency.** `relate-core` takes the workspace's `base64` (pure Rust,
   no transitive dependencies; already used by `relate-auth`, `relate-load`
   and `relate-cli`).

## Consequences

- A FLOAT32 coordinate costs about 5.3 bytes in the WAL and the residual
  column instead of 30–40, and decodes without a JSON object per
  coordinate.
- Opening a v5/v6 store with a durable VFS runs one full re-encoding
  checkpoint (the ADR-0553 upgrade path); a large store pays it once.
- Older binaries refuse a store this binary has written to — at the WAL
  magic or the manifest version — before mutating it.
- Golden fixtures: a set written by the last release before this change
  (v5 manifest, an `MDBWAL01` tail carrying vectors) pins that such a store
  opens, migrates and keeps its values.
