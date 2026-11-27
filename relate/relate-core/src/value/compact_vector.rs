//! The compact tagged vector payload (ADR-XXXZ): a vector's packed
//! coordinates (ADR-0706) written as one standard-base64 string of their
//! little-endian bytes, under the tagged key `"b"` beside `"coord"`.
//!
//! The encoding is kind-faithful: the payload is the buffer the kind's own
//! family holds — `f32` for FLOAT32, FLOAT16 and BFLOAT16, `f64` for
//! FLOAT64, and the kind's integer width for INT8–INT64 — so the decoder
//! reads the family back from the kind alone. A vector whose buffer is not
//! its kind's own family (the `Int` family under a float kind, legal per
//! ADR-0706) and the empty vector keep the elementwise `"v"` list, so every
//! value round-trips unchanged.

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;

use super::{VectorCoordKind, VectorCoords};

/// The integer kinds' coordinate width in bytes; `None` for a float kind.
fn int_width(kind: VectorCoordKind) -> Option<usize> {
    match kind {
        VectorCoordKind::Int8 => Some(1),
        VectorCoordKind::Int16 => Some(2),
        VectorCoordKind::Int32 => Some(4),
        VectorCoordKind::Int64 => Some(8),
        _ => None,
    }
}

/// The compact payload for `coords` under `kind`, or `None` when the vector
/// keeps the elementwise form (empty, or a buffer outside the kind's family).
pub(super) fn encode(kind: VectorCoordKind, coords: &VectorCoords) -> Option<String> {
    if coords.is_empty() {
        return None;
    }
    let bytes: Vec<u8> = match coords {
        VectorCoords::F32(xs) if kind.is_f32_family() => {
            xs.iter().flat_map(|x| x.to_le_bytes()).collect()
        }
        VectorCoords::F64(xs) if kind == VectorCoordKind::Float64 => {
            xs.iter().flat_map(|x| x.to_le_bytes()).collect()
        }
        VectorCoords::Int(xs) => {
            // Under an integer kind every coordinate is within the kind's
            // range (the constructor's invariant), so the low `width` bytes
            // of its little-endian `i64` are the value.
            let width = int_width(kind)?;
            xs.iter()
                .flat_map(|x| x.to_le_bytes().into_iter().take(width))
                .collect()
        }
        _ => return None,
    };
    Some(BASE64.encode(bytes))
}

/// Decode a compact payload for `kind`. `None` when the payload is not
/// base64, is not a whole number of coordinates, is empty, or holds a
/// coordinate the kind cannot (a non-finite or inexact float): untrusted
/// persistence input never reaches the panicking constructor.
pub(super) fn decode(kind: VectorCoordKind, payload: &str) -> Option<VectorCoords> {
    let bytes = BASE64.decode(payload).ok()?;
    let width = if kind.is_f32_family() {
        4
    } else if kind == VectorCoordKind::Float64 {
        8
    } else {
        int_width(kind)?
    };
    if bytes.is_empty() || bytes.len() % width != 0 {
        return None;
    }
    let chunks = bytes.chunks_exact(width);
    let coords = if kind.is_f32_family() {
        VectorCoords::from_f32(
            chunks
                .map(|c| f32::from_le_bytes(c.try_into().expect("4-byte chunk")))
                .collect::<Vec<_>>(),
        )
    } else if kind == VectorCoordKind::Float64 {
        VectorCoords::from_f64(
            chunks
                .map(|c| f64::from_le_bytes(c.try_into().expect("8-byte chunk")))
                .collect::<Vec<_>>(),
        )
    } else {
        VectorCoords::from_int(chunks.map(sign_extend).collect::<Vec<_>>())
    };
    coords.invariant_violation(kind).ok()?;
    Some(coords)
}

/// A little-endian two's-complement integer of 1, 2, 4 or 8 bytes, widened.
fn sign_extend(le: &[u8]) -> i64 {
    match *le {
        [a] => i64::from(i8::from_le_bytes([a])),
        [a, b] => i64::from(i16::from_le_bytes([a, b])),
        [a, b, c, d] => i64::from(i32::from_le_bytes([a, b, c, d])),
        _ => i64::from_le_bytes(le.try_into().expect("an 8-byte integer chunk")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(kind: VectorCoordKind, coords: VectorCoords) {
        let payload = encode(kind, &coords).expect("a compact payload");
        let back = decode(kind, &payload).expect("decodes");
        assert_eq!(back, coords, "{kind:?}");
        assert_eq!(
            std::mem::discriminant(&back),
            std::mem::discriminant(&coords),
            "{kind:?} keeps its family"
        );
    }

    #[test]
    fn every_kind_roundtrips_its_own_family() {
        for kind in [
            VectorCoordKind::Float32,
            VectorCoordKind::Float16,
            VectorCoordKind::BFloat16,
        ] {
            roundtrip(kind, VectorCoords::from_f32(vec![1.0_f32, -0.5, 0.25]));
        }
        roundtrip(
            VectorCoordKind::Float64,
            VectorCoords::from_f64(vec![0.1_f64, -1e300, 3.0]),
        );
        roundtrip(
            VectorCoordKind::Int8,
            VectorCoords::from_int(vec![-128_i64, 0, 127]),
        );
        roundtrip(
            VectorCoordKind::Int16,
            VectorCoords::from_int(vec![-32768_i64, 1, 32767]),
        );
        roundtrip(
            VectorCoordKind::Int32,
            VectorCoords::from_int(vec![i64::from(i32::MIN), -1, i64::from(i32::MAX)]),
        );
        roundtrip(
            VectorCoordKind::Int64,
            VectorCoords::from_int(vec![i64::MIN, 0, i64::MAX]),
        );
    }

    #[test]
    fn integer_kinds_write_their_own_width() {
        let coords = VectorCoords::from_int(vec![1_i64, -1, 7]);
        let bytes = |kind| BASE64.decode(encode(kind, &coords).unwrap()).unwrap().len();
        assert_eq!(bytes(VectorCoordKind::Int8), 3);
        assert_eq!(bytes(VectorCoordKind::Int16), 6);
        assert_eq!(bytes(VectorCoordKind::Int32), 12);
        assert_eq!(bytes(VectorCoordKind::Int64), 24);
    }

    #[test]
    fn a_buffer_outside_the_kinds_family_and_the_empty_vector_stay_elementwise() {
        // The Int family under a float kind is legal (ADR-0706).
        let ints = VectorCoords::from_int(vec![1_i64, 2]);
        assert_eq!(encode(VectorCoordKind::Float32, &ints), None);
        assert_eq!(encode(VectorCoordKind::Float64, &ints), None);
        assert_eq!(
            encode(
                VectorCoordKind::Float32,
                &VectorCoords::from_f32(Vec::new())
            ),
            None
        );
    }

    #[test]
    fn malformed_payloads_are_refused_not_panicked() {
        let kind = VectorCoordKind::Float32;
        assert_eq!(decode(kind, "not base64!"), None);
        assert_eq!(
            decode(kind, &BASE64.encode([0_u8; 3])),
            None,
            "partial coordinate"
        );
        assert_eq!(decode(kind, ""), None, "empty payload");
        let nan = BASE64.encode(f32::NAN.to_le_bytes());
        assert_eq!(decode(kind, &nan), None, "non-finite coordinate");
        // 0.1 as f32 is not exactly representable in FLOAT16.
        let inexact = BASE64.encode(0.1_f32.to_le_bytes());
        assert_eq!(
            decode(VectorCoordKind::Float16, &inexact),
            None,
            "inexact for the kind"
        );
    }
}
