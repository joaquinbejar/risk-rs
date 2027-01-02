//! Regression tests for Round-8 `HierarchicalGate` deterministic serde snapshot fix:
//! - #99 (N5-03): `HierarchicalGate::config_epoch` must not be serialized (`#[serde(skip_serializing)]`)
//!   so identically constructed or round-tripped hierarchies produce byte-for-byte identical
//!   snapshots, while `Deserialize` preserves `#[serde(default)]` and mints a fresh globally
//!   unique `config_epoch()` (#84).

#![cfg(feature = "serde")]

use std::collections::BTreeSet;
use std::fmt;

use risk_rs::{
    AccountId, HierarchicalGate, InstrumentId, KillSwitchMode, OtrConfig, ReduceOnlyCause,
    ReduceOnlyCauses, ScopeAggregateThresholds, ScopeKey, ScopeLimits, StrategyId, TimestampNs,
    UnderlyingId, VenueId,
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

/// Canonical JSON-like serializer writing deterministic UTF-8 bytes without external crates.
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

    fn serialize_key<T: ?Sized + Serialize>(&mut self, _key: &T) -> Result<(), SerErr> {
        Err(SerErr("generic map unsupported".into()))
    }

    fn serialize_value<T: ?Sized + Serialize>(&mut self, _value: &T) -> Result<(), SerErr> {
        Err(SerErr("generic map unsupported".into()))
    }

    fn end(self) -> Result<(), SerErr> {
        Err(SerErr("generic map unsupported".into()))
    }
}

struct UnsupportedVariant;

impl SerializeTupleVariant for UnsupportedVariant {
    type Ok = ();
    type Error = SerErr;

    fn serialize_field<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), SerErr> {
        Err(SerErr("tuple variant unsupported".into()))
    }

    fn end(self) -> Result<(), SerErr> {
        Err(SerErr("tuple variant unsupported".into()))
    }
}

impl ser::SerializeStructVariant for UnsupportedVariant {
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
    type SerializeTupleVariant = UnsupportedVariant;
    type SerializeMap = JsonMapSer<'a>;
    type SerializeStruct = JsonMapSer<'a>;
    type SerializeStructVariant = UnsupportedVariant;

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

    fn serialize_char(self, v: char) -> Result<(), SerErr> {
        let mut buf = [0_u8; 4];
        self.push_str_escaped(v.encode_utf8(&mut buf));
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
        _: &'static str,
        _: &T,
    ) -> Result<(), SerErr> {
        Err(SerErr("newtype variant unsupported".into()))
    }

    fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, SerErr> {
        self.out.push(b'[');
        Ok(JsonSeqSer {
            ser: self,
            first: true,
        })
    }

    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, SerErr> {
        self.out.push(b'[');
        Ok(JsonSeqSer {
            ser: self,
            first: true,
        })
    }

    fn serialize_tuple_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleStruct, SerErr> {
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
    ) -> Result<Self::SerializeTupleVariant, SerErr> {
        Err(SerErr("tuple variant unsupported".into()))
    }

    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, SerErr> {
        Err(SerErr("map unsupported".into()))
    }

    fn serialize_struct(self, _: &'static str, _: usize) -> Result<Self::SerializeStruct, SerErr> {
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
    ) -> Result<Self::SerializeStructVariant, SerErr> {
        Err(SerErr("struct variant unsupported".into()))
    }
}

#[derive(Clone, Debug)]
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
        let mut parser = Self { bytes, pos: 0 };
        let val = parser.parse_value()?;
        parser.skip_ws();
        if parser.pos != parser.bytes.len() {
            return Err(SerErr("trailing bytes after JSON value".into()));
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
        self.skip_ws();
        match self.bytes.get(self.pos).copied() {
            Some(b) if b == expected => {
                self.pos += 1;
                Ok(())
            }
            other => Err(SerErr(format!(
                "expected byte {:?}, got {other:?} at {}",
                expected as char, self.pos
            ))),
        }
    }

    fn parse_value(&mut self) -> Result<JsonVal, SerErr> {
        match self.peek() {
            Some(b'n') => {
                if self.bytes[self.pos..].starts_with(b"null") {
                    self.pos += 4;
                    Ok(JsonVal::Null)
                } else {
                    Err(SerErr("invalid literal".into()))
                }
            }
            Some(b't') => {
                if self.bytes[self.pos..].starts_with(b"true") {
                    self.pos += 4;
                    Ok(JsonVal::Bool(true))
                } else {
                    Err(SerErr("invalid literal".into()))
                }
            }
            Some(b'f') => {
                if self.bytes[self.pos..].starts_with(b"false") {
                    self.pos += 5;
                    Ok(JsonVal::Bool(false))
                } else {
                    Err(SerErr("invalid literal".into()))
                }
            }
            Some(b'"') => Ok(JsonVal::Str(self.parse_string()?)),
            Some(b'[') => self.parse_array(),
            Some(b'{') => self.parse_object(),
            Some(b'-') | Some(b'0'..=b'9') => self.parse_int(),
            other => Err(SerErr(format!(
                "unexpected token {other:?} at {}",
                self.pos
            ))),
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
                Some(b',') => {
                    self.pos += 1;
                }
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
                Some(b',') => {
                    self.pos += 1;
                }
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

fn serialize_json_bytes<T: Serialize>(value: &T) -> Vec<u8> {
    JsonBytesSer::to_bytes(value).expect("canonical JSON serialization must succeed")
}

fn deserialize_json_bytes<'de, T: Deserialize<'de>>(bytes: &[u8]) -> Result<T, SerErr> {
    let parsed = JsonParser::parse(bytes)?;
    T::deserialize(JsonValDe(parsed))
}

fn build_sample_hierarchy() -> HierarchicalGate {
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

#[test]
fn issue99_identical_hierarchies_serialize_byte_for_byte_identical() {
    // Exact N5-03 scenario: two independently constructed hierarchies with the
    // exact same configuration sequence (plus extra mutations to advance the
    // global epoch counter in between).
    let a = build_sample_hierarchy();

    let mut noise = HierarchicalGate::new();
    noise
        .set_scope_limits(
            ScopeKey::Global,
            ScopeLimits {
                max_order_qty: Some(999),
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    let _noise_clone = noise.clone();

    let b = build_sample_hierarchy();
    let c = a.clone();

    assert_eq!(a, b);
    assert_eq!(a, c);
    assert_ne!(a.config_epoch(), b.config_epoch());
    assert_ne!(a.config_epoch(), c.config_epoch());
    assert_ne!(b.config_epoch(), c.config_epoch());

    let bytes_a = serialize_json_bytes(&a);
    let bytes_b = serialize_json_bytes(&b);
    let bytes_c = serialize_json_bytes(&c);

    assert_eq!(
        bytes_a, bytes_b,
        "identically constructed hierarchies must produce byte-for-byte identical snapshots"
    );
    assert_eq!(
        bytes_a, bytes_c,
        "cloned hierarchy must produce byte-for-byte identical snapshot"
    );

    let text = std::str::from_utf8(&bytes_a).expect("canonical JSON bytes are UTF-8");
    assert!(
        !text.contains("config_epoch"),
        "serialized HierarchicalGate snapshot must omit process-local config_epoch: {text}"
    );
}

#[test]
fn issue99_serialize_deserialize_serialize_roundtrip_is_byte_identical_and_mints_unique_epochs() {
    let original = build_sample_hierarchy();
    let original_bytes = serialize_json_bytes(&original);

    let rt_1: HierarchicalGate = deserialize_json_bytes(&original_bytes).unwrap();
    let rt_2: HierarchicalGate = deserialize_json_bytes(&original_bytes).unwrap();

    assert_eq!(rt_1, original);
    assert_eq!(rt_2, original);

    // #84: every deserialization mints a fresh globally unique epoch.
    let mut epochs = BTreeSet::new();
    assert!(epochs.insert(original.config_epoch()));
    assert!(epochs.insert(rt_1.config_epoch()));
    assert!(epochs.insert(rt_2.config_epoch()));

    let rt_1_bytes = serialize_json_bytes(&rt_1);
    let rt_2_bytes = serialize_json_bytes(&rt_2);

    assert_eq!(
        rt_1_bytes, original_bytes,
        "serialize -> deserialize -> serialize must yield identical bytes"
    );
    assert_eq!(
        rt_2_bytes, original_bytes,
        "second deserialization round-trip must yield identical bytes"
    );
}

#[test]
fn issue99_deserialize_accepts_legacy_payload_with_config_epoch_and_discards_it() {
    let original = build_sample_hierarchy();
    let canonical_bytes = serialize_json_bytes(&original);
    let canonical_str = std::str::from_utf8(&canonical_bytes).unwrap();

    // Inject a legacy `"config_epoch":999999` field right before `"configured_tiers"`
    // as pre-#99 snapshots produced.
    let needle = "\"configured_tiers\":";
    let idx = canonical_str
        .find(needle)
        .expect("serialized snapshot must contain configured_tiers");
    let mut legacy_payload = String::with_capacity(canonical_str.len() + 32);
    legacy_payload.push_str(&canonical_str[..idx]);
    legacy_payload.push_str("\"config_epoch\":999999,");
    legacy_payload.push_str(&canonical_str[idx..]);

    let decoded: HierarchicalGate = deserialize_json_bytes(legacy_payload.as_bytes()).unwrap();
    assert_eq!(decoded, original);
    assert_ne!(decoded.config_epoch(), 999_999);
    assert_ne!(decoded.config_epoch(), original.config_epoch());

    // Re-serializing the decoded gate drops config_epoch and matches canonical bytes.
    assert_eq!(serialize_json_bytes(&decoded), canonical_bytes);
}

#[test]
fn issue84_and_issue99_live_epochs_stay_unique_across_all_lifecycle_events() {
    let mut epochs = BTreeSet::new();

    let mut g_new = HierarchicalGate::new();
    let g_def = HierarchicalGate::default();
    assert!(epochs.insert(g_new.config_epoch()));
    assert!(epochs.insert(g_def.config_epoch()));

    // Mutating limits bumps epoch cleanly while keeping snapshots deterministic.
    g_new
        .set_scope_limits(
            ScopeKey::Global,
            ScopeLimits {
                max_order_qty: Some(100),
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    assert!(epochs.insert(g_new.config_epoch()));

    g_new
        .set_scope_limits(
            ScopeKey::Account(AccountId(7)),
            ScopeLimits {
                max_order_qty: Some(5),
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    assert!(epochs.insert(g_new.config_epoch()));

    let g_clone = g_new.clone();
    assert!(epochs.insert(g_clone.config_epoch()));

    let bytes = serialize_json_bytes(&g_new);
    let g_de_1: HierarchicalGate = deserialize_json_bytes(&bytes).unwrap();
    let g_de_2: HierarchicalGate = deserialize_json_bytes(&bytes).unwrap();
    assert!(epochs.insert(g_de_1.config_epoch()));
    assert!(epochs.insert(g_de_2.config_epoch()));

    assert_eq!(epochs.len(), 7);
    assert_eq!(serialize_json_bytes(&g_clone), bytes);
    assert_eq!(serialize_json_bytes(&g_de_1), bytes);
    assert_eq!(serialize_json_bytes(&g_de_2), bytes);
}

#[test]
fn issue277_market_states_round_trip_and_old_snapshots_still_load() {
    let original = build_sample_hierarchy();
    let text = String::from_utf8(serialize_json_bytes(&original)).unwrap();

    // A snapshot written before the field existed.
    let idx = text
        .find(",\"market_states\":")
        .expect("market_states is the last field");
    let old = format!("{}}}", &text[..idx]);
    let decoded: HierarchicalGate = deserialize_json_bytes(old.as_bytes()).unwrap();
    assert_eq!(decoded, original);

    let mut gate = original.clone();
    let (dense, sparse) = (InstrumentId(7), InstrumentId(1_000_007));
    gate.set_reduce_only_cause(dense, ReduceOnlyCause::VenueNotice)
        .unwrap();
    gate.set_reduce_only_cause(sparse, ReduceOnlyCause::HostDefined)
        .unwrap();
    gate.set_market_rules_expiry(sparse, Some(TimestampNs(50)));
    assert_ne!(gate, original);

    let bytes = serialize_json_bytes(&gate);
    let restored: HierarchicalGate = deserialize_json_bytes(&bytes).unwrap();
    assert_eq!(restored, gate);
    assert_eq!(serialize_json_bytes(&restored), bytes);
    for (instrument, now) in [(dense, 0), (sparse, 49), (sparse, 50)] {
        assert_eq!(
            restored.reduce_only_causes(instrument, TimestampNs(now)),
            gate.reduce_only_causes(instrument, TimestampNs(now))
        );
    }

    // Unknown bits are refused instead of being read as an open market.
    assert!(deserialize_json_bytes::<ReduceOnlyCauses>(b"15").is_ok());
    assert!(deserialize_json_bytes::<ReduceOnlyCauses>(b"16").is_err());
}
