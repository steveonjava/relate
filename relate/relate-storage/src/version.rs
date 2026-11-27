//! Store-version registry (ADR-0127): the single source of truth for the
//! version marker of every durable subsystem — the Parquet manifest's
//! `format_version`, the JSON snapshot's `value_encoding`, the WAL segment
//! magic and the `.rl` bundle superblock magic + `VERSION`. Writers take
//! their current marker from here and readers gate on the readable sets
//! declared here; a future format ADR changes this module and nothing else
//! to declare a new version (ADR-0120 is the first consumer).
//!
//! Every gate — the ADR-0114 unknown-version rejections, the WAL ownership
//! admission, and migrate-on-open — consults the one per-marker
//! [`Classification`]. Detection is the marker the codec loader already
//! decoded: snapshot loaders construct the post-gate [`SnapshotMarker`] at
//! their own readable gate and return it with the decoded state, so
//! detection costs no extra I/O (Decision 2). [`MigrationReport`] records
//! what migrate-on-open rewrote (Decision 8).

mod report;

pub(crate) use report::{annotate_legacy_failure, MigrationReport, Subsystem};

/// How a persisted version marker compares to what this binary writes and
/// can read (ADR-0127 Decision 2). Every version gate and the
/// migrate-on-open decision consult this one classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Classification<T> {
    /// What this binary writes.
    Current,
    /// Readable but older than current: migrate-on-open rewrites it.
    Legacy(T),
    /// Not in the readable set: open fails at the ADR-0114 gate.
    Unreadable(T),
}

/// Snapshot manifest `format_version` facts — codec-neutral (every codec
/// that writes a `manifest.json` gates on them), so they compile with any
/// manifest-bearing codec: the Parquet codec (whose reader lives in
/// `snapshot::native`, ADR-0105) or an experimental one.
#[cfg(manifest_codec)]
pub(crate) mod manifest {
    use super::Classification;
    use crate::codec::SnapshotCodecKind;

    /// Oldest manifest this binary can load.
    pub(crate) const MIN_READABLE_VERSION: u32 = 1;
    /// What this binary writes while the manifest selects no ontology
    /// object and the codec writes the legacy part encoding — the
    /// experimental codecs only (ADR-0537); the Parquet codec writes the
    /// wide pair (ADR-0553).
    pub(crate) const CURRENT_VERSION: u32 = 3;
    /// What this binary writes when the manifest selects an ontology object
    /// and the codec writes the legacy part encoding (ADR-0120 §5). A v4
    /// manifest is a v3 manifest plus the ontology selection.
    pub(crate) const ONTOLOGY_VERSION: u32 = 4;
    /// What the Parquet codec writes for a store without an ontology
    /// object (ADR-0553): one typed column per promoted property key plus
    /// a residual tagged-JSON tail (ADR-0534).
    pub(crate) const WIDE_VERSION: u32 = 5;
    /// What the Parquet codec wrote when the manifest selected an ontology
    /// object (ADR-0120 §5): a v6 manifest is a v5 manifest plus
    /// `ontology_path`.
    pub(crate) const WIDE_ONTOLOGY_VERSION: u32 = 6;
    /// What the Parquet codec writes for a store without an ontology
    /// object: v5's wide parts with the residual tail's vectors in the
    /// compact tagged form (ADR-XXXZ), which an older binary cannot decode.
    pub(crate) const COMPACT_VERSION: u32 = 7;
    /// v7 plus `ontology_path` (ADR-0120 §5), as v6 is to v5.
    pub(crate) const COMPACT_ONTOLOGY_VERSION: u32 = 8;
    /// Every readable version; v1/v2 use the monolithic
    /// `nodes.parquet`/`relationships.parquet` fallback reader (ADR-0005,
    /// pre-ADR-0022 shards), v3/v4 carry the legacy tagged-JSON property
    /// column, v5/v6 wide-column parts (ADR-0534), v7/v8 wide-column parts
    /// with compact vectors (ADR-XXXZ). One property decoder reads every
    /// tagged form, so the versions differ in what they promise, not in
    /// the reader.
    pub(crate) const READABLE: &[u32] = &[
        MIN_READABLE_VERSION,
        2,
        CURRENT_VERSION,
        ONTOLOGY_VERSION,
        WIDE_VERSION,
        WIDE_ONTOLOGY_VERSION,
        COMPACT_VERSION,
        COMPACT_ONTOLOGY_VERSION,
    ];

    /// The version a manifest is written with (ADR-0120 §8: the format
    /// follows the content; ADR-0534: the part encoding follows the
    /// codec — the wide pair for a codec that writes wide parts, the
    /// legacy pair for one that does not): the ontology half of each pair
    /// when the manifest selects an ontology object.
    pub(crate) fn version_for_write(has_ontology: bool, wide: bool) -> u32 {
        match (has_ontology, wide) {
            (true, true) => COMPACT_ONTOLOGY_VERSION,
            (false, true) => COMPACT_VERSION,
            (true, false) => ONTOLOGY_VERSION,
            (false, false) => CURRENT_VERSION,
        }
    }

    /// Whether a manifest's parts are in the part encoding this binary
    /// writes — wide, with compact vectors (ADR-XXXZ). A checkpoint over
    /// any other manifest re-encodes every part, so no older-encoding part
    /// survives under a current manifest (the ADR-0553 legacy→wide upgrade
    /// and the ADR-XXXZ wide→compact one are the same rewrite).
    #[cfg(parquet_codec)]
    pub(crate) fn writes_current_parts(version: u32) -> bool {
        version == COMPACT_VERSION || version == COMPACT_ONTOLOGY_VERSION
    }

    /// The version a manifest migration publishes: the same codec and
    /// content facts the migration checkpoint hands its codec — the wide
    /// pair for a codec that writes wide parts (ADR-0553), the legacy
    /// pair for one that does not (ADR-0537), the ontology half
    /// following the content (ADR-0120 §8).
    pub(crate) fn published_with(codec: SnapshotCodecKind, ontology: bool) -> u32 {
        version_for_write(ontology, codec.writes_wide_parts())
    }

    /// Classify a decoded manifest `format_version` against the content it
    /// carries (ADR-0127 Decision 2, ADR-0120 §8). Both pairs this binary
    /// writes are current — the legacy `(3, no ontology)` / `(4, ontology)`
    /// of the experimental codecs (ADR-0537) and the wide `(5, no
    /// ontology)` / `(6, ontology)` the Parquet codec writes (ADR-0553); a
    /// legacy-encoded Parquet store upgrades to the wide pair at its next
    /// checkpoint, never the reverse. Every other readable pair is legacy
    /// and migrate-on-open normalizes it to the content's version.
    pub(crate) fn classify(version: u32, has_ontology: bool) -> Classification<u32> {
        let writes = [
            version_for_write(has_ontology, false),
            version_for_write(has_ontology, true),
        ];
        if writes.contains(&version) {
            Classification::Current
        } else if READABLE.contains(&version) {
            Classification::Legacy(version)
        } else {
            Classification::Unreadable(version)
        }
    }

    /// The ADR-0114 gate for a decoded manifest `format_version`:
    /// classify it and reject an unreadable store with this subsystem's
    /// one unsupported-version error; a readable version comes back as
    /// the [`super::SnapshotMarker`] the loader hands to its caller.
    pub(crate) fn gate(
        version: u32,
        has_ontology: bool,
    ) -> relate_core::Result<super::SnapshotMarker> {
        match classify(version, has_ontology) {
            Classification::Current => Ok(super::SnapshotMarker::Current),
            Classification::Legacy(version) => Ok(super::SnapshotMarker::Legacy(
                super::Subsystem::Manifest,
                u64::from(version),
            )),
            Classification::Unreadable(version) => Err(relate_core::Error::storage(format!(
                "unsupported snapshot version {version}"
            ))),
        }
    }
}

/// JSON snapshot: `graph.json` `value_encoding`. The envelope has no
/// separate `format_version`; this marker *is* the JSON codec's version
/// dimension (ADR-0127 Decision 1). The persisted shape (`Option<u64>`,
/// absent means encoding 1) is normalized once, in [`classify`].
pub(crate) mod value_encoding {
    use super::Classification;

    /// The version an absent marker means, and the oldest this binary loads.
    pub(crate) const ABSENT: u64 = 1;
    /// What this binary writes while `graph.json` carries no ontology
    /// document.
    pub(crate) const CURRENT_VERSION: u64 = 2;
    /// What this binary writes when `graph.json` carries the inline
    /// `ontology` document (ADR-0120 §6): value encoding 2 plus that field.
    pub(crate) const ONTOLOGY_VERSION: u64 = 3;
    /// Every readable marker, after the absent marker is normalized to
    /// encoding 1.
    pub(crate) const READABLE: &[u64] = &[ABSENT, CURRENT_VERSION, ONTOLOGY_VERSION];

    /// The encoding `graph.json` is written with (ADR-0120 §8: the format
    /// follows the content): [`ONTOLOGY_VERSION`] when it carries the
    /// inline ontology document, [`CURRENT_VERSION`] otherwise.
    pub(crate) fn version_for_write(has_ontology: bool) -> u64 {
        if has_ontology {
            ONTOLOGY_VERSION
        } else {
            CURRENT_VERSION
        }
    }

    /// Classify a decoded `value_encoding` marker against the content it
    /// carries, normalizing the absent marker to encoding 1 (ADR-0127
    /// Decision 2, ADR-0120 §8). Only the pair the writer emits is current
    /// — `(2, no ontology)` or `(3, ontology)`; every other readable pair
    /// is legacy and migrate-on-open normalizes it to the content's
    /// version.
    pub(crate) fn classify(marker: Option<u64>, has_ontology: bool) -> Classification<u64> {
        let marker = marker.unwrap_or(ABSENT);
        if marker == version_for_write(has_ontology) {
            Classification::Current
        } else if READABLE.contains(&marker) {
            Classification::Legacy(marker)
        } else {
            Classification::Unreadable(marker)
        }
    }

    /// The ADR-0114 gate for a decoded `value_encoding` marker: normalize
    /// the absent marker once, classify, and reject an unreadable store
    /// with this subsystem's one unsupported-version error. A readable
    /// marker comes back with its normalized version — which the loader
    /// needs for decode — and the [`super::SnapshotMarker`] it hands to
    /// its caller.
    pub(crate) fn gate(
        marker: Option<u64>,
        has_ontology: bool,
    ) -> relate_core::Result<(u64, super::SnapshotMarker)> {
        match classify(marker, has_ontology) {
            // The store's actual write version, not the no-ontology
            // default: `(3, ontology)` is Current too, and the loader
            // needs the 3 back for decode.
            Classification::Current => Ok((
                version_for_write(has_ontology),
                super::SnapshotMarker::Current,
            )),
            Classification::Legacy(version) => Ok((
                version,
                super::SnapshotMarker::Legacy(super::Subsystem::ValueEncoding, version),
            )),
            Classification::Unreadable(other) => Err(relate_core::Error::storage(format!(
                "unsupported graph value encoding: {other}"
            ))),
        }
    }
}

/// WAL: segment identity magic. `MDBWAL01` is de-facto WAL version 1;
/// ADR-0120's `MDBWAL02` is its ontology-holding twin (ADR-0127
/// Decision 5). ADR-XXXZ's compact vector encoding is the second WAL
/// version: `MDBWAL03` and its ontology twin `MDBWAL04`, so an older binary
/// fails closed at the magic before it meets a record it cannot decode.
pub(crate) mod wal {
    use super::Classification;

    /// Oldest segment magic this binary can replay: WAL version 1 without
    /// an ontology (tagged vectors as element lists).
    pub(crate) const MIN_READABLE_MAGIC: &[u8; 8] = b"MDBWAL01";
    /// WAL version 1 with an ontology (ADR-0120 §4). Read, never written.
    pub(crate) const LEGACY_ONTOLOGY_MAGIC: &[u8; 8] = b"MDBWAL02";
    /// Magic written at the head of a segment created while the store
    /// holds an ontology, committed or still pending in the WAL
    /// (ADR-0120 §4), at the current record encoding (ADR-XXXZ). `pub`
    /// (not `pub(crate)`) for the same reason as `CURRENT_MAGIC`: the `wal`
    /// module re-exports it.
    pub const ONTOLOGY_MAGIC: &[u8; 8] = b"MDBWAL04";
    /// Magic this binary writes at the head of every new segment whose
    /// store holds no ontology: the current record encoding (ADR-XXXZ).
    /// `pub` (not `pub(crate)`) because the doc-hidden public `wal::MAGIC`
    /// re-export is backed by this constant.
    pub const CURRENT_MAGIC: &[u8; 8] = b"MDBWAL03";
    /// Every readable segment magic.
    pub(crate) const READABLE_MAGICS: &[&[u8; 8]] = &[
        MIN_READABLE_MAGIC,
        LEGACY_ONTOLOGY_MAGIC,
        CURRENT_MAGIC,
        ONTOLOGY_MAGIC,
    ];

    /// Classify a decoded segment magic (ADR-0127 Decision 2). The
    /// default write marker is `Current`; every other readable magic —
    /// this binary's own ontology twin included, which is a per-segment
    /// content choice rather than format age — classifies `Legacy` in the
    /// registry's "not the default write marker" sense. No WAL migration
    /// rewrites a segment: an older-encoding segment is read as it is and
    /// the next append rotates past it ([`writes_current_encoding`]).
    pub(crate) fn classify(magic: &[u8; 8]) -> Classification<[u8; 8]> {
        match magic {
            m if m == CURRENT_MAGIC => Classification::Current,
            m if READABLE_MAGICS.contains(&m) => Classification::Legacy(*m),
            m => Classification::Unreadable(*m),
        }
    }

    /// Whether a segment may hold ontology ops (ADR-0120 §4): either
    /// version's ontology twin.
    pub(crate) fn holds_ontology(magic: &[u8; 8]) -> bool {
        magic == ONTOLOGY_MAGIC || magic == LEGACY_ONTOLOGY_MAGIC
    }

    /// Whether a segment's records are in this binary's encoding
    /// (ADR-XXXZ): the one predicate the append path checks before it
    /// writes, so a current-encoding record never lands in a segment an
    /// older binary would accept.
    pub(crate) fn writes_current_encoding(magic: &[u8; 8]) -> bool {
        magic == CURRENT_MAGIC || magic == ONTOLOGY_MAGIC
    }

    /// Whether a segment magic is readable. The single predicate behind
    /// both the WAL scanner and the native-ownership admission, so they
    /// cannot disagree about what a WAL segment is (ADR-0127 Decision 5).
    pub(crate) fn is_readable(magic: &[u8; 8]) -> bool {
        !matches!(classify(magic), Classification::Unreadable(_))
    }
}

/// Bundle container: superblock magic + `VERSION` (ADR-0074). Frozen for
/// payload changes; bumped only for a true container layout change
/// (ADR-0127 Decision 6).
pub(crate) mod bundle {
    use super::Classification;

    /// Oldest readable superblock magic; also what this binary writes while
    /// the container layout is frozen.
    pub(crate) const MIN_READABLE_MAGIC: &[u8; 8] = b"MDBCLB01";
    /// Oldest readable superblock `VERSION`; also what this binary writes.
    pub(crate) const MIN_READABLE_VERSION: u32 = 1;
    pub(crate) const CURRENT_MAGIC: &[u8; 8] = MIN_READABLE_MAGIC;
    pub(crate) const CURRENT_VERSION: u32 = MIN_READABLE_VERSION;
    /// Every readable (magic, `VERSION`) pair.
    pub(crate) const READABLE: &[(&[u8; 8], u32)] = &[(MIN_READABLE_MAGIC, MIN_READABLE_VERSION)];

    /// Classify a decoded superblock marker as one (magic, `VERSION`) pair
    /// (ADR-0127 Decision 2).
    pub(crate) fn classify(magic: &[u8; 8], version: u32) -> Classification<([u8; 8], u32)> {
        let pair = (*magic, version);
        match pair {
            (m, v) if m == *CURRENT_MAGIC && v == CURRENT_VERSION => Classification::Current,
            (m, v) if READABLE.contains(&(&m, v)) => Classification::Legacy(pair),
            _ => Classification::Unreadable(pair),
        }
    }
}

/// The snapshot marker a codec loader decoded, after its readable gate
/// passed (ADR-0127 Decision 2): the store is at the current format, or at
/// a readable legacy version that migrate-on-open upgrades.
/// Constructed by the codec loader at its own readable gate, where the
/// legacy subsystem is known locally (ADR-0127 Decision 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SnapshotMarker {
    Current,
    Legacy(Subsystem, u64),
}

#[cfg(test)]
#[path = "version/tests.rs"]
mod tests;
