//! Regression tests for PR-R2 (`#50`) covering `kelly_weights` matrix/result
//! validation and `CovarianceMatrix` serde deserialization validation.

#![cfg(feature = "analytics")]
#![allow(clippy::float_arithmetic)]

use risk_rs::analytics::{AnalyticsError, CovarianceMatrix, kelly_weights, risk_parity_weights};

/// Issue #50 (N-07): `kelly_weights` must validate `CovarianceMatrix` storage
/// and finiteness up front instead of reading `cov.get()` NaNs and returning
/// `Ok(vec![NaN, ...])`.
#[test]
fn issue50_kelly_weights_rejects_malformed_and_non_finite_matrices() {
    let malformed = CovarianceMatrix {
        dim: 2,
        data: vec![1.0],
    };
    assert!(matches!(
        kelly_weights(&[0.05, 0.05], &malformed, 0.5),
        Err(AnalyticsError::InvalidInput(_))
    ));
    assert!(matches!(
        risk_parity_weights(&malformed, 100, 1.0e-8),
        Err(AnalyticsError::InvalidInput(_))
    ));

    let zero_dim = CovarianceMatrix {
        dim: 0,
        data: vec![],
    };
    assert!(matches!(
        kelly_weights(&[], &zero_dim, 0.5),
        Err(AnalyticsError::InvalidInput(_))
    ));
    assert!(matches!(
        risk_parity_weights(&zero_dim, 100, 1.0e-8),
        Err(AnalyticsError::InvalidInput(_))
    ));

    let overflow_dim = CovarianceMatrix {
        dim: usize::MAX,
        data: vec![1.0],
    };
    assert!(matches!(
        kelly_weights(&[0.1], &overflow_dim, 0.5),
        Err(AnalyticsError::InvalidInput(_))
    ));

    let nan_cov = CovarianceMatrix {
        dim: 2,
        data: vec![f64::NAN, 0.0, 0.0, 1.0],
    };
    assert!(matches!(
        kelly_weights(&[0.05, 0.05], &nan_cov, 0.5),
        Err(AnalyticsError::InvalidInput(_))
    ));

    let inf_cov = CovarianceMatrix {
        dim: 2,
        data: vec![f64::INFINITY, 0.0, 0.0, 1.0],
    };
    assert!(matches!(
        kelly_weights(&[0.05, 0.05], &inf_cov, 0.5),
        Err(AnalyticsError::InvalidInput(_))
    ));
}

/// Issue #50 (N-07): `kelly_weights` must verify all computed weights and
/// intermediate pivots are finite, returning `Err(AnalyticsError::NonFiniteResult)`
/// rather than `Ok` containing `Inf` or `NaN`.
#[test]
fn issue50_kelly_weights_rejects_non_finite_output_weights() {
    // Small positive variances pass singularity check (> 1e-14), but huge expected
    // returns overflow the quotient to +/-Inf.
    let small_var_cov = CovarianceMatrix::from_flat(2, vec![1.0e-13, 0.0, 0.0, 1.0e-13]).unwrap();
    assert!(matches!(
        kelly_weights(&[1.0e300, -1.0e300], &small_var_cov, 1.0),
        Err(AnalyticsError::NonFiniteResult(_))
    ));

    // Overflow introduced by scaling by `fraction`.
    let unit_cov = CovarianceMatrix::from_flat(1, vec![1.0]).unwrap();
    assert!(matches!(
        kelly_weights(&[1.0e200], &unit_cov, 1.0e200),
        Err(AnalyticsError::NonFiniteResult(_))
    ));

    // Cancellation / overflow during back-substitution in a 2x2 system.
    let coupled_cov =
        CovarianceMatrix::from_flat(2, vec![1.0e-10, 1.0e-10, 1.0e-10, 2.0e-10]).unwrap();
    assert!(matches!(
        kelly_weights(&[1.0e305, 2.0e305], &coupled_cov, 1.0e10),
        Err(AnalyticsError::NonFiniteResult(_))
    ));

    // Singular matrix still returns NotPositiveDefinite.
    let singular_cov = CovarianceMatrix::from_flat(2, vec![1.0, 1.0, 1.0, 1.0]).unwrap();
    assert!(matches!(
        kelly_weights(&[0.05, 0.05], &singular_cov, 0.5),
        Err(AnalyticsError::NotPositiveDefinite(_))
    ));

    // Well-formed inputs continue to return exact finite weights.
    let valid_cov = CovarianceMatrix::from_flat(2, vec![0.04, 0.0, 0.0, 0.01]).unwrap();
    let weights = kelly_weights(&[0.08, 0.04], &valid_cov, 0.5).unwrap();
    assert!((weights[0] - 1.0).abs() <= 1.0e-12);
    assert!((weights[1] - 2.0).abs() <= 1.0e-12);
}

#[cfg(feature = "serde")]
mod serde_tests {
    use std::fmt;

    use risk_rs::analytics::CovarianceMatrix;
    use serde::de::{self, IntoDeserializer, MapAccess, Visitor};
    use serde::ser::{self, SerializeMap, SerializeSeq, SerializeStruct};
    use serde::{Deserialize, Serialize};

    #[derive(Debug)]
    struct TestSerdeErr(String);

    impl fmt::Display for TestSerdeErr {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(&self.0)
        }
    }

    impl std::error::Error for TestSerdeErr {}

    impl ser::Error for TestSerdeErr {
        fn custom<T: fmt::Display>(msg: T) -> Self {
            Self(msg.to_string())
        }
    }

    impl de::Error for TestSerdeErr {
        fn custom<T: fmt::Display>(msg: T) -> Self {
            Self(msg.to_string())
        }
    }

    struct RawCovDeserializer {
        dim: usize,
        data: Vec<f64>,
    }

    struct RawCovMap {
        dim: usize,
        data: Vec<f64>,
        idx: u8,
    }

    impl<'de> MapAccess<'de> for RawCovMap {
        type Error = TestSerdeErr;

        fn next_key_seed<K>(&mut self, seed: K) -> Result<Option<K::Value>, Self::Error>
        where
            K: de::DeserializeSeed<'de>,
        {
            match self.idx {
                0 => {
                    self.idx = 1;
                    seed.deserialize("dim".into_deserializer()).map(Some)
                }
                1 => {
                    self.idx = 2;
                    seed.deserialize("data".into_deserializer()).map(Some)
                }
                _ => Ok(None),
            }
        }

        fn next_value_seed<V>(&mut self, seed: V) -> Result<V::Value, Self::Error>
        where
            V: de::DeserializeSeed<'de>,
        {
            match self.idx {
                1 => seed.deserialize((self.dim as u64).into_deserializer()),
                2 => {
                    let vec = core::mem::take(&mut self.data);
                    seed.deserialize(vec.into_deserializer())
                }
                _ => Err(de::Error::custom("unexpected map index")),
            }
        }
    }

    impl<'de> de::Deserializer<'de> for RawCovDeserializer {
        type Error = TestSerdeErr;

        fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, Self::Error>
        where
            V: Visitor<'de>,
        {
            visitor.visit_map(RawCovMap {
                dim: self.dim,
                data: self.data,
                idx: 0,
            })
        }

        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
            bytes byte_buf option unit unit_struct newtype_struct seq tuple
            tuple_struct map struct enum identifier ignored_any
        }
    }

    struct CovCaptureSerializer;

    #[derive(Default)]
    struct CapturedCov {
        dim: Option<usize>,
        data: Option<Vec<f64>>,
    }

    struct DataSeqCapture(Vec<f64>);

    impl SerializeSeq for DataSeqCapture {
        type Ok = Vec<f64>;
        type Error = TestSerdeErr;

        fn serialize_element<T>(&mut self, value: &T) -> Result<(), Self::Error>
        where
            T: ?Sized + Serialize,
        {
            let v = value.serialize(F64Serializer)?;
            self.0.push(v);
            Ok(())
        }

        fn end(self) -> Result<Self::Ok, Self::Error> {
            Ok(self.0)
        }
    }

    struct F64Serializer;
    impl ser::Serializer for F64Serializer {
        type Ok = f64;
        type Error = TestSerdeErr;
        type SerializeSeq = ser::Impossible<f64, TestSerdeErr>;
        type SerializeTuple = ser::Impossible<f64, TestSerdeErr>;
        type SerializeTupleStruct = ser::Impossible<f64, TestSerdeErr>;
        type SerializeTupleVariant = ser::Impossible<f64, TestSerdeErr>;
        type SerializeMap = ser::Impossible<f64, TestSerdeErr>;
        type SerializeStruct = ser::Impossible<f64, TestSerdeErr>;
        type SerializeStructVariant = ser::Impossible<f64, TestSerdeErr>;

        fn serialize_bool(self, _: bool) -> Result<f64, Self::Error> {
            Err(ser::Error::custom("expected f64"))
        }
        fn serialize_i8(self, _: i8) -> Result<f64, Self::Error> {
            Err(ser::Error::custom("expected f64"))
        }
        fn serialize_i16(self, _: i16) -> Result<f64, Self::Error> {
            Err(ser::Error::custom("expected f64"))
        }
        fn serialize_i32(self, _: i32) -> Result<f64, Self::Error> {
            Err(ser::Error::custom("expected f64"))
        }
        fn serialize_i64(self, _: i64) -> Result<f64, Self::Error> {
            Err(ser::Error::custom("expected f64"))
        }
        fn serialize_u8(self, _: u8) -> Result<f64, Self::Error> {
            Err(ser::Error::custom("expected f64"))
        }
        fn serialize_u16(self, _: u16) -> Result<f64, Self::Error> {
            Err(ser::Error::custom("expected f64"))
        }
        fn serialize_u32(self, _: u32) -> Result<f64, Self::Error> {
            Err(ser::Error::custom("expected f64"))
        }
        fn serialize_u64(self, _: u64) -> Result<f64, Self::Error> {
            Err(ser::Error::custom("expected f64"))
        }
        fn serialize_f32(self, v: f32) -> Result<f64, Self::Error> {
            Ok(f64::from(v))
        }
        fn serialize_f64(self, v: f64) -> Result<f64, Self::Error> {
            Ok(v)
        }
        fn serialize_char(self, _: char) -> Result<f64, Self::Error> {
            Err(ser::Error::custom("expected f64"))
        }
        fn serialize_str(self, _: &str) -> Result<f64, Self::Error> {
            Err(ser::Error::custom("expected f64"))
        }
        fn serialize_bytes(self, _: &[u8]) -> Result<f64, Self::Error> {
            Err(ser::Error::custom("expected f64"))
        }
        fn serialize_none(self) -> Result<f64, Self::Error> {
            Err(ser::Error::custom("expected f64"))
        }
        fn serialize_some<T: ?Sized + Serialize>(self, _: &T) -> Result<f64, Self::Error> {
            Err(ser::Error::custom("expected f64"))
        }
        fn serialize_unit(self) -> Result<f64, Self::Error> {
            Err(ser::Error::custom("expected f64"))
        }
        fn serialize_unit_struct(self, _: &'static str) -> Result<f64, Self::Error> {
            Err(ser::Error::custom("expected f64"))
        }
        fn serialize_unit_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
        ) -> Result<f64, Self::Error> {
            Err(ser::Error::custom("expected f64"))
        }
        fn serialize_newtype_struct<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            _: &T,
        ) -> Result<f64, Self::Error> {
            Err(ser::Error::custom("expected f64"))
        }
        fn serialize_newtype_variant<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: &T,
        ) -> Result<f64, Self::Error> {
            Err(ser::Error::custom("expected f64"))
        }
        fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, Self::Error> {
            Err(ser::Error::custom("expected f64"))
        }
        fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, Self::Error> {
            Err(ser::Error::custom("expected f64"))
        }
        fn serialize_tuple_struct(
            self,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeTupleStruct, Self::Error> {
            Err(ser::Error::custom("expected f64"))
        }
        fn serialize_tuple_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeTupleVariant, Self::Error> {
            Err(ser::Error::custom("expected f64"))
        }
        fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, Self::Error> {
            Err(ser::Error::custom("expected f64"))
        }
        fn serialize_struct(
            self,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeStruct, Self::Error> {
            Err(ser::Error::custom("expected f64"))
        }
        fn serialize_struct_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeStructVariant, Self::Error> {
            Err(ser::Error::custom("expected f64"))
        }
    }

    enum FieldValue {
        Dim(usize),
        Data(Vec<f64>),
    }

    struct FieldValueSerializer;
    impl ser::Serializer for FieldValueSerializer {
        type Ok = FieldValue;
        type Error = TestSerdeErr;
        type SerializeSeq = DataSeqCaptureWrapper;
        type SerializeTuple = ser::Impossible<FieldValue, TestSerdeErr>;
        type SerializeTupleStruct = ser::Impossible<FieldValue, TestSerdeErr>;
        type SerializeTupleVariant = ser::Impossible<FieldValue, TestSerdeErr>;
        type SerializeMap = ser::Impossible<FieldValue, TestSerdeErr>;
        type SerializeStruct = ser::Impossible<FieldValue, TestSerdeErr>;
        type SerializeStructVariant = ser::Impossible<FieldValue, TestSerdeErr>;

        fn serialize_bool(self, _: bool) -> Result<FieldValue, Self::Error> {
            Err(ser::Error::custom("unexpected field"))
        }
        fn serialize_i8(self, _: i8) -> Result<FieldValue, Self::Error> {
            Err(ser::Error::custom("unexpected field"))
        }
        fn serialize_i16(self, _: i16) -> Result<FieldValue, Self::Error> {
            Err(ser::Error::custom("unexpected field"))
        }
        fn serialize_i32(self, _: i32) -> Result<FieldValue, Self::Error> {
            Err(ser::Error::custom("unexpected field"))
        }
        fn serialize_i64(self, _: i64) -> Result<FieldValue, Self::Error> {
            Err(ser::Error::custom("unexpected field"))
        }
        fn serialize_u8(self, v: u8) -> Result<FieldValue, Self::Error> {
            Ok(FieldValue::Dim(usize::from(v)))
        }
        fn serialize_u16(self, v: u16) -> Result<FieldValue, Self::Error> {
            Ok(FieldValue::Dim(usize::from(v)))
        }
        fn serialize_u32(self, v: u32) -> Result<FieldValue, Self::Error> {
            Ok(FieldValue::Dim(v as usize))
        }
        fn serialize_u64(self, v: u64) -> Result<FieldValue, Self::Error> {
            Ok(FieldValue::Dim(
                usize::try_from(v).map_err(|_| ser::Error::custom("usize overflow"))?,
            ))
        }
        fn serialize_f32(self, _: f32) -> Result<FieldValue, Self::Error> {
            Err(ser::Error::custom("unexpected field"))
        }
        fn serialize_f64(self, _: f64) -> Result<FieldValue, Self::Error> {
            Err(ser::Error::custom("unexpected field"))
        }
        fn serialize_char(self, _: char) -> Result<FieldValue, Self::Error> {
            Err(ser::Error::custom("unexpected field"))
        }
        fn serialize_str(self, _: &str) -> Result<FieldValue, Self::Error> {
            Err(ser::Error::custom("unexpected field"))
        }
        fn serialize_bytes(self, _: &[u8]) -> Result<FieldValue, Self::Error> {
            Err(ser::Error::custom("unexpected field"))
        }
        fn serialize_none(self) -> Result<FieldValue, Self::Error> {
            Err(ser::Error::custom("unexpected field"))
        }
        fn serialize_some<T: ?Sized + Serialize>(self, _: &T) -> Result<FieldValue, Self::Error> {
            Err(ser::Error::custom("unexpected field"))
        }
        fn serialize_unit(self) -> Result<FieldValue, Self::Error> {
            Err(ser::Error::custom("unexpected field"))
        }
        fn serialize_unit_struct(self, _: &'static str) -> Result<FieldValue, Self::Error> {
            Err(ser::Error::custom("unexpected field"))
        }
        fn serialize_unit_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
        ) -> Result<FieldValue, Self::Error> {
            Err(ser::Error::custom("unexpected field"))
        }
        fn serialize_newtype_struct<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            _: &T,
        ) -> Result<FieldValue, Self::Error> {
            Err(ser::Error::custom("unexpected field"))
        }
        fn serialize_newtype_variant<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: &T,
        ) -> Result<FieldValue, Self::Error> {
            Err(ser::Error::custom("unexpected field"))
        }
        fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq, Self::Error> {
            Ok(DataSeqCaptureWrapper(DataSeqCapture(Vec::with_capacity(
                len.unwrap_or(0),
            ))))
        }
        fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, Self::Error> {
            Err(ser::Error::custom("unexpected field"))
        }
        fn serialize_tuple_struct(
            self,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeTupleStruct, Self::Error> {
            Err(ser::Error::custom("unexpected field"))
        }
        fn serialize_tuple_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeTupleVariant, Self::Error> {
            Err(ser::Error::custom("unexpected field"))
        }
        fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, Self::Error> {
            Err(ser::Error::custom("unexpected field"))
        }
        fn serialize_struct(
            self,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeStruct, Self::Error> {
            Err(ser::Error::custom("unexpected field"))
        }
        fn serialize_struct_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeStructVariant, Self::Error> {
            Err(ser::Error::custom("unexpected field"))
        }
    }

    struct DataSeqCaptureWrapper(DataSeqCapture);
    impl SerializeSeq for DataSeqCaptureWrapper {
        type Ok = FieldValue;
        type Error = TestSerdeErr;

        fn serialize_element<T>(&mut self, value: &T) -> Result<(), Self::Error>
        where
            T: ?Sized + Serialize,
        {
            self.0.serialize_element(value)
        }

        fn end(self) -> Result<Self::Ok, Self::Error> {
            Ok(FieldValue::Data(self.0.end()?))
        }
    }

    impl SerializeStruct for CapturedCov {
        type Ok = (usize, Vec<f64>);
        type Error = TestSerdeErr;

        fn serialize_field<T>(&mut self, key: &'static str, value: &T) -> Result<(), Self::Error>
        where
            T: ?Sized + Serialize,
        {
            match (key, value.serialize(FieldValueSerializer)?) {
                ("dim", FieldValue::Dim(d)) => self.dim = Some(d),
                ("data", FieldValue::Data(v)) => self.data = Some(v),
                _ => return Err(ser::Error::custom("unexpected CovarianceMatrix field")),
            }
            Ok(())
        }

        fn end(self) -> Result<Self::Ok, Self::Error> {
            match (self.dim, self.data) {
                (Some(d), Some(v)) => Ok((d, v)),
                _ => Err(ser::Error::custom("missing CovarianceMatrix field")),
            }
        }
    }

    struct UnusedMap;
    impl SerializeMap for UnusedMap {
        type Ok = (usize, Vec<f64>);
        type Error = TestSerdeErr;
        fn serialize_key<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_value<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn end(self) -> Result<Self::Ok, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
    }

    impl ser::Serializer for CovCaptureSerializer {
        type Ok = (usize, Vec<f64>);
        type Error = TestSerdeErr;
        type SerializeSeq = ser::Impossible<Self::Ok, TestSerdeErr>;
        type SerializeTuple = ser::Impossible<Self::Ok, TestSerdeErr>;
        type SerializeTupleStruct = ser::Impossible<Self::Ok, TestSerdeErr>;
        type SerializeTupleVariant = ser::Impossible<Self::Ok, TestSerdeErr>;
        type SerializeMap = UnusedMap;
        type SerializeStruct = CapturedCov;
        type SerializeStructVariant = ser::Impossible<Self::Ok, TestSerdeErr>;

        fn serialize_struct(
            self,
            name: &'static str,
            _len: usize,
        ) -> Result<Self::SerializeStruct, Self::Error> {
            if name != "CovarianceMatrix" {
                return Err(ser::Error::custom("unexpected struct name"));
            }
            Ok(CapturedCov::default())
        }

        fn serialize_bool(self, _: bool) -> Result<Self::Ok, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_i8(self, _: i8) -> Result<Self::Ok, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_i16(self, _: i16) -> Result<Self::Ok, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_i32(self, _: i32) -> Result<Self::Ok, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_i64(self, _: i64) -> Result<Self::Ok, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_u8(self, _: u8) -> Result<Self::Ok, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_u16(self, _: u16) -> Result<Self::Ok, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_u32(self, _: u32) -> Result<Self::Ok, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_u64(self, _: u64) -> Result<Self::Ok, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_f32(self, _: f32) -> Result<Self::Ok, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_f64(self, _: f64) -> Result<Self::Ok, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_char(self, _: char) -> Result<Self::Ok, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_str(self, _: &str) -> Result<Self::Ok, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_bytes(self, _: &[u8]) -> Result<Self::Ok, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_none(self) -> Result<Self::Ok, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_some<T: ?Sized + Serialize>(self, _: &T) -> Result<Self::Ok, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_unit(self) -> Result<Self::Ok, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_unit_struct(self, _: &'static str) -> Result<Self::Ok, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_unit_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
        ) -> Result<Self::Ok, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_newtype_struct<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            _: &T,
        ) -> Result<Self::Ok, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_newtype_variant<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: &T,
        ) -> Result<Self::Ok, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_tuple_struct(
            self,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeTupleStruct, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_tuple_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeTupleVariant, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
        fn serialize_struct_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeStructVariant, Self::Error> {
            Err(ser::Error::custom("expected struct"))
        }
    }

    #[test]
    fn issue50_covariance_matrix_serde_rejects_malformed_and_roundtrips() {
        let valid = CovarianceMatrix::from_flat(2, vec![0.04, 0.01, 0.01, 0.09]).unwrap();
        let (dim, data) = valid.serialize(CovCaptureSerializer).unwrap();
        let roundtripped = CovarianceMatrix::deserialize(RawCovDeserializer { dim, data }).unwrap();
        assert_eq!(roundtripped, valid);

        let malformed_cases = [
            (2_usize, vec![1.0]),
            (0_usize, vec![]),
            (usize::MAX, vec![1.0]),
            (2_usize, vec![f64::NAN, 0.0, 0.0, 1.0]),
            (2_usize, vec![1.0, f64::INFINITY, f64::INFINITY, 1.0]),
            (2_usize, vec![-1.0, 0.0, 0.0, 1.0]),
            (2_usize, vec![1.0, 0.5, 0.0, 1.0]),
        ];
        for (bad_dim, bad_data) in malformed_cases {
            let res = CovarianceMatrix::deserialize(RawCovDeserializer {
                dim: bad_dim,
                data: bad_data,
            });
            assert!(
                res.is_err(),
                "expected deserialization failure for dim={bad_dim}"
            );
        }
    }
}
