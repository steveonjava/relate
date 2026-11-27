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
---

# XXXZ: Compact vector encoding — packed coordinates as one base64 payload in the WAL and Parquet residual

> Number unminted: written outside the maintainer team, with no mint
> claim. It builds on the proposed packed vector values
> ([ADR-XXXY](./XXXY-packed-vector-values.md)) and supersedes its Decision 4
> for packed vectors.

## Context

The WAL and the Parquet residual column write a vector in the tagged JSON
form, one tagged object per coordinate:
`{"coord":"FLOAT32","t":"vector","v":[{"t":"float","v":0.10000000149011612},…]}`
— 30–40 bytes per FLOAT32 coordinate. For vector-heavy stores this dominates
both the store's size on disk and the time to open it (every coordinate is
parsed as a JSON object). Since ADR-XXXY the coordinates are already packed
in memory.

## Decision

1. **Compact form.** A vector whose coordinates are packed (ADR-XXXY) is
   written as `{"coord": K, "t": "vector", "b": B}`, where `B` is the
   standard base64 (with padding) of the packed buffer in little-endian
   byte order: `f32` for FLOAT32, FLOAT16 and BFLOAT16, `f64` for FLOAT64,
   and the integer width for the INT kinds. A vector kept element by
   element (`VectorData::Values`: non-exact legacy coordinates, mixed
   `Int`/`Float` lists) keeps the `"v"` element list, so no value changes
   on the way through.
2. **One decoder reads every form.** The tagged decoder reads `"b"` into
   the packed variant `VectorData::pack` would have chosen for the kind,
   and `"v"` as before. Every older store stays readable without a
   separate legacy decoder.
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
