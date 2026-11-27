//! A vector's coordinates, packed by type (ADR-XXXY).
//!
//! `Value::Vector` used to hold `Vec<Value>`: a 48-byte tagged `Value` per
//! coordinate. [`VectorData`] holds the same coordinates as a typed buffer —
//! `f32` for the FLOAT32, FLOAT16 and BFLOAT16 kinds (every FLOAT16 and
//! BFLOAT16 value is an exact `f32`), `f64` for FLOAT64, and the integer
//! width for the INT kinds — so a 384-dimension FLOAT32 vector takes 1.5 KB
//! instead of 18 KB.
//!
//! Nothing observable changes. Packing happens only when every coordinate
//! is the variant the kind produces (`Float` for float kinds, `Int` for
//! integer kinds) and survives the round trip into the buffer bit for bit.
//! Anything else — a coordinate `vector()` would have narrowed but a legacy
//! decoder did not, a mixed `Int`/`Float` list, a NaN — stays in
//! [`VectorData::Values`] element for element. Every read widens back to the
//! exact `Value` that was packed: [`VectorData::get`] of a packed FLOAT32
//! coordinate is the `Value::Float` that went in, so equality, ordering,
//! rendering, hashing and the WAL and snapshot encodings see the values they
//! saw before.

use std::fmt;

use super::Value;
use crate::VectorCoordKind;

/// The coordinates of one vector. See the module docs.
#[derive(Clone)]
pub enum VectorData {
    F32(Box<[f32]>),
    F64(Box<[f64]>),
    I8(Box<[i8]>),
    I16(Box<[i16]>),
    I32(Box<[i32]>),
    I64(Box<[i64]>),
    /// Coordinates that do not pack exactly for their kind, kept as-is.
    Values(Box<[Value]>),
}

impl VectorData {
    /// Pack `values` for `coord`, or keep them element for element when any
    /// coordinate would not come back unchanged.
    pub fn pack(coord: VectorCoordKind, values: Vec<Value>) -> Self {
        let packed = if is_float_kind(coord) {
            Self::pack_floats(
                coord,
                values.iter().map(|value| match value {
                    Value::Float(f) => Some(*f),
                    _ => None,
                }),
            )
        } else {
            Self::pack_ints(
                coord,
                values.iter().map(|value| match value {
                    Value::Int(i) => Some(*i),
                    _ => None,
                }),
            )
        };
        packed.unwrap_or_else(|| VectorData::Values(values.into_boxed_slice()))
    }

    /// Pack float coordinates read straight from an encoding, without
    /// building `Value`s first: the [`VectorData::pack`] rule for coordinates
    /// that are all `Value::Float`. `None` (a `None` item, an integer kind,
    /// or a coordinate that would not come back unchanged) means the caller
    /// takes the `Value` path.
    pub fn pack_floats(
        coord: VectorCoordKind,
        coords: impl Iterator<Item = Option<f64>>,
    ) -> Option<Self> {
        match coord {
            VectorCoordKind::Float32 | VectorCoordKind::Float16 | VectorCoordKind::BFloat16 => {
                collect(coords, |f| {
                    let narrowed = f as f32;
                    (f64::from(narrowed).to_bits() == f.to_bits()).then_some(narrowed)
                })
                .map(VectorData::F32)
            }
            VectorCoordKind::Float64 => collect(coords, Some).map(VectorData::F64),
            _ => None,
        }
    }

    /// [`VectorData::pack_floats`]' integer twin: the rule for coordinates
    /// that are all `Value::Int`.
    pub fn pack_ints(
        coord: VectorCoordKind,
        coords: impl Iterator<Item = Option<i64>>,
    ) -> Option<Self> {
        match coord {
            VectorCoordKind::Int8 => collect(coords, |i| i8::try_from(i).ok()).map(VectorData::I8),
            VectorCoordKind::Int16 => {
                collect(coords, |i| i16::try_from(i).ok()).map(VectorData::I16)
            }
            VectorCoordKind::Int32 => {
                collect(coords, |i| i32::try_from(i).ok()).map(VectorData::I32)
            }
            VectorCoordKind::Int64 => collect(coords, Some).map(VectorData::I64),
            _ => None,
        }
    }

    /// Number of coordinates.
    pub fn len(&self) -> usize {
        match self {
            VectorData::F32(xs) => xs.len(),
            VectorData::F64(xs) => xs.len(),
            VectorData::I8(xs) => xs.len(),
            VectorData::I16(xs) => xs.len(),
            VectorData::I32(xs) => xs.len(),
            VectorData::I64(xs) => xs.len(),
            VectorData::Values(xs) => xs.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Coordinate `i` as the `Value` that was packed. Panics when `i` is out
    /// of range, like slice indexing.
    pub fn get(&self, i: usize) -> Value {
        match self {
            VectorData::F32(xs) => Value::Float(f64::from(xs[i])),
            VectorData::F64(xs) => Value::Float(xs[i]),
            VectorData::I8(xs) => Value::Int(i64::from(xs[i])),
            VectorData::I16(xs) => Value::Int(i64::from(xs[i])),
            VectorData::I32(xs) => Value::Int(i64::from(xs[i])),
            VectorData::I64(xs) => Value::Int(xs[i]),
            VectorData::Values(xs) => xs[i].clone(),
        }
    }

    /// Every coordinate as the `Value` that was packed, in order.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = Value> + '_ {
        (0..self.len()).map(move |i| self.get(i))
    }

    /// The coordinates as owned `Value`s.
    pub fn to_values(&self) -> Vec<Value> {
        self.iter().collect()
    }

    /// The packed `f32` coordinates, when that is how they are stored.
    pub fn as_f32(&self) -> Option<&[f32]> {
        match self {
            VectorData::F32(xs) => Some(xs),
            _ => None,
        }
    }

    /// Bytes held by the coordinate buffer (not counting the `Arc`).
    pub fn heap_bytes(&self) -> usize {
        match self {
            VectorData::F32(xs) => std::mem::size_of_val(&**xs),
            VectorData::F64(xs) => std::mem::size_of_val(&**xs),
            VectorData::I8(xs) => std::mem::size_of_val(&**xs),
            VectorData::I16(xs) => std::mem::size_of_val(&**xs),
            VectorData::I32(xs) => std::mem::size_of_val(&**xs),
            VectorData::I64(xs) => std::mem::size_of_val(&**xs),
            VectorData::Values(xs) => std::mem::size_of_val(&**xs),
        }
    }

    /// The packed buffer as little-endian bytes — the compact tagged
    /// encoding's payload (ADR-XXXZ). `None` for coordinates kept as
    /// `Value`s, which encode element by element.
    pub fn to_le_bytes(&self) -> Option<Vec<u8>> {
        fn le<T, const N: usize>(xs: &[T], bytes: impl Fn(&T) -> [u8; N]) -> Vec<u8> {
            xs.iter().flat_map(bytes).collect()
        }
        Some(match self {
            VectorData::F32(xs) => le(xs, |x| x.to_le_bytes()),
            VectorData::F64(xs) => le(xs, |x| x.to_le_bytes()),
            VectorData::I8(xs) => le(xs, |x| x.to_le_bytes()),
            VectorData::I16(xs) => le(xs, |x| x.to_le_bytes()),
            VectorData::I32(xs) => le(xs, |x| x.to_le_bytes()),
            VectorData::I64(xs) => le(xs, |x| x.to_le_bytes()),
            VectorData::Values(_) => return None,
        })
    }

    /// The buffer [`VectorData::to_le_bytes`] wrote for `coord`, read back
    /// into the same packed variant [`VectorData::pack`] chooses for the
    /// kind. `None` when the byte count is not a whole number of
    /// coordinates.
    pub fn from_le_bytes(coord: VectorCoordKind, bytes: &[u8]) -> Option<Self> {
        fn read<T, const N: usize>(bytes: &[u8], from: impl Fn([u8; N]) -> T) -> Option<Box<[T]>> {
            let (chunks, rest) = bytes.as_chunks::<N>();
            if !rest.is_empty() {
                return None;
            }
            Some(chunks.iter().map(|chunk| from(*chunk)).collect())
        }
        match coord {
            VectorCoordKind::Float32 | VectorCoordKind::Float16 | VectorCoordKind::BFloat16 => {
                read(bytes, f32::from_le_bytes).map(VectorData::F32)
            }
            VectorCoordKind::Float64 => read(bytes, f64::from_le_bytes).map(VectorData::F64),
            VectorCoordKind::Int8 => read(bytes, i8::from_le_bytes).map(VectorData::I8),
            VectorCoordKind::Int16 => read(bytes, i16::from_le_bytes).map(VectorData::I16),
            VectorCoordKind::Int32 => read(bytes, i32::from_le_bytes).map(VectorData::I32),
            VectorCoordKind::Int64 => read(bytes, i64::from_le_bytes).map(VectorData::I64),
        }
    }

    /// The coordinates as stored `Value`s, when they did not pack.
    pub fn as_values(&self) -> Option<&[Value]> {
        match self {
            VectorData::Values(xs) => Some(xs),
            _ => None,
        }
    }

    /// Whether the coordinates are kept element for element (they did not
    /// pack exactly for their kind).
    pub fn is_unpacked(&self) -> bool {
        matches!(self, VectorData::Values(_))
    }
}

/// Whether `coord` is a floating-point kind (its coordinates are `Float`s).
pub fn is_float_kind(coord: VectorCoordKind) -> bool {
    matches!(
        coord,
        VectorCoordKind::Float16
            | VectorCoordKind::BFloat16
            | VectorCoordKind::Float32
            | VectorCoordKind::Float64
    )
}

/// Narrow every coordinate into a buffer; any `None` — an input of the
/// wrong variant or a coordinate that does not narrow exactly — fails the
/// whole vector.
fn collect<S, T>(
    coords: impl Iterator<Item = Option<S>>,
    narrow: impl Fn(S) -> Option<T>,
) -> Option<Box<[T]>> {
    coords.map(|coord| coord.and_then(&narrow)).collect()
}

/// Element-wise `Value` equality — what `Vec<Value>` equality was: `-0.0`
/// equals `0.0`, NaN equals nothing, `Int(1)` is not `Float(1.0)`.
impl PartialEq for VectorData {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().zip(other.iter()).all(|(a, b)| a == b)
    }
}

/// The `Vec<Value>` debug form (`[Float(0.5), Float(1.0)]`), so diagnostics
/// that print a vector read as they did.
impl fmt::Debug for VectorData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn floats(xs: &[f64]) -> Vec<Value> {
        xs.iter().map(|&x| Value::Float(x)).collect()
    }

    #[test]
    fn float32_coordinates_pack_when_f32_exact() {
        let data = VectorData::pack(
            VectorCoordKind::Float32,
            floats(&[0.5, -0.0, 1e-30_f32 as f64]),
        );
        assert!(data.as_f32().is_some());
        assert_eq!(data.to_values(), floats(&[0.5, -0.0, 1e-30_f32 as f64]));
        assert!(
            matches!(data.get(1), Value::Float(f) if f.to_bits() == (-0.0f64).to_bits()),
            "the sign of -0.0 survives packing"
        );
    }

    #[test]
    fn non_exact_or_mixed_coordinates_stay_unpacked() {
        // 0.1 is not an f32 value; a legacy decoder can leave it in a FLOAT32 vector.
        let data = VectorData::pack(VectorCoordKind::Float32, floats(&[0.1]));
        assert!(data.is_unpacked());
        assert_eq!(data.to_values(), floats(&[0.1]));
        let mixed = vec![Value::Int(1), Value::Float(2.5)];
        let data = VectorData::pack(VectorCoordKind::Float64, mixed.clone());
        assert!(data.is_unpacked());
        assert_eq!(data.to_values(), mixed);
        let nan = VectorData::pack(VectorCoordKind::Float64, floats(&[f64::NAN]));
        assert!(
            matches!(nan, VectorData::F64(_)),
            "FLOAT64 stores NaN bit for bit"
        );
        assert!(VectorData::pack(VectorCoordKind::Int8, vec![Value::Int(300)]).is_unpacked());
    }

    #[test]
    fn integer_kinds_pack_at_their_width() {
        let data = VectorData::pack(
            VectorCoordKind::Int8,
            vec![Value::Int(-128), Value::Int(127)],
        );
        assert!(matches!(data, VectorData::I8(_)));
        assert_eq!(data.to_values(), vec![Value::Int(-128), Value::Int(127)]);
        assert_eq!(data.heap_bytes(), 2);
        let wide = VectorData::pack(VectorCoordKind::Int64, vec![Value::Int(i64::MIN)]);
        assert_eq!(wide.get(0), Value::Int(i64::MIN));
    }

    #[test]
    fn equality_and_debug_match_the_value_list_they_replace() {
        let packed = VectorData::pack(VectorCoordKind::Float32, floats(&[0.0, 1.0]));
        let unpacked = VectorData::Values(floats(&[-0.0, 1.0]).into_boxed_slice());
        assert_eq!(packed, unpacked, "-0.0 == 0.0, as Value equality says");
        let nan = VectorData::pack(VectorCoordKind::Float64, floats(&[f64::NAN]));
        assert_ne!(nan, nan.clone(), "NaN equals nothing");
        assert_ne!(
            VectorData::pack(VectorCoordKind::Int64, vec![Value::Int(1)]),
            VectorData::pack(VectorCoordKind::Float64, floats(&[1.0])),
        );
        assert_eq!(format!("{packed:?}"), format!("{:?}", floats(&[0.0, 1.0])));
    }

    /// ADR-XXXZ: a packed vector writes the compact tagged form (`"b"`, the
    /// little-endian buffer in base64); the same coordinates kept as
    /// `Value`s still write the element list (`"v"`). Both — and the
    /// element-list bytes every older store holds — decode to the same
    /// value, packed. Rendering and depth do not depend on the storage.
    #[test]
    fn packed_vectors_encode_compactly_and_every_form_decodes_packed() {
        use std::sync::Arc;
        let cases: Vec<(VectorCoordKind, Vec<Value>)> = vec![
            (
                VectorCoordKind::Float32,
                floats(&[0.5, -0.0, 1.0e-30_f32 as f64, 3.25]),
            ),
            (VectorCoordKind::Float64, floats(&[0.1, -2.5e300])),
            (VectorCoordKind::Float16, floats(&[0.5, -1.0])),
            (VectorCoordKind::BFloat16, floats(&[2.0, -0.0])),
            (
                VectorCoordKind::Int8,
                vec![Value::Int(-128), Value::Int(127)],
            ),
            (
                VectorCoordKind::Int32,
                vec![Value::Int(i64::from(i32::MIN))],
            ),
            (VectorCoordKind::Int64, vec![Value::Int(i64::MAX)]),
        ];
        for (coord, values) in cases {
            let packed = Value::vector(coord, values.clone());
            let Value::Vector { values: data, .. } = &packed else {
                unreachable!("Value::vector builds a vector");
            };
            assert!(!data.is_unpacked(), "{coord:?} packs");
            let unpacked = Value::Vector {
                coord,
                values: Arc::new(VectorData::Values(values.into_boxed_slice())),
            };
            let compact = serde_json::to_value(&packed).unwrap();
            let element_list = serde_json::to_value(&unpacked).unwrap();
            assert!(
                compact.get("b").is_some() && compact.get("v").is_none(),
                "{coord:?}: {compact}"
            );
            assert!(element_list.get("v").is_some(), "{coord:?}: {element_list}");
            assert!(
                compact.to_string().len() < element_list.to_string().len() || data.len() < 2,
                "{coord:?}: the compact form is smaller"
            );
            for encoded in [&compact, &element_list] {
                let decoded = Value::from_json_tagged(encoded).unwrap();
                let Value::Vector { values: data, .. } = &decoded else {
                    unreachable!("a vector decodes as a vector");
                };
                assert!(
                    !data.is_unpacked(),
                    "{coord:?} decodes packed from {encoded}"
                );
                assert_eq!(decoded, packed, "{coord:?} from {encoded}");
            }
            assert_eq!(packed, unpacked);
            assert_eq!(packed.to_cypher_literal(), unpacked.to_cypher_literal());
            assert_eq!(packed.to_display_string(), unpacked.to_display_string());
            assert_eq!(packed.depth(), unpacked.depth(), "{coord:?} depth");
            assert_eq!(
                packed.depth_within(1),
                unpacked.depth_within(1),
                "{coord:?} depth cap"
            );
            // Decoding the tagged bytes packs again.
            let decoded = Value::from_json_tagged(&serde_json::to_value(&packed).unwrap()).unwrap();
            let Value::Vector { values: data, .. } = &decoded else {
                unreachable!("a vector decodes as a vector");
            };
            assert!(!data.is_unpacked(), "{coord:?} decodes packed");
            assert_eq!(decoded, packed);
        }
    }

    /// ADR-XXXZ: a compact payload that is not whole coordinates, or not
    /// base64, is a malformed record — a loud decode error, never a
    /// truncated vector.
    #[test]
    fn malformed_compact_payloads_fail_to_decode() {
        for payload in ["AAAA", "AAAAAAA=", "not base64!"] {
            let encoded = serde_json::json!({"coord": "FLOAT32", "t": "vector", "b": payload});
            let err = Value::from_json_tagged(&encoded).unwrap_err();
            assert!(err.to_string().contains("base64"), "{payload}: {err}");
        }
        // Eight bytes are two FLOAT32 coordinates or one FLOAT64.
        let two = serde_json::json!({"coord": "FLOAT32", "t": "vector", "b": "AAAAPwAAgD8="});
        assert_eq!(
            Value::from_json_tagged(&two).unwrap(),
            Value::vector(VectorCoordKind::Float32, floats(&[0.5, 1.0]))
        );
    }
}
