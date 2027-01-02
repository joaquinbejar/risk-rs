//! Regression tests for Round-10 `HierarchicalGate` positional serde & `SlotMap` determinism:
//! - #99 (`R6-03` / `R6P-03`): `HierarchicalGate::config_epoch` uses `#[serde(skip)]` and `Wire`
//!   matches the exact 13 serialized fields so positional binary formats (bincode/postcard-style)
//!   neither hit EOF nor consume 8 bytes from subsequent fields; `Deserialize` also recomputes
//!   `configured_tiers` and `aggregate_tiers` from decoded tables so tampered wire masks cannot
//!   disable kill-switch or limit enforcement.
//! - #99 (`N6-01`): `SlotMap::serialize` sorts entries deterministically by key so bucket capacity
//!   (`with_sparse_capacities` vs `new`), insertion order (ascending vs descending), and slab
//!   free-list reuse produce byte-identical JSON and positional binary snapshots.

#![cfg(feature = "serde")]

use std::fmt;
use std::time::Instant;

use risk_rs::{
    AccountId, HierarchicalGate, InstrumentId, InstrumentKind, KillSwitchMode, NewOrderInput,
    OtrConfig, RejectReason, RiskContext, RiskError, RiskVerdict, ScopeAggregateThresholds,
    ScopeKey, ScopeLimits, ScopeOrderLedger, Side, StrategyId, TimestampNs, UnderlyingId, VenueId,
    traits::ScopeExposureView,
};
use serde::de::{self, IntoDeserializer, MapAccess, SeqAccess, Visitor};
use serde::ser::{
    self, SerializeMap, SerializeSeq, SerializeStruct, SerializeTuple, SerializeTupleStruct,
    SerializeTupleVariant,
};
use serde::{Deserialize, Serialize};

#[derive(Debug)]
struct SerErr(String);

impl fmt::Display for SerErr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SerErr {}

impl ser::Error for SerErr {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self(msg.to_string())
    }
}

impl de::Error for SerErr {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self(msg.to_string())
    }
}

// ============================================================================
// Compact positional binary serializer / deserializer (bincode-style LE)
// ============================================================================

struct BinSer {
    out: Vec<u8>,
}

impl BinSer {
    fn to_bytes<T: Serialize>(value: &T) -> Result<Vec<u8>, SerErr> {
        let mut ser = Self { out: Vec::new() };
        value.serialize(&mut ser)?;
        Ok(ser.out)
    }
}

struct BinSeqSer<'a> {
    ser: &'a mut BinSer,
}

impl SerializeSeq for BinSeqSer<'_> {
    type Ok = ();
    type Error = SerErr;

    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), SerErr> {
        value.serialize(&mut *self.ser)
    }

    fn end(self) -> Result<(), SerErr> {
        Ok(())
    }
}

impl SerializeTuple for BinSeqSer<'_> {
    type Ok = ();
    type Error = SerErr;

    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), SerErr> {
        value.serialize(&mut *self.ser)
    }

    fn end(self) -> Result<(), SerErr> {
        Ok(())
    }
}

impl SerializeTupleStruct for BinSeqSer<'_> {
    type Ok = ();
    type Error = SerErr;

    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), SerErr> {
        value.serialize(&mut *self.ser)
    }

    fn end(self) -> Result<(), SerErr> {
        Ok(())
    }
}

impl SerializeTupleVariant for BinSeqSer<'_> {
    type Ok = ();
    type Error = SerErr;

    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), SerErr> {
        value.serialize(&mut *self.ser)
    }

    fn end(self) -> Result<(), SerErr> {
        Ok(())
    }
}

impl SerializeStruct for BinSeqSer<'_> {
    type Ok = ();
    type Error = SerErr;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        _key: &'static str,
        value: &T,
    ) -> Result<(), SerErr> {
        value.serialize(&mut *self.ser)
    }

    fn end(self) -> Result<(), SerErr> {
        Ok(())
    }
}

struct BinUnsupported;

impl SerializeMap for BinUnsupported {
    type Ok = ();
    type Error = SerErr;

    fn serialize_key<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), SerErr> {
        Err(SerErr("positional binary map unsupported".into()))
    }

    fn serialize_value<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), SerErr> {
        Err(SerErr("positional binary map unsupported".into()))
    }

    fn end(self) -> Result<(), SerErr> {
        Err(SerErr("positional binary map unsupported".into()))
    }
}

impl ser::SerializeStructVariant for BinUnsupported {
    type Ok = ();
    type Error = SerErr;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        _: &'static str,
        _: &T,
    ) -> Result<(), SerErr> {
        Err(SerErr(
            "positional binary struct variant unsupported".into(),
        ))
    }

    fn end(self) -> Result<(), SerErr> {
        Err(SerErr(
            "positional binary struct variant unsupported".into(),
        ))
    }
}

impl<'a> ser::Serializer for &'a mut BinSer {
    type Ok = ();
    type Error = SerErr;
    type SerializeSeq = BinSeqSer<'a>;
    type SerializeTuple = BinSeqSer<'a>;
    type SerializeTupleStruct = BinSeqSer<'a>;
    type SerializeTupleVariant = BinSeqSer<'a>;
    type SerializeMap = BinUnsupported;
    type SerializeStruct = BinSeqSer<'a>;
    type SerializeStructVariant = BinUnsupported;

    fn serialize_bool(self, v: bool) -> Result<(), SerErr> {
        self.out.push(u8::from(v));
        Ok(())
    }

    fn serialize_i8(self, v: i8) -> Result<(), SerErr> {
        self.out.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_i16(self, v: i16) -> Result<(), SerErr> {
        self.out.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_i32(self, v: i32) -> Result<(), SerErr> {
        self.out.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_i64(self, v: i64) -> Result<(), SerErr> {
        self.out.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_i128(self, v: i128) -> Result<(), SerErr> {
        self.out.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_u8(self, v: u8) -> Result<(), SerErr> {
        self.out.push(v);
        Ok(())
    }

    fn serialize_u16(self, v: u16) -> Result<(), SerErr> {
        self.out.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_u32(self, v: u32) -> Result<(), SerErr> {
        self.out.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_u64(self, v: u64) -> Result<(), SerErr> {
        self.out.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_u128(self, v: u128) -> Result<(), SerErr> {
        self.out.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_f32(self, _: f32) -> Result<(), SerErr> {
        Err(SerErr("f32 unsupported".into()))
    }

    fn serialize_f64(self, _: f64) -> Result<(), SerErr> {
        Err(SerErr("f64 unsupported".into()))
    }

    fn serialize_char(self, _: char) -> Result<(), SerErr> {
        Err(SerErr("char unsupported".into()))
    }

    fn serialize_str(self, s: &str) -> Result<(), SerErr> {
        self.serialize_bytes(s.as_bytes())
    }

    fn serialize_bytes(self, v: &[u8]) -> Result<(), SerErr> {
        self.serialize_u64(v.len() as u64)?;
        self.out.extend_from_slice(v);
        Ok(())
    }

    fn serialize_none(self) -> Result<(), SerErr> {
        self.out.push(0);
        Ok(())
    }

    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<(), SerErr> {
        self.out.push(1);
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<(), SerErr> {
        Ok(())
    }

    fn serialize_unit_struct(self, _: &'static str) -> Result<(), SerErr> {
        Ok(())
    }

    fn serialize_unit_variant(
        self,
        _: &'static str,
        variant_index: u32,
        _: &'static str,
    ) -> Result<(), SerErr> {
        self.serialize_u32(variant_index)
    }

    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<(), SerErr> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        variant_index: u32,
        _: &'static str,
        value: &T,
    ) -> Result<(), SerErr> {
        self.serialize_u32(variant_index)?;
        value.serialize(self)
    }

    fn serialize_seq(self, len: Option<usize>) -> Result<BinSeqSer<'a>, SerErr> {
        let len = len.ok_or_else(|| SerErr("unsized seq unsupported".into()))?;
        self.serialize_u64(len as u64)?;
        Ok(BinSeqSer { ser: self })
    }

    fn serialize_tuple(self, _: usize) -> Result<BinSeqSer<'a>, SerErr> {
        Ok(BinSeqSer { ser: self })
    }

    fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<BinSeqSer<'a>, SerErr> {
        Ok(BinSeqSer { ser: self })
    }

    fn serialize_tuple_variant(
        self,
        _: &'static str,
        variant_index: u32,
        _: &'static str,
        _: usize,
    ) -> Result<BinSeqSer<'a>, SerErr> {
        self.serialize_u32(variant_index)?;
        Ok(BinSeqSer { ser: self })
    }

    fn serialize_map(self, _: Option<usize>) -> Result<BinUnsupported, SerErr> {
        Err(SerErr("map unsupported".into()))
    }

    fn serialize_struct(self, _: &'static str, _: usize) -> Result<BinSeqSer<'a>, SerErr> {
        Ok(BinSeqSer { ser: self })
    }

    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<BinUnsupported, SerErr> {
        Err(SerErr("struct variant unsupported".into()))
    }
}

struct BinDe<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> BinDe<'a> {
    fn from_bytes<T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, SerErr> {
        let mut de = Self { bytes, pos: 0 };
        let value = T::deserialize(&mut de)?;
        if de.pos != de.bytes.len() {
            return Err(SerErr(format!(
                "trailing bytes: consumed {}, total {}",
                de.pos,
                de.bytes.len()
            )));
        }
        Ok(value)
    }

    fn read_exact<const N: usize>(&mut self) -> Result<[u8; N], SerErr> {
        if self.pos + N > self.bytes.len() {
            return Err(SerErr(format!(
                "unexpected EOF at offset {} (needed {N} bytes, remaining {})",
                self.pos,
                self.bytes.len() - self.pos
            )));
        }
        let mut buf = [0_u8; N];
        buf.copy_from_slice(&self.bytes[self.pos..self.pos + N]);
        self.pos += N;
        Ok(buf)
    }
}

struct BinFixedSeqDe<'a, 'b> {
    de: &'a mut BinDe<'b>,
    remaining: usize,
}

impl<'de> SeqAccess<'de> for BinFixedSeqDe<'_, 'de> {
    type Error = SerErr;

    fn next_element_seed<T: de::DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, SerErr> {
        if self.remaining == 0 {
            return Ok(None);
        }
        self.remaining -= 1;
        seed.deserialize(&mut *self.de).map(Some)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.remaining)
    }
}

struct BinEnumDe<'a, 'b> {
    de: &'a mut BinDe<'b>,
    variant_index: u32,
}

impl<'de> de::VariantAccess<'de> for BinEnumDe<'_, 'de> {
    type Error = SerErr;

    fn unit_variant(self) -> Result<(), SerErr> {
        Ok(())
    }

    fn newtype_variant_seed<T: de::DeserializeSeed<'de>>(
        self,
        seed: T,
    ) -> Result<T::Value, SerErr> {
        seed.deserialize(self.de)
    }

    fn tuple_variant<V: Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value, SerErr> {
        visitor.visit_seq(BinFixedSeqDe {
            de: self.de,
            remaining: len,
        })
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _: &'static [&'static str],
        _: V,
    ) -> Result<V::Value, SerErr> {
        Err(SerErr("struct variant unsupported".into()))
    }
}

impl<'de> de::EnumAccess<'de> for BinEnumDe<'_, 'de> {
    type Error = SerErr;
    type Variant = Self;

    fn variant_seed<V: de::DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self), SerErr> {
        let val = seed.deserialize(self.variant_index.into_deserializer())?;
        Ok((val, self))
    }
}

impl<'de> de::Deserializer<'de> for &mut BinDe<'de> {
    type Error = SerErr;

    fn deserialize_any<V: Visitor<'de>>(self, _: V) -> Result<V::Value, SerErr> {
        Err(SerErr("positional binary is not self-describing".into()))
    }

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
        let [b] = self.read_exact::<1>()?;
        match b {
            0 => visitor.visit_bool(false),
            1 => visitor.visit_bool(true),
            _ => Err(SerErr(format!("invalid bool tag {b}"))),
        }
    }

    fn deserialize_i8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
        visitor.visit_i8(i8::from_le_bytes(self.read_exact::<1>()?))
    }

    fn deserialize_i16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
        visitor.visit_i16(i16::from_le_bytes(self.read_exact::<2>()?))
    }

    fn deserialize_i32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
        visitor.visit_i32(i32::from_le_bytes(self.read_exact::<4>()?))
    }

    fn deserialize_i64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
        visitor.visit_i64(i64::from_le_bytes(self.read_exact::<8>()?))
    }

    fn deserialize_i128<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
        visitor.visit_i128(i128::from_le_bytes(self.read_exact::<16>()?))
    }

    fn deserialize_u8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
        visitor.visit_u8(u8::from_le_bytes(self.read_exact::<1>()?))
    }

    fn deserialize_u16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
        visitor.visit_u16(u16::from_le_bytes(self.read_exact::<2>()?))
    }

    fn deserialize_u32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
        visitor.visit_u32(u32::from_le_bytes(self.read_exact::<4>()?))
    }

    fn deserialize_u64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
        visitor.visit_u64(u64::from_le_bytes(self.read_exact::<8>()?))
    }

    fn deserialize_u128<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
        visitor.visit_u128(u128::from_le_bytes(self.read_exact::<16>()?))
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
        let [tag] = self.read_exact::<1>()?;
        match tag {
            0 => visitor.visit_none(),
            1 => visitor.visit_some(self),
            _ => Err(SerErr(format!("invalid Option tag {tag}"))),
        }
    }

    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
        visitor.visit_unit()
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value, SerErr> {
        visitor.visit_unit()
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value, SerErr> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
        let len_u64 = u64::from_le_bytes(self.read_exact::<8>()?);
        let len = usize::try_from(len_u64).map_err(|_| SerErr("seq len overflow".into()))?;
        visitor.visit_seq(BinFixedSeqDe {
            de: self,
            remaining: len,
        })
    }

    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, SerErr> {
        visitor.visit_seq(BinFixedSeqDe {
            de: self,
            remaining: len,
        })
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, SerErr> {
        visitor.visit_seq(BinFixedSeqDe {
            de: self,
            remaining: len,
        })
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, SerErr> {
        visitor.visit_seq(BinFixedSeqDe {
            de: self,
            remaining: fields.len(),
        })
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, SerErr> {
        let variant_index = u32::from_le_bytes(self.read_exact::<4>()?);
        visitor.visit_enum(BinEnumDe {
            de: self,
            variant_index,
        })
    }

    serde::forward_to_deserialize_any! {
        f32 f64 char str string bytes byte_buf map identifier ignored_any
    }
}

/// Bytes of the empty `market_states` table that follows the tier masks: a `u64` length.
const EMPTY_MARKET_STATES_LEN: usize = 8;

fn serialize_bin<T: Serialize>(value: &T) -> Vec<u8> {
    BinSer::to_bytes(value).expect("positional binary serialization must succeed")
}

fn deserialize_bin<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, SerErr> {
    BinDe::from_bytes(bytes)
}

// ============================================================================
// Compact canonical JSON serializer / deserializer
// ============================================================================

struct JsonBytesSer {
    out: Vec<u8>,
}

impl JsonBytesSer {
    fn to_bytes<T: Serialize>(value: &T) -> Result<Vec<u8>, SerErr> {
        let mut ser = Self { out: Vec::new() };
        value.serialize(&mut ser)?;
        Ok(ser.out)
    }

    fn push_str_escaped(&mut self, s: &str) {
        self.out.push(b'"');
        for b in s.bytes() {
            match b {
                b'"' => self.out.extend_from_slice(b"\\\""),
                b'\\' => self.out.extend_from_slice(b"\\\\"),
                b'\n' => self.out.extend_from_slice(b"\\n"),
                b'\r' => self.out.extend_from_slice(b"\\r"),
                b'\t' => self.out.extend_from_slice(b"\\t"),
                _ => self.out.push(b),
            }
        }
        self.out.push(b'"');
    }
}

struct JsonSeqSer<'a> {
    ser: &'a mut JsonBytesSer,
    first: bool,
}

impl SerializeSeq for JsonSeqSer<'_> {
    type Ok = ();
    type Error = SerErr;

    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), SerErr> {
        if !self.first {
            self.ser.out.push(b',');
        }
        self.first = false;
        value.serialize(&mut *self.ser)
    }

    fn end(self) -> Result<(), SerErr> {
        self.ser.out.push(b']');
        Ok(())
    }
}

impl SerializeTuple for JsonSeqSer<'_> {
    type Ok = ();
    type Error = SerErr;

    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), SerErr> {
        SerializeSeq::serialize_element(self, value)
    }

    fn end(self) -> Result<(), SerErr> {
        SerializeSeq::end(self)
    }
}

impl SerializeTupleStruct for JsonSeqSer<'_> {
    type Ok = ();
    type Error = SerErr;

    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), SerErr> {
        SerializeSeq::serialize_element(self, value)
    }

    fn end(self) -> Result<(), SerErr> {
        SerializeSeq::end(self)
    }
}

struct JsonMapSer<'a> {
    ser: &'a mut JsonBytesSer,
    first: bool,
}

impl SerializeStruct for JsonMapSer<'_> {
    type Ok = ();
    type Error = SerErr;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), SerErr> {
        if !self.first {
            self.ser.out.push(b',');
        }
        self.first = false;
        self.ser.push_str_escaped(key);
        self.ser.out.push(b':');
        value.serialize(&mut *self.ser)
    }

    fn end(self) -> Result<(), SerErr> {
        self.ser.out.push(b'}');
        Ok(())
    }
}

impl SerializeMap for JsonMapSer<'_> {
    type Ok = ();
    type Error = SerErr;

    fn serialize_key<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), SerErr> {
        Err(SerErr("generic map unsupported".into()))
    }

    fn serialize_value<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), SerErr> {
        Err(SerErr("generic map unsupported".into()))
    }

    fn end(self) -> Result<(), SerErr> {
        Err(SerErr("generic map unsupported".into()))
    }
}

struct JsonUnsupportedVariant;

impl SerializeTupleVariant for JsonUnsupportedVariant {
    type Ok = ();
    type Error = SerErr;

    fn serialize_field<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), SerErr> {
        Err(SerErr("tuple variant unsupported".into()))
    }

    fn end(self) -> Result<(), SerErr> {
        Err(SerErr("tuple variant unsupported".into()))
    }
}

impl ser::SerializeStructVariant for JsonUnsupportedVariant {
    type Ok = ();
    type Error = SerErr;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        _: &'static str,
        _: &T,
    ) -> Result<(), SerErr> {
        Err(SerErr("struct variant unsupported".into()))
    }

    fn end(self) -> Result<(), SerErr> {
        Err(SerErr("struct variant unsupported".into()))
    }
}

impl<'a> ser::Serializer for &'a mut JsonBytesSer {
    type Ok = ();
    type Error = SerErr;
    type SerializeSeq = JsonSeqSer<'a>;
    type SerializeTuple = JsonSeqSer<'a>;
    type SerializeTupleStruct = JsonSeqSer<'a>;
    type SerializeTupleVariant = JsonUnsupportedVariant;
    type SerializeMap = JsonMapSer<'a>;
    type SerializeStruct = JsonMapSer<'a>;
    type SerializeStructVariant = JsonUnsupportedVariant;

    fn serialize_bool(self, v: bool) -> Result<(), SerErr> {
        self.out
            .extend_from_slice(if v { b"true" } else { b"false" });
        Ok(())
    }

    fn serialize_i8(self, v: i8) -> Result<(), SerErr> {
        self.out.extend_from_slice(v.to_string().as_bytes());
        Ok(())
    }

    fn serialize_i16(self, v: i16) -> Result<(), SerErr> {
        self.out.extend_from_slice(v.to_string().as_bytes());
        Ok(())
    }

    fn serialize_i32(self, v: i32) -> Result<(), SerErr> {
        self.out.extend_from_slice(v.to_string().as_bytes());
        Ok(())
    }

    fn serialize_i64(self, v: i64) -> Result<(), SerErr> {
        self.out.extend_from_slice(v.to_string().as_bytes());
        Ok(())
    }

    fn serialize_i128(self, v: i128) -> Result<(), SerErr> {
        self.out.extend_from_slice(v.to_string().as_bytes());
        Ok(())
    }

    fn serialize_u8(self, v: u8) -> Result<(), SerErr> {
        self.out.extend_from_slice(v.to_string().as_bytes());
        Ok(())
    }

    fn serialize_u16(self, v: u16) -> Result<(), SerErr> {
        self.out.extend_from_slice(v.to_string().as_bytes());
        Ok(())
    }

    fn serialize_u32(self, v: u32) -> Result<(), SerErr> {
        self.out.extend_from_slice(v.to_string().as_bytes());
        Ok(())
    }

    fn serialize_u64(self, v: u64) -> Result<(), SerErr> {
        self.out.extend_from_slice(v.to_string().as_bytes());
        Ok(())
    }

    fn serialize_u128(self, v: u128) -> Result<(), SerErr> {
        self.out.extend_from_slice(v.to_string().as_bytes());
        Ok(())
    }

    fn serialize_f32(self, _: f32) -> Result<(), SerErr> {
        Err(SerErr("f32 unsupported".into()))
    }

    fn serialize_f64(self, _: f64) -> Result<(), SerErr> {
        Err(SerErr("f64 unsupported".into()))
    }

    fn serialize_char(self, c: char) -> Result<(), SerErr> {
        let mut buf = [0_u8; 4];
        self.push_str_escaped(c.encode_utf8(&mut buf));
        Ok(())
    }

    fn serialize_str(self, v: &str) -> Result<(), SerErr> {
        self.push_str_escaped(v);
        Ok(())
    }

    fn serialize_bytes(self, _: &[u8]) -> Result<(), SerErr> {
        Err(SerErr("bytes unsupported".into()))
    }

    fn serialize_none(self) -> Result<(), SerErr> {
        self.out.extend_from_slice(b"null");
        Ok(())
    }

    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<(), SerErr> {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<(), SerErr> {
        self.out.extend_from_slice(b"null");
        Ok(())
    }

    fn serialize_unit_struct(self, _: &'static str) -> Result<(), SerErr> {
        self.out.extend_from_slice(b"null");
        Ok(())
    }

    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
    ) -> Result<(), SerErr> {
        self.push_str_escaped(variant);
        Ok(())
    }

    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<(), SerErr> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<(), SerErr> {
        self.out.push(b'{');
        self.push_str_escaped(variant);
        self.out.push(b':');
        value.serialize(&mut *self)?;
        self.out.push(b'}');
        Ok(())
    }

    fn serialize_seq(self, _: Option<usize>) -> Result<JsonSeqSer<'a>, SerErr> {
        self.out.push(b'[');
        Ok(JsonSeqSer {
            ser: self,
            first: true,
        })
    }

    fn serialize_tuple(self, _: usize) -> Result<JsonSeqSer<'a>, SerErr> {
        self.out.push(b'[');
        Ok(JsonSeqSer {
            ser: self,
            first: true,
        })
    }

    fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<JsonSeqSer<'a>, SerErr> {
        self.out.push(b'[');
        Ok(JsonSeqSer {
            ser: self,
            first: true,
        })
    }

    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<JsonUnsupportedVariant, SerErr> {
        Err(SerErr("tuple variant unsupported".into()))
    }

    fn serialize_map(self, _: Option<usize>) -> Result<JsonMapSer<'a>, SerErr> {
        self.out.push(b'{');
        Ok(JsonMapSer {
            ser: self,
            first: true,
        })
    }

    fn serialize_struct(self, _: &'static str, _: usize) -> Result<JsonMapSer<'a>, SerErr> {
        self.out.push(b'{');
        Ok(JsonMapSer {
            ser: self,
            first: true,
        })
    }

    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<JsonUnsupportedVariant, SerErr> {
        Err(SerErr("struct variant unsupported".into()))
    }
}

#[derive(Debug)]
enum JsonVal {
    Null,
    Bool(bool),
    Int(String),
    Str(String),
    Array(Vec<JsonVal>),
    Object(Vec<(String, JsonVal)>),
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn parse(bytes: &'a [u8]) -> Result<JsonVal, SerErr> {
        let mut p = Self { bytes, pos: 0 };
        let val = p.parse_value()?;
        p.skip_ws();
        if p.pos != p.bytes.len() {
            return Err(SerErr("trailing JSON bytes".into()));
        }
        Ok(val)
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn expect_byte(&mut self, expected: u8) -> Result<(), SerErr> {
        match self.peek() {
            Some(b) if b == expected => {
                self.pos += 1;
                Ok(())
            }
            other => Err(SerErr(format!(
                "expected byte {:?}, found {other:?} at {}",
                expected as char, self.pos
            ))),
        }
    }

    fn parse_value(&mut self) -> Result<JsonVal, SerErr> {
        match self.peek() {
            Some(b'n') if self.bytes[self.pos..].starts_with(b"null") => {
                self.pos += 4;
                Ok(JsonVal::Null)
            }
            Some(b't') if self.bytes[self.pos..].starts_with(b"true") => {
                self.pos += 4;
                Ok(JsonVal::Bool(true))
            }
            Some(b'f') if self.bytes[self.pos..].starts_with(b"false") => {
                self.pos += 5;
                Ok(JsonVal::Bool(false))
            }
            Some(b'"') => Ok(JsonVal::Str(self.parse_string()?)),
            Some(b'[') => self.parse_array(),
            Some(b'{') => self.parse_object(),
            Some(b'-') | Some(b'0'..=b'9') => self.parse_int(),
            other => Err(SerErr(format!("unexpected token {other:?}"))),
        }
    }

    fn parse_string(&mut self) -> Result<String, SerErr> {
        self.expect_byte(b'"')?;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let esc = self
                        .bytes
                        .get(self.pos)
                        .copied()
                        .ok_or_else(|| SerErr("unterminated escape".into()))?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        _ => return Err(SerErr("unsupported escape".into())),
                    }
                }
                _ => out.push(b as char),
            }
        }
        Err(SerErr("unterminated string".into()))
    }

    fn parse_int(&mut self) -> Result<JsonVal, SerErr> {
        let start = self.pos;
        if self.bytes[self.pos] == b'-' {
            self.pos += 1;
        }
        let digit_start = self.pos;
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        if self.pos == digit_start {
            return Err(SerErr("invalid integer".into()));
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| SerErr("invalid utf8".into()))?;
        Ok(JsonVal::Int(s.to_owned()))
    }

    fn parse_array(&mut self) -> Result<JsonVal, SerErr> {
        self.expect_byte(b'[')?;
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonVal::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonVal::Array(items));
                }
                _ => return Err(SerErr("expected ',' or ']'".into())),
            }
        }
    }

    fn parse_object(&mut self) -> Result<JsonVal, SerErr> {
        self.expect_byte(b'{')?;
        let mut entries = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonVal::Object(entries));
        }
        loop {
            let key = self.parse_string()?;
            self.expect_byte(b':')?;
            let val = self.parse_value()?;
            entries.push((key, val));
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonVal::Object(entries));
                }
                _ => return Err(SerErr("expected ',' or '}'".into())),
            }
        }
    }
}

struct JsonValDe(JsonVal);
struct JsonSeqDe(std::vec::IntoIter<JsonVal>);
struct JsonMapDe {
    iter: std::vec::IntoIter<(String, JsonVal)>,
    pending_val: Option<JsonVal>,
}
struct JsonEnumDe(String);

impl<'de> SeqAccess<'de> for JsonSeqDe {
    type Error = SerErr;

    fn next_element_seed<T: de::DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, SerErr> {
        match self.0.next() {
            Some(v) => seed.deserialize(JsonValDe(v)).map(Some),
            None => Ok(None),
        }
    }
}

impl<'de> MapAccess<'de> for JsonMapDe {
    type Error = SerErr;

    fn next_key_seed<K: de::DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, SerErr> {
        match self.iter.next() {
            Some((k, v)) => {
                self.pending_val = Some(v);
                seed.deserialize(k.into_deserializer()).map(Some)
            }
            None => Ok(None),
        }
    }

    fn next_value_seed<V: de::DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, SerErr> {
        let v = self
            .pending_val
            .take()
            .ok_or_else(|| SerErr("missing map value".into()))?;
        seed.deserialize(JsonValDe(v))
    }
}

impl<'de> de::VariantAccess<'de> for JsonEnumDe {
    type Error = SerErr;

    fn unit_variant(self) -> Result<(), SerErr> {
        Ok(())
    }

    fn newtype_variant_seed<T: de::DeserializeSeed<'de>>(self, _: T) -> Result<T::Value, SerErr> {
        Err(SerErr("newtype variant unsupported".into()))
    }

    fn tuple_variant<V: Visitor<'de>>(self, _: usize, _: V) -> Result<V::Value, SerErr> {
        Err(SerErr("tuple variant unsupported".into()))
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _: &'static [&'static str],
        _: V,
    ) -> Result<V::Value, SerErr> {
        Err(SerErr("struct variant unsupported".into()))
    }
}

impl<'de> de::EnumAccess<'de> for JsonEnumDe {
    type Error = SerErr;
    type Variant = Self;

    fn variant_seed<V: de::DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self), SerErr> {
        let v = seed.deserialize(self.0.clone().into_deserializer())?;
        Ok((v, self))
    }
}

impl<'de> de::Deserializer<'de> for JsonValDe {
    type Error = SerErr;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
        match self.0 {
            JsonVal::Null => visitor.visit_unit(),
            JsonVal::Bool(b) => visitor.visit_bool(b),
            JsonVal::Int(s) => {
                if let Ok(u) = s.parse::<u64>() {
                    visitor.visit_u64(u)
                } else if let Ok(u) = s.parse::<u128>() {
                    visitor.visit_u128(u)
                } else if let Ok(i) = s.parse::<i128>() {
                    visitor.visit_i128(i)
                } else {
                    Err(SerErr(format!("invalid integer {s}")))
                }
            }
            JsonVal::Str(s) => visitor.visit_string(s),
            JsonVal::Array(items) => visitor.visit_seq(JsonSeqDe(items.into_iter())),
            JsonVal::Object(entries) => visitor.visit_map(JsonMapDe {
                iter: entries.into_iter(),
                pending_val: None,
            }),
        }
    }

    fn deserialize_i8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
        match self.0 {
            JsonVal::Int(s) => visitor.visit_i8(s.parse().map_err(|_| SerErr("bad i8".into()))?),
            _ => Err(SerErr("expected i8".into())),
        }
    }

    fn deserialize_i16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
        match self.0 {
            JsonVal::Int(s) => visitor.visit_i16(s.parse().map_err(|_| SerErr("bad i16".into()))?),
            _ => Err(SerErr("expected i16".into())),
        }
    }

    fn deserialize_i32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
        match self.0 {
            JsonVal::Int(s) => visitor.visit_i32(s.parse().map_err(|_| SerErr("bad i32".into()))?),
            _ => Err(SerErr("expected i32".into())),
        }
    }

    fn deserialize_i64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
        match self.0 {
            JsonVal::Int(s) => visitor.visit_i64(s.parse().map_err(|_| SerErr("bad i64".into()))?),
            _ => Err(SerErr("expected i64".into())),
        }
    }

    fn deserialize_i128<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
        match self.0 {
            JsonVal::Int(s) => {
                visitor.visit_i128(s.parse().map_err(|_| SerErr("bad i128".into()))?)
            }
            _ => Err(SerErr("expected i128".into())),
        }
    }

    fn deserialize_u8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
        match self.0 {
            JsonVal::Int(s) => visitor.visit_u8(s.parse().map_err(|_| SerErr("bad u8".into()))?),
            _ => Err(SerErr("expected u8".into())),
        }
    }

    fn deserialize_u16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
        match self.0 {
            JsonVal::Int(s) => visitor.visit_u16(s.parse().map_err(|_| SerErr("bad u16".into()))?),
            _ => Err(SerErr("expected u16".into())),
        }
    }

    fn deserialize_u32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
        match self.0 {
            JsonVal::Int(s) => visitor.visit_u32(s.parse().map_err(|_| SerErr("bad u32".into()))?),
            _ => Err(SerErr("expected u32".into())),
        }
    }

    fn deserialize_u64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
        match self.0 {
            JsonVal::Int(s) => visitor.visit_u64(s.parse().map_err(|_| SerErr("bad u64".into()))?),
            _ => Err(SerErr("expected u64".into())),
        }
    }

    fn deserialize_u128<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
        match self.0 {
            JsonVal::Int(s) => {
                visitor.visit_u128(s.parse().map_err(|_| SerErr("bad u128".into()))?)
            }
            _ => Err(SerErr("expected u128".into())),
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
        match self.0 {
            JsonVal::Null => visitor.visit_none(),
            other => visitor.visit_some(JsonValDe(other)),
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value, SerErr> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, SerErr> {
        match self.0 {
            JsonVal::Str(name) => visitor.visit_enum(JsonEnumDe(name)),
            _ => Err(SerErr("expected enum variant string".into())),
        }
    }

    serde::forward_to_deserialize_any! {
        bool f32 f64 char str string bytes byte_buf unit unit_struct
        seq tuple tuple_struct map struct identifier ignored_any
    }
}

fn serialize_json<T: Serialize>(value: &T) -> Vec<u8> {
    JsonBytesSer::to_bytes(value).expect("canonical JSON serialization must succeed")
}

fn deserialize_json<'de, T: Deserialize<'de>>(bytes: &[u8]) -> Result<T, SerErr> {
    let parsed = JsonParser::parse(bytes)?;
    T::deserialize(JsonValDe(parsed))
}

// ============================================================================
// Test helpers
// ============================================================================

struct NoopScopeView;

impl ScopeExposureView for NoopScopeView {
    fn scope_position_lots(&self, _: ScopeKey, _: InstrumentId) -> Result<i64, RiskError> {
        Ok(0)
    }

    fn scope_gross_notional(&self, _: ScopeKey) -> Result<i128, RiskError> {
        Ok(0)
    }

    fn scope_net_notional(&self, _: ScopeKey) -> Result<i128, RiskError> {
        Ok(0)
    }

    fn scope_equity_quanta(&self, _: ScopeKey) -> Result<Option<i128>, RiskError> {
        Ok(None)
    }
}

fn sample_order(instrument_id: InstrumentId, qty_lots: u64) -> NewOrderInput {
    NewOrderInput {
        instrument_id,
        kind: InstrumentKind::LinearFutureOrPerp,
        side: Side::Buy,
        qty_lots,
        limit_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks: 100,
        index_price_ticks: 100,
        tick_size: 1,
        is_cancel: false,
        reduce_only: false,
        trigger: false,
    }
}

fn build_populated_gate() -> HierarchicalGate {
    let mut gate = HierarchicalGate::new();
    gate.set_scope_limits(
        ScopeKey::Global,
        ScopeLimits {
            max_order_qty: Some(100),
            max_order_notional: Some(1_000_000),
            price_band_bps: Some(500),
            max_md_age_ns: Some(2_000_000_000),
            ..ScopeLimits::default()
        },
    )
    .unwrap();
    gate.set_scope_limits(
        ScopeKey::Account(AccountId(7)),
        ScopeLimits {
            max_order_qty: Some(5),
            aggregates: ScopeAggregateThresholds {
                max_open_orders: Some(12),
                max_position_abs: Some(50),
                max_gross_notional: Some(250_000),
                max_net_notional: Some(150_000),
                max_leverage_bps: Some(30_000),
                open_order_limit: None,
            },
            otr: Some(OtrConfig {
                free_allowance: 10,
                max_ratio: 5,
                exempt_reduce_only: true,
            }),
            ..ScopeLimits::default()
        },
    )
    .unwrap();
    gate.set_scope_limits(
        ScopeKey::Venue(VenueId(10_001)),
        ScopeLimits {
            kill_switch: KillSwitchMode::ReduceOnly,
            restricted: true,
            ..ScopeLimits::default()
        },
    )
    .unwrap();
    gate.set_scope_limits(
        ScopeKey::Strategy(StrategyId(20_002)),
        ScopeLimits {
            max_order_qty: Some(25),
            ..ScopeLimits::default()
        },
    )
    .unwrap();
    gate.set_scope_limits(
        ScopeKey::Underlying(UnderlyingId(30_003)),
        ScopeLimits {
            max_order_notional: Some(50_000),
            ..ScopeLimits::default()
        },
    )
    .unwrap();
    gate.set_scope_limits(
        ScopeKey::Instrument(InstrumentId(40_004)),
        ScopeLimits {
            kill_switch: KillSwitchMode::Active,
            max_order_qty: Some(10),
            ..ScopeLimits::default()
        },
    )
    .unwrap();
    gate
}

fn overwrite_json_u8_field(json: &str, field: &str, new_val: u8) -> String {
    let key = format!("\"{field}\":");
    let start = json
        .find(&key)
        .unwrap_or_else(|| panic!("missing field {key} in json"))
        + key.len();
    let end = json[start..]
        .find([',', '}'])
        .map_or(json.len(), |off| start + off);
    let mut out = String::with_capacity(json.len());
    out.push_str(&json[..start]);
    out.push_str(&new_val.to_string());
    out.push_str(&json[end..]);
    out
}

// ============================================================================
// Regression tests
// ============================================================================

#[test]
fn r6_03_standalone_hierarchical_gate_positional_binary_roundtrip() {
    let original = build_populated_gate();
    let original_bytes = serialize_bin(&original);

    let restored: HierarchicalGate =
        deserialize_bin(&original_bytes).expect("standalone positional binary round-trip");
    assert_eq!(restored, original);
    assert_ne!(restored.config_epoch(), original.config_epoch());

    let reserialized = serialize_bin(&restored);
    assert_eq!(
        reserialized, original_bytes,
        "re-serialized positional binary bytes must match original"
    );

    // Empty default gate also round-trips cleanly.
    let empty = HierarchicalGate::new();
    let empty_bytes = serialize_bin(&empty);
    let empty_restored: HierarchicalGate =
        deserialize_bin(&empty_bytes).expect("empty gate positional binary round-trip");
    assert_eq!(empty_restored, empty);
    assert_eq!(serialize_bin(&empty_restored), empty_bytes);
}

#[test]
fn r6p_03_embedded_snapshot_positional_binary_preserves_following_fields() {
    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct Snapshot {
        hierarchy: HierarchicalGate,
        live_order_ids: Vec<u64>,
    }

    let snap = Snapshot {
        hierarchy: build_populated_gate(),
        live_order_ids: vec![2, 10, 20],
    };
    let bytes = serialize_bin(&snap);
    let restored: Snapshot =
        deserialize_bin(&bytes).expect("embedded Snapshot positional binary round-trip");

    assert_eq!(restored.hierarchy, snap.hierarchy);
    assert_eq!(
        restored.live_order_ids,
        vec![2, 10, 20],
        "following fields must not suffer EOF or 8-byte misalignment"
    );
    assert_eq!(serialize_bin(&restored), bytes);

    // Empty hierarchy + empty trailing vec also round-trips without offset drift.
    let empty_snap = Snapshot {
        hierarchy: HierarchicalGate::new(),
        live_order_ids: Vec::new(),
    };
    let empty_bytes = serialize_bin(&empty_snap);
    let empty_restored: Snapshot =
        deserialize_bin(&empty_bytes).expect("empty embedded Snapshot round-trip");
    assert_eq!(empty_restored, empty_snap);
}

#[test]
fn r6_03_tampered_masks_recomputed_on_deserialize_positional_and_json() {
    // Case A: global kill-switch Halted + dense/sparse limits, with tampered masks (0, 0).
    let mut halted_gate = build_populated_gate();
    halted_gate
        .set_scope_limits(
            ScopeKey::Global,
            ScopeLimits {
                kill_switch: KillSwitchMode::Halted,
                max_order_qty: Some(100),
                ..ScopeLimits::default()
            },
        )
        .unwrap();

    let mut bin_tampered = serialize_bin(&halted_gate);
    let bin_len = bin_tampered.len() - EMPTY_MARKET_STATES_LEN;
    assert!(bin_tampered[bin_len - 2] != 0);
    assert!(bin_tampered[bin_len - 1] != 0);
    bin_tampered[bin_len - 2] = 0; // configured_tiers = 0
    bin_tampered[bin_len - 1] = 0; // aggregate_tiers = 0

    let json_orig = String::from_utf8(serialize_json(&halted_gate)).unwrap();
    let json_tampered = overwrite_json_u8_field(
        &overwrite_json_u8_field(&json_orig, "configured_tiers", 0),
        "aggregate_tiers",
        0,
    );

    let ctx = RiskContext {
        venue: VenueId(1),
        account: AccountId(7),
        strategy: StrategyId(20_002),
        underlying: UnderlyingId(30_003),
        instrument: InstrumentId(40_004),
    };
    let order = sample_order(InstrumentId(40_004), 1);
    let ledger = ScopeOrderLedger::new();

    for restored in [
        deserialize_bin::<HierarchicalGate>(&bin_tampered).unwrap(),
        deserialize_json::<HierarchicalGate>(json_tampered.as_bytes()).unwrap(),
    ] {
        assert_eq!(restored, halted_gate);
        assert_eq!(
            restored.evaluate(
                &ctx,
                &order,
                0,
                0,
                &NoopScopeView,
                &ledger,
                None,
                TimestampNs(1)
            ),
            RiskVerdict::Rejected(RejectReason::KillSwitchHalted)
        );
        let rule = restored.compile_rule(&ctx);
        assert_eq!(
            restored.evaluate_compiled(
                &rule,
                &ctx,
                &order,
                0,
                0,
                &NoopScopeView,
                &ledger,
                None,
                TimestampNs(1),
                false,
            ),
            RiskVerdict::Rejected(RejectReason::KillSwitchHalted)
        );
    }

    // Case B: active global + sparse scalar & aggregate limits, with tampered masks (0, 0).
    let mut active_gate = HierarchicalGate::new();
    active_gate
        .set_scope_limits(
            ScopeKey::Account(AccountId(5_001)),
            ScopeLimits {
                max_order_qty: Some(5),
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    active_gate
        .set_scope_limits(
            ScopeKey::Strategy(StrategyId(6_001)),
            ScopeLimits {
                aggregates: ScopeAggregateThresholds {
                    max_open_orders: Some(1),
                    ..ScopeAggregateThresholds::default()
                },
                ..ScopeLimits::default()
            },
        )
        .unwrap();

    let mut active_bin_tampered = serialize_bin(&active_gate);
    let n = active_bin_tampered.len() - EMPTY_MARKET_STATES_LEN;
    assert_ne!(active_bin_tampered[n - 2], 0);
    assert_ne!(active_bin_tampered[n - 1], 0);
    active_bin_tampered[n - 2] = 0;
    active_bin_tampered[n - 1] = 0;

    let active_json_orig = String::from_utf8(serialize_json(&active_gate)).unwrap();
    let active_json_tampered = overwrite_json_u8_field(
        &overwrite_json_u8_field(&active_json_orig, "configured_tiers", 0),
        "aggregate_tiers",
        0,
    );

    let active_ctx = RiskContext {
        venue: VenueId(1),
        account: AccountId(5_001),
        strategy: StrategyId(6_001),
        underlying: UnderlyingId(1),
        instrument: InstrumentId(1),
    };
    let mut active_ledger = ScopeOrderLedger::new();
    active_ledger.record_commit_order(
        &active_ctx.scope_chain(),
        InstrumentId(1),
        Side::Buy,
        1,
        100,
    );

    for restored in [
        deserialize_bin::<HierarchicalGate>(&active_bin_tampered).unwrap(),
        deserialize_json::<HierarchicalGate>(active_json_tampered.as_bytes()).unwrap(),
    ] {
        assert_eq!(restored, active_gate);
        assert_eq!(
            restored.evaluate(
                &active_ctx,
                &sample_order(InstrumentId(1), 6),
                0,
                0,
                &NoopScopeView,
                &active_ledger,
                None,
                TimestampNs(1),
            ),
            RiskVerdict::Rejected(RejectReason::OrderQtyExceeded),
            "recomputed configured_tiers must enforce scalar limits"
        );
        assert_eq!(
            restored.evaluate(
                &active_ctx,
                &sample_order(InstrumentId(1), 2),
                0,
                0,
                &NoopScopeView,
                &active_ledger,
                None,
                TimestampNs(1),
            ),
            RiskVerdict::Rejected(RejectReason::MaxOpenOrdersExceeded),
            "recomputed aggregate_tiers must enforce aggregate limits"
        );
    }
}

#[test]
fn n6_01_slotmap_deterministic_serialization_across_capacity_and_insert_order() {
    let make_limits = |id: u64| ScopeLimits {
        max_order_qty: Some(id * 10),
        aggregates: ScopeAggregateThresholds {
            max_open_orders: Some((id % 50 + 1) as u32),
            ..ScopeAggregateThresholds::default()
        },
        ..ScopeLimits::default()
    };

    // 1. with_sparse_capacities vs new() (accounts 5000..5007)
    let mut prealloc = HierarchicalGate::with_sparse_capacities(0, 1000, 0, 0, 0);
    let mut default_cap = HierarchicalGate::new();
    for acct in 5000_u64..5007 {
        let lim = make_limits(acct);
        prealloc
            .set_scope_limits(ScopeKey::Account(AccountId(acct)), lim)
            .unwrap();
        default_cap
            .set_scope_limits(ScopeKey::Account(AccountId(acct)), lim)
            .unwrap();
    }

    assert_eq!(prealloc, default_cap);
    let prealloc_json = serialize_json(&prealloc);
    let default_json = serialize_json(&default_cap);
    assert_eq!(
        prealloc_json, default_json,
        "with_sparse_capacities vs new must produce byte-identical JSON"
    );

    let prealloc_bin = serialize_bin(&prealloc);
    let default_bin = serialize_bin(&default_cap);
    assert_eq!(
        prealloc_bin, default_bin,
        "with_sparse_capacities vs new must produce byte-identical positional binary"
    );

    let rt_json: HierarchicalGate = deserialize_json(&prealloc_json).unwrap();
    let rt_bin: HierarchicalGate = deserialize_bin(&prealloc_bin).unwrap();
    assert_eq!(rt_json, prealloc);
    assert_eq!(rt_bin, prealloc);
    assert_eq!(serialize_json(&rt_json), prealloc_json);
    assert_eq!(serialize_bin(&rt_bin), prealloc_bin);

    // 2. Ascending vs descending insertion order (accounts 5000..5011)
    let mut asc = HierarchicalGate::new();
    let mut desc = HierarchicalGate::new();
    for acct in 5000_u64..5011 {
        asc.set_scope_limits(ScopeKey::Account(AccountId(acct)), make_limits(acct))
            .unwrap();
    }
    for acct in (5000_u64..5011).rev() {
        desc.set_scope_limits(ScopeKey::Account(AccountId(acct)), make_limits(acct))
            .unwrap();
    }

    assert_eq!(asc, desc);
    let asc_json = serialize_json(&asc);
    let desc_json = serialize_json(&desc);
    assert_eq!(
        asc_json, desc_json,
        "ascending vs descending inserts must produce byte-identical JSON"
    );

    let asc_bin = serialize_bin(&asc);
    let desc_bin = serialize_bin(&desc);
    assert_eq!(
        asc_bin, desc_bin,
        "ascending vs descending inserts must produce byte-identical positional binary"
    );

    let asc_rt_json: HierarchicalGate = deserialize_json(&asc_json).unwrap();
    let asc_rt_bin: HierarchicalGate = deserialize_bin(&asc_bin).unwrap();
    assert_eq!(serialize_json(&asc_rt_json), asc_json);
    assert_eq!(serialize_bin(&asc_rt_bin), asc_bin);

    // 3. ScopeOrderLedger with SlotMap<(ScopeKey, InstrumentId), _> and SlotMap<u64, _>
    let mut ledger_asc = ScopeOrderLedger::new();
    let mut ledger_desc = ScopeOrderLedger::new();
    let contexts: Vec<RiskContext> = (5000_u64..5006)
        .map(|id| RiskContext {
            venue: VenueId(id),
            account: AccountId(id + 100),
            strategy: StrategyId(id + 200),
            underlying: UnderlyingId(id + 300),
            instrument: InstrumentId(id + 400),
        })
        .collect();
    for ctx in &contexts {
        ledger_asc.record_commit_order(&ctx.scope_chain(), ctx.instrument, Side::Buy, 2, 100);
    }
    for ctx in contexts.iter().rev() {
        ledger_desc.record_commit_order(&ctx.scope_chain(), ctx.instrument, Side::Buy, 2, 100);
    }
    assert_eq!(ledger_asc, ledger_desc);
    assert_eq!(serialize_json(&ledger_asc), serialize_json(&ledger_desc));
    let ledger_bin = serialize_bin(&ledger_asc);
    assert_eq!(ledger_bin, serialize_bin(&ledger_desc));
    let ledger_rt: ScopeOrderLedger = deserialize_bin(&ledger_bin).unwrap();
    assert_eq!(ledger_rt, ledger_asc);
    assert_eq!(serialize_bin(&ledger_rt), ledger_bin);
}

#[test]
fn r7_05_account_overwrite_without_aggregates_clears_aggregate_tiers_mask_json_and_binary() {
    // Scenario (a): Account(7) set with { max_open_orders: Some(3) }, then overwritten with
    // { max_order_qty: Some(5) } -> aggregate_tiers bit must be cleared immediately on mutation.
    let mut gate = HierarchicalGate::new();
    gate.set_scope_limits(
        ScopeKey::Account(AccountId(7)),
        ScopeLimits {
            aggregates: ScopeAggregateThresholds {
                max_open_orders: Some(3),
                ..ScopeAggregateThresholds::default()
            },
            ..ScopeLimits::default()
        },
    )
    .unwrap();

    let before_bin = serialize_bin(&gate);
    let before_json = String::from_utf8(serialize_json(&gate)).unwrap();
    assert_eq!(
        before_bin[before_bin.len() - EMPTY_MARKET_STATES_LEN - 2],
        1_u8 << 2
    );
    assert_eq!(
        before_bin[before_bin.len() - EMPTY_MARKET_STATES_LEN - 1],
        1_u8 << 2
    );
    assert!(before_json.contains("\"configured_tiers\":4,\"aggregate_tiers\":4"));

    // Overwrite Account(7) with scalar-only limits (no aggregates).
    gate.set_scope_limits(
        ScopeKey::Account(AccountId(7)),
        ScopeLimits {
            max_order_qty: Some(5),
            ..ScopeLimits::default()
        },
    )
    .unwrap();

    let live_bin = serialize_bin(&gate);
    let live_json_bytes = serialize_json(&gate);
    let live_json = String::from_utf8(live_json_bytes.clone()).unwrap();
    assert_eq!(
        live_bin[live_bin.len() - EMPTY_MARKET_STATES_LEN - 2],
        1_u8 << 2,
        "Account configured_tiers bit must remain set"
    );
    assert_eq!(
        live_bin[live_bin.len() - EMPTY_MARKET_STATES_LEN - 1],
        0,
        "Account aggregate_tiers bit must be cleared when no Account has aggregates"
    );
    assert!(
        live_json.contains("\"configured_tiers\":4,\"aggregate_tiers\":0"),
        "JSON must record cleared aggregate_tiers: {live_json}"
    );

    let rt_bin: HierarchicalGate = deserialize_bin(&live_bin).unwrap();
    let rt_json: HierarchicalGate = deserialize_json(&live_json_bytes).unwrap();
    assert_eq!(rt_bin, gate);
    assert_eq!(rt_json, gate);
    assert_eq!(serialize_bin(&rt_bin), live_bin);
    assert_eq!(serialize_json(&rt_json), live_json_bytes);

    // Functional check: scalar limit enforced, old aggregate limit no longer applies.
    let ctx = RiskContext {
        venue: VenueId(1),
        account: AccountId(7),
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument: InstrumentId(1),
    };
    let mut ledger = ScopeOrderLedger::new();
    for _ in 0..4 {
        ledger.record_commit_order(&ctx.scope_chain(), ctx.instrument, Side::Buy, 1, 100);
    }
    for g in [&gate, &rt_bin, &rt_json] {
        assert_eq!(
            g.evaluate(
                &ctx,
                &sample_order(ctx.instrument, 5),
                0,
                0,
                &NoopScopeView,
                &ledger,
                None,
                TimestampNs(1),
            ),
            RiskVerdict::Approved
        );
        assert_eq!(
            g.evaluate(
                &ctx,
                &sample_order(ctx.instrument, 6),
                0,
                0,
                &NoopScopeView,
                &ledger,
                None,
                TimestampNs(1),
            ),
            RiskVerdict::Rejected(RejectReason::OrderQtyExceeded)
        );
    }
}

#[test]
fn r7_05_global_reset_to_default_clears_configured_and_aggregate_tiers_json_and_binary() {
    // Scenario (b): Global set with { max_open_orders: Some(10) }, then reset to
    // ScopeLimits::default() -> configured_tiers and aggregate_tiers both cleared.
    let mut gate = HierarchicalGate::new();
    gate.set_scope_limits(
        ScopeKey::Global,
        ScopeLimits {
            aggregates: ScopeAggregateThresholds {
                max_open_orders: Some(10),
                ..ScopeAggregateThresholds::default()
            },
            ..ScopeLimits::default()
        },
    )
    .unwrap();

    let before_bin = serialize_bin(&gate);
    assert_eq!(
        before_bin[before_bin.len() - EMPTY_MARKET_STATES_LEN - 2],
        1_u8 << 0
    );
    assert_eq!(
        before_bin[before_bin.len() - EMPTY_MARKET_STATES_LEN - 1],
        1_u8 << 0
    );

    gate.set_scope_limits(ScopeKey::Global, ScopeLimits::default())
        .unwrap();

    let live_bin = serialize_bin(&gate);
    let live_json_bytes = serialize_json(&gate);
    let live_json = String::from_utf8(live_json_bytes.clone()).unwrap();
    assert_eq!(
        live_bin[live_bin.len() - EMPTY_MARKET_STATES_LEN - 2],
        0,
        "Global configured_tiers bit must be cleared on reset to default"
    );
    assert_eq!(
        live_bin[live_bin.len() - EMPTY_MARKET_STATES_LEN - 1],
        0,
        "Global aggregate_tiers bit must be cleared on reset to default"
    );
    assert!(
        live_json.contains("\"configured_tiers\":0,\"aggregate_tiers\":0"),
        "JSON must record both masks cleared: {live_json}"
    );

    let fresh = HierarchicalGate::new();
    assert_eq!(gate, fresh);
    assert_eq!(serialize_bin(&gate), serialize_bin(&fresh));
    assert_eq!(serialize_json(&gate), serialize_json(&fresh));

    let rt_bin: HierarchicalGate = deserialize_bin(&live_bin).unwrap();
    let rt_json: HierarchicalGate = deserialize_json(&live_json_bytes).unwrap();
    assert_eq!(rt_bin, gate);
    assert_eq!(rt_json, gate);
    assert_eq!(serialize_bin(&rt_bin), live_bin);
    assert_eq!(serialize_json(&rt_json), live_json_bytes);
}

#[test]
fn r7_05_and_r7_02_overwrite_history_matches_fresh_gate_across_all_tiers_and_codecs() {
    // Scenario (c): gate `a` with overwrite history across dense, sparse, and Global scopes
    // vs fresh gate `b` configured directly with final limits.
    let mut a = HierarchicalGate::new();
    // Initial limits with aggregates / kill switches that will later be overwritten or reset.
    a.set_scope_limits(
        ScopeKey::Global,
        ScopeLimits {
            kill_switch: KillSwitchMode::ReduceOnly,
            aggregates: ScopeAggregateThresholds {
                max_open_orders: Some(10),
                ..ScopeAggregateThresholds::default()
            },
            ..ScopeLimits::default()
        },
    )
    .unwrap();
    a.set_scope_limits(
        ScopeKey::Venue(VenueId(1)),
        ScopeLimits {
            aggregates: ScopeAggregateThresholds {
                max_open_orders: Some(4),
                ..ScopeAggregateThresholds::default()
            },
            ..ScopeLimits::default()
        },
    )
    .unwrap();
    a.set_scope_limits(
        ScopeKey::Account(AccountId(7)),
        ScopeLimits {
            aggregates: ScopeAggregateThresholds {
                max_open_orders: Some(3),
                ..ScopeAggregateThresholds::default()
            },
            ..ScopeLimits::default()
        },
    )
    .unwrap();
    a.set_scope_limits(
        ScopeKey::Strategy(StrategyId(6_001)),
        ScopeLimits {
            aggregates: ScopeAggregateThresholds {
                max_position_abs: Some(20),
                ..ScopeAggregateThresholds::default()
            },
            ..ScopeLimits::default()
        },
    )
    .unwrap();
    a.set_scope_limits(
        ScopeKey::Underlying(UnderlyingId(3)),
        ScopeLimits {
            otr: Some(OtrConfig {
                free_allowance: 5,
                max_ratio: 2,
                exempt_reduce_only: true,
            }),
            ..ScopeLimits::default()
        },
    )
    .unwrap();
    a.set_scope_limits(
        ScopeKey::Instrument(InstrumentId(8_008)),
        ScopeLimits {
            aggregates: ScopeAggregateThresholds {
                max_gross_notional: Some(10_000),
                ..ScopeAggregateThresholds::default()
            },
            ..ScopeLimits::default()
        },
    )
    .unwrap();

    // Also test same-tier multi-entry (dense + sparse): add Account(5_001) with aggregates,
    // overwrite Account(7) without aggregates (mask bit must stay set while Account(5_001) has
    // aggregates), then overwrite Account(5_001) without aggregates (mask bit must clear).
    a.set_scope_limits(
        ScopeKey::Account(AccountId(5_001)),
        ScopeLimits {
            aggregates: ScopeAggregateThresholds {
                max_open_orders: Some(9),
                ..ScopeAggregateThresholds::default()
            },
            ..ScopeLimits::default()
        },
    )
    .unwrap();
    a.set_scope_limits(
        ScopeKey::Account(AccountId(7)),
        ScopeLimits {
            max_order_qty: Some(5),
            ..ScopeLimits::default()
        },
    )
    .unwrap();
    let mid_bin = serialize_bin(&a);
    assert_ne!(
        mid_bin[mid_bin.len() - EMPTY_MARKET_STATES_LEN - 1] & (1_u8 << 2),
        0,
        "Account aggregate_tiers bit must remain set while sparse Account(5_001) still has aggregates"
    );

    // Final overwrites / resets.
    let final_venue = ScopeLimits {
        max_order_qty: Some(50),
        ..ScopeLimits::default()
    };
    let final_acct_dense = ScopeLimits {
        max_order_qty: Some(5),
        ..ScopeLimits::default()
    };
    let final_acct_sparse = ScopeLimits {
        max_order_notional: Some(50_000),
        ..ScopeLimits::default()
    };
    let final_strategy_sparse = ScopeLimits {
        max_order_qty: Some(25),
        ..ScopeLimits::default()
    };
    let final_underlying_dense = ScopeLimits {
        price_band_bps: Some(250),
        ..ScopeLimits::default()
    };
    let final_instrument_sparse = ScopeLimits {
        aggregates: ScopeAggregateThresholds {
            max_net_notional: Some(25_000),
            ..ScopeAggregateThresholds::default()
        },
        ..ScopeLimits::default()
    };

    a.set_scope_limits(ScopeKey::Global, ScopeLimits::default())
        .unwrap();
    a.set_scope_limits(ScopeKey::Venue(VenueId(1)), final_venue)
        .unwrap();
    a.set_scope_limits(ScopeKey::Account(AccountId(5_001)), final_acct_sparse)
        .unwrap();
    a.set_scope_limits(ScopeKey::Strategy(StrategyId(6_001)), final_strategy_sparse)
        .unwrap();
    a.set_scope_limits(
        ScopeKey::Underlying(UnderlyingId(3)),
        final_underlying_dense,
    )
    .unwrap();
    a.set_scope_limits(
        ScopeKey::Instrument(InstrumentId(8_008)),
        final_instrument_sparse,
    )
    .unwrap();

    // Fresh gate `b` configured directly with final limits only.
    let mut b = HierarchicalGate::new();
    b.set_scope_limits(ScopeKey::Global, ScopeLimits::default())
        .unwrap();
    b.set_scope_limits(ScopeKey::Venue(VenueId(1)), final_venue)
        .unwrap();
    b.set_scope_limits(ScopeKey::Account(AccountId(7)), final_acct_dense)
        .unwrap();
    b.set_scope_limits(ScopeKey::Account(AccountId(5_001)), final_acct_sparse)
        .unwrap();
    b.set_scope_limits(ScopeKey::Strategy(StrategyId(6_001)), final_strategy_sparse)
        .unwrap();
    b.set_scope_limits(
        ScopeKey::Underlying(UnderlyingId(3)),
        final_underlying_dense,
    )
    .unwrap();
    b.set_scope_limits(
        ScopeKey::Instrument(InstrumentId(8_008)),
        final_instrument_sparse,
    )
    .unwrap();

    assert_eq!(a, b);

    // JSON codec: a == b, live == deserialize(serialize(live)), serialize(deserialize(a)) == serialize(a)
    let a_json = serialize_json(&a);
    let b_json = serialize_json(&b);
    assert_eq!(a_json, b_json, "JSON snapshots of a and b must match");

    let a_rt_json: HierarchicalGate = deserialize_json(&a_json).unwrap();
    assert_eq!(a_rt_json, a);
    assert_eq!(a_rt_json, b);
    assert_eq!(serialize_json(&a_rt_json), a_json);

    // Positional binary codec: a == b, live == deserialize(serialize(live)), serialize(deserialize(a)) == serialize(a)
    let a_bin = serialize_bin(&a);
    let b_bin = serialize_bin(&b);
    assert_eq!(
        a_bin, b_bin,
        "positional binary snapshots of a and b must match"
    );
    // Expected masks: Global cleared (bit 0 = 0), Venue..Instrument configured (bits 1..=5 = 0b111110 = 62),
    // only Instrument has aggregates (bit 5 = 32).
    assert_eq!(
        a_bin[a_bin.len() - EMPTY_MARKET_STATES_LEN - 2],
        0b0011_1110
    );
    assert_eq!(a_bin[a_bin.len() - EMPTY_MARKET_STATES_LEN - 1], 1_u8 << 5);

    let a_rt_bin: HierarchicalGate = deserialize_bin(&a_bin).unwrap();
    assert_eq!(a_rt_bin, a);
    assert_eq!(a_rt_bin, b);
    assert_eq!(serialize_bin(&a_rt_bin), a_bin);
}

#[test]
fn r8_02_bulk_sparse_instruments_setup_and_intraday_update_are_o1() {
    const N: u64 = 50_000;
    const BASE_ID: u64 = 1_000_000;

    let mut gate = HierarchicalGate::new();
    gate.reserve_sparse_scopes(0, 0, 0, 0, N as usize);

    let scalar_only = ScopeLimits {
        max_order_qty: Some(100),
        ..ScopeLimits::default()
    };

    let t_setup_start = Instant::now();
    for i in 0..N {
        gate.set_scope_limits(ScopeKey::Instrument(InstrumentId(BASE_ID + i)), scalar_only)
            .unwrap();
    }
    let setup_elapsed = t_setup_start.elapsed();
    assert_eq!(gate.sparse_scope_count(), N as usize);
    // O(1) per insert keeps 50k setup well under 2s even in unoptimized debug builds
    // (the O(N^2) regression took >9s even in --release).
    assert!(
        setup_elapsed.as_secs_f64() < 2.0,
        "bulk 50k sparse set_scope_limits regressed from O(N) to O(N^2): {setup_elapsed:?}"
    );

    // Intraday updates on a heavily populated non-aggregate tier must also be O(1).
    let t_upd_start = Instant::now();
    for step in 0..1_000_u64 {
        gate.set_scope_limits(
            ScopeKey::Instrument(InstrumentId(BASE_ID + (step % N))),
            ScopeLimits {
                max_order_qty: Some(100 + (step % 50)),
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    }
    let upd_elapsed = t_upd_start.elapsed();
    assert!(
        upd_elapsed.as_secs_f64() < 0.5,
        "1000 intraday updates on populated 50k tier regressed to O(N): {upd_elapsed:?}"
    );

    // Restore id 0..1000 back to max_order_qty=100 for deterministic mask & functional checks.
    for step in 0..1_000_u64 {
        gate.set_scope_limits(
            ScopeKey::Instrument(InstrumentId(BASE_ID + step)),
            scalar_only,
        )
        .unwrap();
    }

    let bin = serialize_bin(&gate);
    assert_eq!(
        bin[bin.len() - EMPTY_MARKET_STATES_LEN - 2],
        1_u8 << 5,
        "only Instrument configured_tiers bit should be set"
    );
    assert_eq!(
        bin[bin.len() - EMPTY_MARKET_STATES_LEN - 1],
        0,
        "aggregate_tiers must remain 0 when no aggregates are set"
    );

    let rt: HierarchicalGate = deserialize_bin(&bin).unwrap();
    assert_eq!(rt, gate);
    assert_eq!(serialize_bin(&rt), bin);

    let ctx = RiskContext {
        venue: VenueId(1),
        account: AccountId(1),
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument: InstrumentId(BASE_ID + 42_000),
    };
    let ledger = ScopeOrderLedger::new();
    assert_eq!(
        gate.evaluate(
            &ctx,
            &sample_order(ctx.instrument, 100),
            0,
            0,
            &NoopScopeView,
            &ledger,
            None,
            TimestampNs(1),
        ),
        RiskVerdict::Approved
    );
    assert_eq!(
        gate.evaluate(
            &ctx,
            &sample_order(ctx.instrument, 101),
            0,
            0,
            &NoopScopeView,
            &ledger,
            None,
            TimestampNs(1),
        ),
        RiskVerdict::Rejected(RejectReason::OrderQtyExceeded)
    );
}

#[test]
fn r8_02_mixed_dense_sparse_aggregate_counters_and_clone_determinism() {
    let agg_limit = |max_orders: u32| ScopeLimits {
        aggregates: ScopeAggregateThresholds {
            max_open_orders: Some(max_orders),
            ..ScopeAggregateThresholds::default()
        },
        ..ScopeLimits::default()
    };
    let scalar_limit = |max_qty: u64| ScopeLimits {
        max_order_qty: Some(max_qty),
        ..ScopeLimits::default()
    };

    let mut gate = HierarchicalGate::with_sparse_capacities(2, 4, 2, 2, 4);

    // Global with aggregates -> scalar -> default.
    gate.set_scope_limits(ScopeKey::Global, agg_limit(5))
        .unwrap();
    let bin = serialize_bin(&gate);
    assert_eq!(bin[bin.len() - EMPTY_MARKET_STATES_LEN - 2], 1_u8 << 0);
    assert_eq!(bin[bin.len() - EMPTY_MARKET_STATES_LEN - 1], 1_u8 << 0);

    gate.set_scope_limits(ScopeKey::Global, scalar_limit(50))
        .unwrap();
    let bin = serialize_bin(&gate);
    assert_eq!(bin[bin.len() - EMPTY_MARKET_STATES_LEN - 2], 1_u8 << 0);
    assert_eq!(bin[bin.len() - EMPTY_MARKET_STATES_LEN - 1], 0);

    // Mixed dense + sparse in Account tier (bit 2) and Instrument tier (bit 5).
    gate.set_scope_limits(ScopeKey::Account(AccountId(10)), agg_limit(2))
        .unwrap();
    gate.set_scope_limits(ScopeKey::Account(AccountId(1_000_010)), agg_limit(3))
        .unwrap();
    // Overwriting an existing aggregate entry with another aggregate entry must NOT double-count.
    gate.set_scope_limits(ScopeKey::Account(AccountId(10)), agg_limit(4))
        .unwrap();
    // Overwriting a non-existent dense/sparse entry with scalar-only, then promoting to aggregate.
    gate.set_scope_limits(ScopeKey::Instrument(InstrumentId(5)), scalar_limit(20))
        .unwrap();
    gate.set_scope_limits(
        ScopeKey::Instrument(InstrumentId(1_000_005)),
        scalar_limit(25),
    )
    .unwrap();
    gate.set_scope_limits(ScopeKey::Instrument(InstrumentId(5)), agg_limit(6))
        .unwrap();

    // Clone mid-way: both clone and original must maintain independent, exact O(1) counters.
    let mut cloned = gate.clone();
    assert_eq!(cloned, gate);
    assert_eq!(serialize_bin(&cloned), serialize_bin(&gate));
    assert_eq!(serialize_json(&cloned), serialize_json(&gate));

    // On `gate`: clear one of the two Account aggregates; bit 2 must STAY set.
    gate.set_scope_limits(ScopeKey::Account(AccountId(10)), scalar_limit(10))
        .unwrap();
    let mid_bin = serialize_bin(&gate);
    assert_eq!(
        mid_bin[mid_bin.len() - EMPTY_MARKET_STATES_LEN - 1] & (1_u8 << 2),
        1_u8 << 2,
        "Account aggregate bit must stay set while sparse Account(1_000_010) still has aggregates"
    );

    // Clear the second Account aggregate and the Instrument aggregate, plus reset Global to default.
    gate.set_scope_limits(ScopeKey::Account(AccountId(1_000_010)), scalar_limit(15))
        .unwrap();
    gate.set_scope_limits(
        ScopeKey::Instrument(InstrumentId(5)),
        ScopeLimits::default(),
    )
    .unwrap();
    gate.set_scope_limits(ScopeKey::Global, ScopeLimits::default())
        .unwrap();

    let gate_bin = serialize_bin(&gate);
    let gate_json = serialize_json(&gate);
    // Global cleared (bit 0 = 0), Account (bit 2) and Instrument (bit 5) configured, 0 aggregates.
    assert_eq!(
        gate_bin[gate_bin.len() - EMPTY_MARKET_STATES_LEN - 2],
        (1_u8 << 2) | (1_u8 << 5)
    );
    assert_eq!(gate_bin[gate_bin.len() - EMPTY_MARKET_STATES_LEN - 1], 0);

    // Fresh gate configured directly with `gate`'s final state must match byte-for-byte.
    let mut fresh = HierarchicalGate::new();
    fresh
        .set_scope_limits(ScopeKey::Account(AccountId(10)), scalar_limit(10))
        .unwrap();
    fresh
        .set_scope_limits(ScopeKey::Account(AccountId(1_000_010)), scalar_limit(15))
        .unwrap();
    fresh
        .set_scope_limits(
            ScopeKey::Instrument(InstrumentId(5)),
            ScopeLimits::default(),
        )
        .unwrap();
    fresh
        .set_scope_limits(
            ScopeKey::Instrument(InstrumentId(1_000_005)),
            scalar_limit(25),
        )
        .unwrap();
    assert_eq!(gate, fresh);
    assert_eq!(gate_bin, serialize_bin(&fresh));
    assert_eq!(gate_json, serialize_json(&fresh));

    let rt_bin: HierarchicalGate = deserialize_bin(&gate_bin).unwrap();
    let rt_json: HierarchicalGate = deserialize_json(&gate_json).unwrap();
    assert_eq!(rt_bin, gate);
    assert_eq!(rt_json, gate);
    assert_eq!(serialize_bin(&rt_bin), gate_bin);
    assert_eq!(serialize_json(&rt_json), gate_json);

    // On `cloned`: mutate differently (promote sparse Instrument to aggregate, clear Account(10) only,
    // add Venue sparse + Strategy dense aggregates) and verify deserialization matches byte-for-byte.
    cloned
        .set_scope_limits(ScopeKey::Venue(VenueId(2_000_001)), agg_limit(8))
        .unwrap();
    cloned
        .set_scope_limits(ScopeKey::Strategy(StrategyId(12)), scalar_limit(30))
        .unwrap();
    cloned
        .set_scope_limits(ScopeKey::Account(AccountId(10)), scalar_limit(10))
        .unwrap();
    cloned
        .set_scope_limits(ScopeKey::Instrument(InstrumentId(1_000_005)), agg_limit(7))
        .unwrap();
    let cloned_bin = serialize_bin(&cloned);
    let cloned_json = serialize_json(&cloned);
    // Configured: Global (0), Venue (1), Account (2), Strategy (3), Instrument (5).
    assert_eq!(
        cloned_bin[cloned_bin.len() - EMPTY_MARKET_STATES_LEN - 2],
        (1_u8 << 0) | (1_u8 << 1) | (1_u8 << 2) | (1_u8 << 3) | (1_u8 << 5)
    );
    // Aggregates: Venue (1), Account (2), Instrument (5).
    assert_eq!(
        cloned_bin[cloned_bin.len() - EMPTY_MARKET_STATES_LEN - 1],
        (1_u8 << 1) | (1_u8 << 2) | (1_u8 << 5)
    );

    let cloned_rt_bin: HierarchicalGate = deserialize_bin(&cloned_bin).unwrap();
    let cloned_rt_json: HierarchicalGate = deserialize_json(&cloned_json).unwrap();
    assert_eq!(cloned_rt_bin, cloned);
    assert_eq!(cloned_rt_json, cloned);
    assert_eq!(serialize_bin(&cloned_rt_bin), cloned_bin);
    assert_eq!(serialize_json(&cloned_rt_json), cloned_json);

    // Verify a deserialized gate also updates its recomputed O(1) counters accurately on further mutations.
    let mut post_rt = cloned_rt_bin;
    post_rt
        .set_scope_limits(ScopeKey::Venue(VenueId(2_000_001)), scalar_limit(99))
        .unwrap();
    post_rt
        .set_scope_limits(ScopeKey::Account(AccountId(1_000_010)), scalar_limit(88))
        .unwrap();
    let post_rt_bin = serialize_bin(&post_rt);
    // Venue (1) and Account (2) aggregate bits must now clear, leaving only Instrument (5).
    assert_eq!(
        post_rt_bin[post_rt_bin.len() - EMPTY_MARKET_STATES_LEN - 1],
        1_u8 << 5
    );
    let post_rt_check: HierarchicalGate = deserialize_bin(&post_rt_bin).unwrap();
    assert_eq!(post_rt_check, post_rt);
    assert_eq!(serialize_bin(&post_rt_check), post_rt_bin);
}
