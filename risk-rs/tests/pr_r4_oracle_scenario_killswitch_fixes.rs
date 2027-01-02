//! Regression test suite for R4 fixes:
//! - #16 (R3-01): `MarginRsOracle` exact rational tiered evaluation (no `Decimal` division of `contract_den`)
//! - #71: `RiskMonitor::on_reject` sliding window (ring + bucketed + serde)
//! - #72: `DenseScenarioCache::evaluate_portfolio_b` atomicity on all error paths

use risk_rs::{
    DenseScenarioCache, DenseScenarioConfig, FeeTreatment, KillSwitchActionFilter, KillSwitchMode,
    RiskAction, RiskError, RiskMonitor, RiskMonitorConfig, ScopeKey, TimestampNs,
};

fn monitor_cfg(limit: Option<u32>, window_ns: u64) -> RiskMonitorConfig {
    RiskMonitorConfig {
        scope: ScopeKey::Global,
        reject_burst_limit: limit,
        reject_burst_window_ns: window_ns,
        ..RiskMonitorConfig::default()
    }
}

fn assert_halted_reject_burst(actions: &[RiskAction]) {
    assert_eq!(
        actions,
        &[
            RiskAction::SetKillSwitch {
                scope: ScopeKey::Global,
                mode: KillSwitchMode::Halted,
            },
            RiskAction::CancelAllResting {
                scope: ScopeKey::Global,
                filter: KillSwitchActionFilter::All,
            },
            RiskAction::EmitAlert {
                scope: ScopeKey::Global,
                code: "REJECT_BURST",
            },
        ]
    );
}

#[test]
fn issue71_reject_burst_exact_reproducer_sliding_window() {
    // Reproducer from #71: limit = 10 per 60s.
    // 1 reject at t = 0, 8 at t = 59.9s, 9 at t = 60.1s:
    // 1st reject at 60.1s evicts t=0 (9 in window); 2nd reject at 60.1s MUST trip!
    let window_ns = 60_000_000_000_u64;
    let mut monitor = RiskMonitor::new(monitor_cfg(Some(10), window_ns), 0, TimestampNs(0));

    assert!(monitor.on_reject(TimestampNs(0)).is_empty());
    assert_eq!(monitor.current_mode(), KillSwitchMode::Active);

    let t_59_9 = TimestampNs(59_900_000_000);
    for _ in 0..8 {
        assert!(monitor.on_reject(t_59_9).is_empty());
    }
    assert_eq!(monitor.current_mode(), KillSwitchMode::Active);

    let t_60_1 = TimestampNs(60_100_000_000);
    // 1st at 60.1s: t = 0 expired -> 9 active rejects in (0.1s, 60.1s].
    assert!(monitor.on_reject(t_60_1).is_empty());
    assert_eq!(monitor.current_mode(), KillSwitchMode::Active);

    // 2nd at 60.1s: 10th reject within 0.2s -> trips Halted.
    let actions = monitor.on_reject(t_60_1);
    assert_halted_reject_burst(&actions);
    assert_eq!(monitor.current_mode(), KillSwitchMode::Halted);

    // Subsequent rejects after Halted do not re-emit duplicate trip actions.
    assert!(monitor.on_reject(t_60_1).is_empty());
}

#[test]
fn issue71_reject_burst_backward_timestamp_monotonicity() {
    let window_ns = 10_000_000_000_u64;
    let mut monitor = RiskMonitor::new(
        monitor_cfg(Some(5), window_ns),
        0,
        TimestampNs(100_000_000_000),
    );

    // 3 rejects at t = 105s.
    let t_105 = TimestampNs(105_000_000_000);
    for _ in 0..3 {
        assert!(monitor.on_reject(t_105).is_empty());
    }

    // Backward timestamp t = 50s clamps to 105s (does NOT reset the window).
    assert!(monitor.on_reject(TimestampNs(50_000_000_000)).is_empty());
    assert_eq!(monitor.current_mode(), KillSwitchMode::Active);

    // Advance past window (t = 116s): previous 4 rejects expired.
    let t_116 = TimestampNs(116_000_000_000);
    for _ in 0..4 {
        assert!(monitor.on_reject(t_116).is_empty());
    }
    assert_eq!(monitor.current_mode(), KillSwitchMode::Active);

    // 5th reject at backward timestamp t = 10s clamps to 116s and trips immediately.
    let actions = monitor.on_reject(TimestampNs(10_000_000_000));
    assert_halted_reject_burst(&actions);
    assert_eq!(monitor.current_mode(), KillSwitchMode::Halted);
}

#[test]
fn issue71_reject_burst_limit_one_zero_none_and_zero_window() {
    // limit = 1 trips on first reject.
    let mut m1 = RiskMonitor::new(monitor_cfg(Some(1), 60_000_000_000), 0, TimestampNs(10));
    assert_halted_reject_burst(&m1.on_reject(TimestampNs(10)));

    // limit = 0 trips on first reject.
    let mut m0 = RiskMonitor::new(monitor_cfg(Some(0), 60_000_000_000), 0, TimestampNs(10));
    assert_halted_reject_burst(&m0.on_reject(TimestampNs(10)));

    // limit = None never trips.
    let mut m_none = RiskMonitor::new(monitor_cfg(None, 60_000_000_000), 0, TimestampNs(0));
    for t in 0..100 {
        assert!(m_none.on_reject(TimestampNs(t)).is_empty());
    }
    assert_eq!(m_none.current_mode(), KillSwitchMode::Active);

    // window_ns = 0 counts same-timestamp rejects only.
    let mut m_win0 = RiskMonitor::new(monitor_cfg(Some(3), 0), 0, TimestampNs(100));
    assert!(m_win0.on_reject(TimestampNs(100)).is_empty());
    assert!(m_win0.on_reject(TimestampNs(100)).is_empty());
    // Timestamp advances -> count resets to 1.
    assert!(m_win0.on_reject(TimestampNs(101)).is_empty());
    // Backward timestamp clamps to 101 -> increments to 2, then 3 -> trips.
    assert!(m_win0.on_reject(TimestampNs(50)).is_empty());
    assert_halted_reject_burst(&m_win0.on_reject(TimestampNs(101)));
}

#[test]
fn issue71_reject_burst_bucketed_high_limit_10000() {
    let window_ns = 60_000_000_000_u64;
    let mut monitor = RiskMonitor::new(monitor_cfg(Some(10_000), window_ns), 0, TimestampNs(0));

    // Boundary burst across 60s: 1 at t=0 (expired at 60.1s), 9998 at t=59.9s, 2 at t=60.1s -> trips on 2nd.
    assert!(monitor.on_reject(TimestampNs(0)).is_empty());
    for _ in 0..9_998 {
        assert!(monitor.on_reject(TimestampNs(59_900_000_000)).is_empty());
    }
    assert!(monitor.on_reject(TimestampNs(60_100_000_000)).is_empty());
    assert_eq!(monitor.current_mode(), KillSwitchMode::Active);
    let actions = monitor.on_reject(TimestampNs(60_100_000_000));
    assert_halted_reject_burst(&actions);
    assert_eq!(monitor.current_mode(), KillSwitchMode::Halted);

    // Exact expiry check at t = 60_000_000_000 (0 + 60s <= 60s expires t=0).
    let mut m_exp = RiskMonitor::new(monitor_cfg(Some(10_000), window_ns), 0, TimestampNs(0));
    for _ in 0..9_999 {
        assert!(m_exp.on_reject(TimestampNs(0)).is_empty());
    }
    let t_expired = TimestampNs(60_000_000_000);
    for _ in 0..9_999 {
        assert!(m_exp.on_reject(t_expired).is_empty());
    }
    assert_eq!(m_exp.current_mode(), KillSwitchMode::Active);
    assert_halted_reject_burst(&m_exp.on_reject(t_expired));
    assert_eq!(m_exp.current_mode(), KillSwitchMode::Halted);

    // Edge case: limit > 4096 with tiny window_ns < 64 works without error/panic.
    let mut m_tiny = RiskMonitor::new(monitor_cfg(Some(10_000), 10), 0, TimestampNs(0));
    for _ in 0..9_999 {
        assert!(m_tiny.on_reject(TimestampNs(5)).is_empty());
    }
    assert_halted_reject_burst(&m_tiny.on_reject(TimestampNs(5)));
}

#[cfg(feature = "serde")]
#[test]
fn issue71_risk_monitor_serde_roundtrip() {
    use core::fmt;
    use serde::de::{self, IntoDeserializer, SeqAccess, Visitor};
    use serde::ser::{
        self, SerializeMap, SerializeSeq, SerializeStruct, SerializeTuple, SerializeTupleStruct,
        SerializeTupleVariant,
    };
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone)]
    enum Val {
        Bool(bool),
        I8(i8),
        I16(i16),
        I32(i32),
        I64(i64),
        I128(i128),
        U8(u8),
        U16(u16),
        U32(u32),
        U64(u64),
        U128(u128),
        Str(String),
        Option(Option<Box<Val>>),
        Unit,
        UnitVariant(String),
        NewtypeVariant(String, Box<Val>),
        Seq(Vec<Val>),
    }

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

    struct ValSer;
    struct SeqBuf(Vec<Val>);
    struct VariantBuf(String, Vec<Val>);
    struct RejectMap;

    impl ser::Serializer for ValSer {
        type Ok = Val;
        type Error = SerErr;
        type SerializeSeq = SeqBuf;
        type SerializeTuple = SeqBuf;
        type SerializeTupleStruct = SeqBuf;
        type SerializeTupleVariant = VariantBuf;
        type SerializeMap = RejectMap;
        type SerializeStruct = SeqBuf;
        type SerializeStructVariant = VariantBuf;

        fn serialize_bool(self, v: bool) -> Result<Val, SerErr> {
            Ok(Val::Bool(v))
        }
        fn serialize_i8(self, v: i8) -> Result<Val, SerErr> {
            Ok(Val::I8(v))
        }
        fn serialize_i16(self, v: i16) -> Result<Val, SerErr> {
            Ok(Val::I16(v))
        }
        fn serialize_i32(self, v: i32) -> Result<Val, SerErr> {
            Ok(Val::I32(v))
        }
        fn serialize_i64(self, v: i64) -> Result<Val, SerErr> {
            Ok(Val::I64(v))
        }
        fn serialize_i128(self, v: i128) -> Result<Val, SerErr> {
            Ok(Val::I128(v))
        }
        fn serialize_u8(self, v: u8) -> Result<Val, SerErr> {
            Ok(Val::U8(v))
        }
        fn serialize_u16(self, v: u16) -> Result<Val, SerErr> {
            Ok(Val::U16(v))
        }
        fn serialize_u32(self, v: u32) -> Result<Val, SerErr> {
            Ok(Val::U32(v))
        }
        fn serialize_u64(self, v: u64) -> Result<Val, SerErr> {
            Ok(Val::U64(v))
        }
        fn serialize_u128(self, v: u128) -> Result<Val, SerErr> {
            Ok(Val::U128(v))
        }
        fn serialize_f32(self, _: f32) -> Result<Val, SerErr> {
            Err(SerErr("f32 unused".into()))
        }
        fn serialize_f64(self, _: f64) -> Result<Val, SerErr> {
            Err(SerErr("f64 unused".into()))
        }
        fn serialize_char(self, c: char) -> Result<Val, SerErr> {
            Ok(Val::Str(c.to_string()))
        }
        fn serialize_str(self, s: &str) -> Result<Val, SerErr> {
            Ok(Val::Str(s.to_owned()))
        }
        fn serialize_bytes(self, _: &[u8]) -> Result<Val, SerErr> {
            Err(SerErr("bytes unused".into()))
        }
        fn serialize_none(self) -> Result<Val, SerErr> {
            Ok(Val::Option(None))
        }
        fn serialize_some<T: ?Sized + Serialize>(self, v: &T) -> Result<Val, SerErr> {
            Ok(Val::Option(Some(Box::new(v.serialize(ValSer)?))))
        }
        fn serialize_unit(self) -> Result<Val, SerErr> {
            Ok(Val::Unit)
        }
        fn serialize_unit_struct(self, _: &'static str) -> Result<Val, SerErr> {
            Ok(Val::Unit)
        }
        fn serialize_unit_variant(
            self,
            _: &'static str,
            _idx: u32,
            variant: &'static str,
        ) -> Result<Val, SerErr> {
            Ok(Val::UnitVariant(variant.to_owned()))
        }
        fn serialize_newtype_struct<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            v: &T,
        ) -> Result<Val, SerErr> {
            v.serialize(ValSer)
        }
        fn serialize_newtype_variant<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            _idx: u32,
            variant: &'static str,
            v: &T,
        ) -> Result<Val, SerErr> {
            Ok(Val::NewtypeVariant(
                variant.to_owned(),
                Box::new(v.serialize(ValSer)?),
            ))
        }
        fn serialize_seq(self, _: Option<usize>) -> Result<SeqBuf, SerErr> {
            Ok(SeqBuf(Vec::new()))
        }
        fn serialize_tuple(self, _: usize) -> Result<SeqBuf, SerErr> {
            Ok(SeqBuf(Vec::new()))
        }
        fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<SeqBuf, SerErr> {
            Ok(SeqBuf(Vec::new()))
        }
        fn serialize_tuple_variant(
            self,
            _: &'static str,
            _idx: u32,
            variant: &'static str,
            _: usize,
        ) -> Result<VariantBuf, SerErr> {
            Ok(VariantBuf(variant.to_owned(), Vec::new()))
        }
        fn serialize_map(self, _: Option<usize>) -> Result<RejectMap, SerErr> {
            Err(SerErr("map unsupported".into()))
        }
        fn serialize_struct(self, _: &'static str, _: usize) -> Result<SeqBuf, SerErr> {
            Ok(SeqBuf(Vec::new()))
        }
        fn serialize_struct_variant(
            self,
            _: &'static str,
            _idx: u32,
            variant: &'static str,
            _: usize,
        ) -> Result<VariantBuf, SerErr> {
            Ok(VariantBuf(variant.to_owned(), Vec::new()))
        }
    }

    impl SerializeSeq for SeqBuf {
        type Ok = Val;
        type Error = SerErr;
        fn serialize_element<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), SerErr> {
            self.0.push(v.serialize(ValSer)?);
            Ok(())
        }
        fn end(self) -> Result<Val, SerErr> {
            Ok(Val::Seq(self.0))
        }
    }
    impl SerializeTuple for SeqBuf {
        type Ok = Val;
        type Error = SerErr;
        fn serialize_element<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), SerErr> {
            self.0.push(v.serialize(ValSer)?);
            Ok(())
        }
        fn end(self) -> Result<Val, SerErr> {
            Ok(Val::Seq(self.0))
        }
    }
    impl SerializeTupleStruct for SeqBuf {
        type Ok = Val;
        type Error = SerErr;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), SerErr> {
            self.0.push(v.serialize(ValSer)?);
            Ok(())
        }
        fn end(self) -> Result<Val, SerErr> {
            Ok(Val::Seq(self.0))
        }
    }
    impl SerializeStruct for SeqBuf {
        type Ok = Val;
        type Error = SerErr;
        fn serialize_field<T: ?Sized + Serialize>(
            &mut self,
            _: &'static str,
            v: &T,
        ) -> Result<(), SerErr> {
            self.0.push(v.serialize(ValSer)?);
            Ok(())
        }
        fn end(self) -> Result<Val, SerErr> {
            Ok(Val::Seq(self.0))
        }
    }
    impl SerializeTupleVariant for VariantBuf {
        type Ok = Val;
        type Error = SerErr;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), SerErr> {
            self.1.push(v.serialize(ValSer)?);
            Ok(())
        }
        fn end(self) -> Result<Val, SerErr> {
            Ok(Val::NewtypeVariant(self.0, Box::new(Val::Seq(self.1))))
        }
    }
    impl ser::SerializeStructVariant for VariantBuf {
        type Ok = Val;
        type Error = SerErr;
        fn serialize_field<T: ?Sized + Serialize>(
            &mut self,
            _: &'static str,
            v: &T,
        ) -> Result<(), SerErr> {
            self.1.push(v.serialize(ValSer)?);
            Ok(())
        }
        fn end(self) -> Result<Val, SerErr> {
            Ok(Val::NewtypeVariant(self.0, Box::new(Val::Seq(self.1))))
        }
    }
    impl SerializeMap for RejectMap {
        type Ok = Val;
        type Error = SerErr;
        fn serialize_key<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), SerErr> {
            Err(SerErr("map key unsupported".into()))
        }
        fn serialize_value<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), SerErr> {
            Err(SerErr("map val unsupported".into()))
        }
        fn end(self) -> Result<Val, SerErr> {
            Err(SerErr("map unsupported".into()))
        }
    }

    struct ValDe(Val);
    struct SeqDe(std::vec::IntoIter<Val>);
    struct EnumDe(String, Option<Val>);

    impl<'de> SeqAccess<'de> for SeqDe {
        type Error = SerErr;
        fn next_element_seed<T: de::DeserializeSeed<'de>>(
            &mut self,
            seed: T,
        ) -> Result<Option<T::Value>, SerErr> {
            match self.0.next() {
                Some(v) => seed.deserialize(ValDe(v)).map(Some),
                None => Ok(None),
            }
        }
    }
    impl<'de> de::VariantAccess<'de> for EnumDe {
        type Error = SerErr;
        fn unit_variant(self) -> Result<(), SerErr> {
            Ok(())
        }
        fn newtype_variant_seed<T: de::DeserializeSeed<'de>>(
            self,
            seed: T,
        ) -> Result<T::Value, SerErr> {
            seed.deserialize(ValDe(
                self.1.ok_or_else(|| SerErr("missing payload".into()))?,
            ))
        }
        fn tuple_variant<V: Visitor<'de>>(self, _: usize, visitor: V) -> Result<V::Value, SerErr> {
            match self.1 {
                Some(Val::Seq(items)) => visitor.visit_seq(SeqDe(items.into_iter())),
                _ => Err(SerErr("expected seq".into())),
            }
        }
        fn struct_variant<V: Visitor<'de>>(
            self,
            _: &'static [&'static str],
            visitor: V,
        ) -> Result<V::Value, SerErr> {
            match self.1 {
                Some(Val::Seq(items)) => visitor.visit_seq(SeqDe(items.into_iter())),
                _ => Err(SerErr("expected seq".into())),
            }
        }
    }
    impl<'de> de::EnumAccess<'de> for EnumDe {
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
    impl<'de> de::Deserializer<'de> for ValDe {
        type Error = SerErr;
        fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
            match self.0 {
                Val::Bool(v) => visitor.visit_bool(v),
                Val::I8(v) => visitor.visit_i8(v),
                Val::I16(v) => visitor.visit_i16(v),
                Val::I32(v) => visitor.visit_i32(v),
                Val::I64(v) => visitor.visit_i64(v),
                Val::I128(v) => visitor.visit_i128(v),
                Val::U8(v) => visitor.visit_u8(v),
                Val::U16(v) => visitor.visit_u16(v),
                Val::U32(v) => visitor.visit_u32(v),
                Val::U64(v) => visitor.visit_u64(v),
                Val::U128(v) => visitor.visit_u128(v),
                Val::Str(v) => visitor.visit_string(v),
                Val::Unit => visitor.visit_unit(),
                Val::Seq(v) => visitor.visit_seq(SeqDe(v.into_iter())),
                Val::Option(_) | Val::UnitVariant(_) | Val::NewtypeVariant(_, _) => {
                    Err(SerErr("use typed deserialize".into()))
                }
            }
        }
        fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
            match self.0 {
                Val::Option(None) => visitor.visit_none(),
                Val::Option(Some(v)) => visitor.visit_some(ValDe(*v)),
                _ => Err(SerErr("expected option".into())),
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
                Val::UnitVariant(name) => visitor.visit_enum(EnumDe(name, None)),
                Val::NewtypeVariant(name, payload) => {
                    visitor.visit_enum(EnumDe(name, Some(*payload)))
                }
                _ => Err(SerErr("expected enum".into())),
            }
        }
        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
            bytes byte_buf unit unit_struct seq tuple tuple_struct map struct identifier ignored_any
        }
    }

    let roundtrip = |m: &RiskMonitor| -> RiskMonitor {
        let encoded = m.serialize(ValSer).unwrap();
        RiskMonitor::deserialize(ValDe(encoded)).unwrap()
    };

    // 1) Uninitialized window roundtrip.
    let m_uninit = RiskMonitor::new(monitor_cfg(Some(5), 60_000_000_000), 1_000, TimestampNs(0));
    assert_eq!(m_uninit, roundtrip(&m_uninit));

    // 2) Ring window roundtrip preserves in-flight count.
    let mut m_ring = RiskMonitor::new(monitor_cfg(Some(5), 60_000_000_000), 0, TimestampNs(0));
    for i in 0..4 {
        assert!(m_ring.on_reject(TimestampNs(i * 1_000_000)).is_empty());
    }
    let mut m_ring_de = roundtrip(&m_ring);
    assert_eq!(m_ring, m_ring_de);
    assert_halted_reject_burst(&m_ring_de.on_reject(TimestampNs(5_000_000)));

    // 3) Bucketed window roundtrip preserves in-flight count.
    let mut m_bkt = RiskMonitor::new(monitor_cfg(Some(5_000), 60_000_000_000), 0, TimestampNs(0));
    for _ in 0..4_999 {
        assert!(m_bkt.on_reject(TimestampNs(10_000_000_000)).is_empty());
    }
    let mut m_bkt_de = roundtrip(&m_bkt);
    assert_eq!(m_bkt, m_bkt_de);
    assert_halted_reject_burst(&m_bkt_de.on_reject(TimestampNs(10_000_000_000)));
}

fn scenario_cfg(num_scenarios: usize) -> DenseScenarioConfig {
    DenseScenarioConfig {
        cash_dp: 8,
        product_scale_k: 16,
        num_scenarios,
        short_option_floor_bps: 100,
        linear_floor_bps: 100,
        fee_treatment: FeeTreatment::RestingFeesIncluded,
        grid_moves_bps: (0..num_scenarios)
            .map(|i| -500 + (i as i32) * 100)
            .collect(),
    }
}

#[test]
fn issue72_evaluate_portfolio_b_exact_reproducer_atomic_on_error() {
    // Reproducer from #72: S = 2, cache holding legs [500, 700] and one order with d_adm 900.
    let mut slab = DenseScenarioCache::new(scenario_cfg(2)).unwrap();
    let initial_b = slab
        .evaluate_portfolio_b(&[500, 700], &[0, 0], &[900], 0, 0)
        .unwrap();
    assert_eq!(initial_b, 900);
    assert_eq!(slab.current_b().unwrap(), 900);

    // Fail in second scenario of leg chunk with 2^100: slab MUST remain [500, 700] with d_adm 900.
    let err = slab
        .evaluate_portfolio_b(&[1_000, 1_i128 << 100], &[], &[], 0, 0)
        .unwrap_err();
    assert_eq!(err, RiskError::ArithmeticOverflow);
    assert_eq!(slab.current_b().unwrap(), 900);
    // Verify slab values [500, 700] and d_adm = 900 were untouched.
    assert_eq!(
        slab.evaluate_candidate_delta(&[0, 0], 0, 0, 0).unwrap(),
        900
    );
    assert_eq!(
        slab.evaluate_candidate_delta(&[0, 300], 0, 0, 0).unwrap(),
        1_000
    );
    assert_eq!(
        slab.evaluate_candidate_delta(&[600, 0], 0, 0, 0).unwrap(),
        1_100
    );
}

#[test]
fn issue72_evaluate_portfolio_b_atomic_on_every_error_path() {
    let mut slab = DenseScenarioCache::new(scenario_cfg(2)).unwrap();
    // Seed state: legs [200, 500], order [100, 50] => portfolio_r_s = [300, 550],
    // d_adm = 400, short_option_floor = 30, linear_floor = 20 => current_b = 550 + 30 + 20 = 600.
    assert_eq!(
        slab.evaluate_portfolio_b(&[200, 500], &[100, 50], &[400], 30, 20)
            .unwrap(),
        600
    );

    let verify_unchanged = |s: &DenseScenarioCache| {
        assert_eq!(s.current_b().unwrap(), 600);
        // Probe s0 (+300 -> 600 + 30 + 20 = 650) and s1 (+100 -> 650 + 30 + 20 = 700)
        // and d_adm (+200 -> 600 + 30 + 20 = 650) to prove exact state preservation.
        assert_eq!(s.evaluate_candidate_delta(&[300, 0], 0, 0, 0).unwrap(), 650);
        assert_eq!(s.evaluate_candidate_delta(&[0, 100], 0, 0, 0).unwrap(), 700);
        assert_eq!(s.evaluate_candidate_delta(&[0, 0], 200, 0, 0).unwrap(), 650);
    };

    // 1. Stride mismatch on legs & orders.
    assert_eq!(
        slab.evaluate_portfolio_b(&[100], &[], &[], 0, 0)
            .unwrap_err(),
        RiskError::InvalidInput(
            "scenario vector length must be a multiple of num_scenarios stride S"
        )
    );
    verify_unchanged(&slab);
    assert_eq!(
        slab.evaluate_portfolio_b(&[100, 200], &[10], &[], 0, 0)
            .unwrap_err(),
        RiskError::InvalidInput(
            "scenario vector length must be a multiple of num_scenarios stride S"
        )
    );
    verify_unchanged(&slab);

    // 2. Leg chunk overflow (>= 2^96 individual and cumulative sum).
    assert_eq!(
        slab.evaluate_portfolio_b(&[1_000, 1_i128 << 95, 2_000, 1_i128 << 95], &[], &[], 0, 0)
            .unwrap_err(),
        RiskError::ArithmeticOverflow
    );
    verify_unchanged(&slab);

    // 3. Order chunk overflow after valid leg chunks succeeded.
    assert_eq!(
        slab.evaluate_portfolio_b(&[1_000, 2_000], &[50, (1_i128 << 96) - 2_000], &[], 0, 0)
            .unwrap_err(),
        RiskError::ArithmeticOverflow
    );
    verify_unchanged(&slab);

    // 4. d_adm overflow after valid leg & order chunks succeeded.
    assert_eq!(
        slab.evaluate_portfolio_b(&[1_000, 2_000], &[50, 60], &[100, i128::MAX], 0, 0)
            .unwrap_err(),
        RiskError::ArithmeticOverflow
    );
    verify_unchanged(&slab);

    // 5. short_option_floor addition overflow.
    assert_eq!(
        slab.evaluate_portfolio_b(&[1_000, 2_000], &[50, 60], &[100], i128::MAX, 0)
            .unwrap_err(),
        RiskError::ArithmeticOverflow
    );
    verify_unchanged(&slab);

    // 6. linear_floor addition overflow (after base + short_option_floor succeeded).
    assert_eq!(
        slab.evaluate_portfolio_b(&[1_000, 2_000], &[50, 60], &[100], 10, i128::MAX - 2_060)
            .unwrap_err(),
        RiskError::ArithmeticOverflow
    );
    verify_unchanged(&slab);

    // 7. Subsequent valid call succeeds cleanly (scratch_r_s properly zeroed).
    assert_eq!(
        slab.evaluate_portfolio_b(&[400, 100], &[50, 50], &[300], 10, 5)
            .unwrap(),
        465
    );
    assert_eq!(slab.current_b().unwrap(), 465);
}

#[cfg(feature = "margin")]
mod margin_r3_01_tests {
    use risk_rs::{
        AccountId, FeeTreatment, FillSubsetSemantics, IncrementalAccountCache, InstrumentId,
        InstrumentKind, LinearMarginTier, LinearTierTable, MarginOracle, MarginQuery,
        MarginRsOracle, NewOrderInput, PositionEntry, RestingOrderExposure, RiskError, Side,
        ZeroFeeModel,
    };

    #[test]
    fn issue16_r3_01_exact_failing_scenarios() {
        let tiers = [LinearMarginTier {
            floor_notional: 0,
            im_bps: 333,
            mm_bps: 111,
        }];
        let table = LinearTierTable::new(tiers.to_vec(), 1).unwrap();
        let oracle =
            MarginRsOracle::new_with_quantum(tiers, 0, 1, FillSubsetSemantics::WorstCaseFillSubset)
                .unwrap();

        // Case 1: 10 lots, mark 1000, mult 1 * 2/3 -> IM=222, MM=74 exactly.
        let p1 = [PositionEntry {
            instrument_id: InstrumentId(1),
            kind: InstrumentKind::LinearFutureOrPerp,
            position_lots: 10,
            basis_quanta: 0,
            mark_price_ticks: 1_000,
            index_price_ticks: 1_000,
            lot_size: 1,
            contract_num: 2,
            contract_den: 3,
            tick_size: 1,
        }];
        let t1 = table.margin_for_lots(10, 1_000, 1, 2, 3).unwrap();
        let r1 = oracle
            .evaluate_margin(&MarginQuery {
                account: AccountId(1),
                collateral_quanta: 0,
                fee_treatment: FeeTreatment::RestingFeesIncluded,
                positions: &p1,
                resting_orders: &[],
                candidate: None,
                ..MarginQuery::default()
            })
            .unwrap();
        assert_eq!(t1, (222, 74));
        assert_eq!(
            (r1.initial_margin_positions_only, r1.maintenance_margin),
            t1
        );

        // Case 2: 1000 lots, mark 1000, mult 1 * 5/12 -> IM=13875, MM=4625 exactly.
        let p2 = [PositionEntry {
            instrument_id: InstrumentId(2),
            kind: InstrumentKind::LinearFutureOrPerp,
            position_lots: 1_000,
            basis_quanta: 0,
            mark_price_ticks: 1_000,
            index_price_ticks: 1_000,
            lot_size: 1,
            contract_num: 5,
            contract_den: 12,
            tick_size: 1,
        }];
        let t2 = table.margin_for_lots(1_000, 1_000, 1, 5, 12).unwrap();
        let r2 = oracle
            .evaluate_margin(&MarginQuery {
                account: AccountId(1),
                collateral_quanta: 0,
                fee_treatment: FeeTreatment::RestingFeesIncluded,
                positions: &p2,
                resting_orders: &[],
                candidate: None,
                ..MarginQuery::default()
            })
            .unwrap();
        assert_eq!(t2, (13_875, 4_625));
        assert_eq!(
            (r2.initial_margin_positions_only, r2.maintenance_margin),
            t2
        );
    }

    #[test]
    fn issue16_r3_01_29400_case_differential_vs_linear_tier_table() {
        let single_tier = vec![LinearMarginTier {
            floor_notional: 0,
            im_bps: 333,
            mm_bps: 111,
        }];
        let three_tiers = vec![
            LinearMarginTier {
                floor_notional: 0,
                im_bps: 333,
                mm_bps: 111,
            },
            LinearMarginTier {
                floor_notional: 1_000,
                im_bps: 777,
                mm_bps: 333,
            },
            LinearMarginTier {
                floor_notional: 25_000,
                im_bps: 1_500,
                mm_bps: 750,
            },
        ];

        let cqs = [1_u128, 10, 100];
        let tier_sets = [&single_tier, &three_tiers];
        let cash_dps = [0_u32, 2, 6];
        // 10 (lot_size, contract_num, contract_den) tuples covering:
        // - exact multiplier (scale % den == 0)
        // - exact notional ((lots * mark * scale) % den == 0)
        // - inexact fractional contract_den (2/3, 5/12, 1/7, 4/7, 5/9, 7/11, 1/13)
        let mults: [(u128, u128, u128); 10] = [
            (1, 1, 1),  // exact multiplier
            (2, 3, 2),  // exact multiplier (6 % 2 == 0)
            (1, 1, 2),  // exact notional when lots or mark even
            (1, 2, 3),  // 2/3
            (1, 5, 12), // 5/12
            (1, 1, 7),  // 1/7
            (3, 4, 7),  // 12/7
            (2, 5, 9),  // 10/9
            (1, 7, 11), // 7/11
            (1, 1, 13), // 1/13
        ];
        let lots_grid: [i64; 7] = [-1_000, -17, -1, 1, 7, 10, 1_000];
        let marks_grid: [u128; 7] = [1, 3, 17, 100, 333, 1_000, 12_345];
        let lot_mults: [u128; 10] = [1, 2, 3, 4, 5, 6, 7, 10, 12, 15];

        // Pre-build (table, oracle) pairs per (cash_dp, cq, tier_set).
        let mut pairs = Vec::new();
        for &dp in &cash_dps {
            for &cq in &cqs {
                for &ts in &tier_sets {
                    let table = LinearTierTable::new(ts.clone(), cq).unwrap();
                    let oracle = MarginRsOracle::new_with_quantum(
                        ts.as_slice(),
                        dp,
                        cq,
                        FillSubsetSemantics::WorstCaseFillSubset,
                    )
                    .unwrap();
                    pairs.push((dp, cq, table, oracle));
                }
            }
        }

        // Part A: exact 29,400-case differential grid (3 cq * 2 tier_sets * 10 mults * 7 lots * 7 marks * 10 lot_mults),
        // cycling cash_dp in [0, 2, 6] across every combination, tracking all three branches.
        let mut total_cases = 0_usize;
        let mut exact_mult_cases = 0_usize;
        let mut exact_notional_cases = 0_usize;
        let mut fractional_cases = 0_usize;
        let mut mismatches = 0_usize;

        for (cq_idx, &_cq) in cqs.iter().enumerate() {
            for (tier_idx, _) in tier_sets.iter().enumerate() {
                for (lm_idx, &lm) in lot_mults.iter().enumerate() {
                    let dp_idx = (cq_idx + tier_idx + lm_idx) % cash_dps.len();
                    let pair_idx = dp_idx * (cqs.len() * tier_sets.len())
                        + cq_idx * tier_sets.len()
                        + tier_idx;
                    let (_, _, table, oracle) = &pairs[pair_idx];
                    for &(base_ls, cnum, cden) in &mults {
                        let ls = base_ls * lm;
                        let scale = ls * cnum;
                        for &lots in &lots_grid {
                            for &mark in &marks_grid {
                                total_cases += 1;
                                if scale % cden == 0 {
                                    exact_mult_cases += 1;
                                } else if (u128::from(lots.unsigned_abs()) * mark * scale) % cden
                                    == 0
                                {
                                    exact_notional_cases += 1;
                                } else {
                                    fractional_cases += 1;
                                }

                                let expected = table
                                    .margin_for_lots(i128::from(lots), mark, ls, cnum, cden)
                                    .unwrap();
                                let pos = [PositionEntry {
                                    instrument_id: InstrumentId(1),
                                    kind: InstrumentKind::LinearFutureOrPerp,
                                    position_lots: lots,
                                    basis_quanta: 0,
                                    mark_price_ticks: mark,
                                    index_price_ticks: mark,
                                    lot_size: ls,
                                    contract_num: cnum,
                                    contract_den: cden,
                                    tick_size: 1,
                                }];
                                let got = oracle
                                    .evaluate_margin(&MarginQuery {
                                        account: AccountId(1),
                                        collateral_quanta: 0,
                                        fee_treatment: FeeTreatment::RestingFeesIncluded,
                                        positions: &pos,
                                        resting_orders: &[],
                                        candidate: None,
                                        ..MarginQuery::default()
                                    })
                                    .unwrap();
                                if (got.initial_margin_positions_only, got.maintenance_margin)
                                    != expected
                                {
                                    mismatches += 1;
                                }
                            }
                        }
                    }
                }
            }
        }

        assert_eq!(total_cases, 29_400);
        assert!(exact_mult_cases > 0);
        assert!(exact_notional_cases > 0);
        assert!(fractional_cases > 0);
        assert_eq!(mismatches, 0);

        // Part B: exhaustive cross-product across ALL (cash_dp in [0,2,6], cq in [1,10,100],
        // single & 3-tier, 10 mults, 7 lots, 7 marks) = 8,820 additional cases.
        let mut dp_cases = 0_usize;
        for (_, _, table, oracle) in &pairs {
            for &(ls, cnum, cden) in &mults {
                for &lots in &lots_grid {
                    for &mark in &marks_grid {
                        dp_cases += 1;
                        let expected = table
                            .margin_for_lots(i128::from(lots), mark, ls, cnum, cden)
                            .unwrap();
                        let pos = [PositionEntry {
                            instrument_id: InstrumentId(1),
                            kind: InstrumentKind::LinearFutureOrPerp,
                            position_lots: lots,
                            basis_quanta: 0,
                            mark_price_ticks: mark,
                            index_price_ticks: mark,
                            lot_size: ls,
                            contract_num: cnum,
                            contract_den: cden,
                            tick_size: 1,
                        }];
                        let got = oracle
                            .evaluate_margin(&MarginQuery {
                                account: AccountId(1),
                                collateral_quanta: 0,
                                fee_treatment: FeeTreatment::RestingFeesIncluded,
                                positions: &pos,
                                resting_orders: &[],
                                candidate: None,
                                ..MarginQuery::default()
                            })
                            .unwrap();
                        assert_eq!(
                            (got.initial_margin_positions_only, got.maintenance_margin),
                            expected
                        );
                    }
                }
            }
        }
        assert_eq!(dp_cases, 8_820);
    }

    #[test]
    fn issue16_cache_vs_oracle_parity_with_orders_and_fractional_dens() {
        let tiers = vec![
            LinearMarginTier {
                floor_notional: 0,
                im_bps: 333,
                mm_bps: 111,
            },
            LinearMarginTier {
                floor_notional: 5_000,
                im_bps: 777,
                mm_bps: 333,
            },
        ];

        for &semantics in &[
            FillSubsetSemantics::WorstCaseFillSubset,
            FillSubsetSemantics::AllOrdersFilled,
        ] {
            let fee = match semantics {
                FillSubsetSemantics::WorstCaseFillSubset => FeeTreatment::RestingFeesIncluded,
                FillSubsetSemantics::AllOrdersFilled => FeeTreatment::Adr0014,
            };
            for &cq in &[1_u128, 10, 100] {
                for &(cnum, cden) in &[(2_u128, 3_u128), (5, 12), (1, 7)] {
                    let table = LinearTierTable::new(tiers.clone(), cq).unwrap();
                    let oracle =
                        MarginRsOracle::new_with_quantum(&tiers, 0, cq, semantics).unwrap();
                    let mut cache =
                        IncrementalAccountCache::new(AccountId(1), semantics, fee, table).unwrap();

                    let pos = [PositionEntry {
                        instrument_id: InstrumentId(7),
                        kind: InstrumentKind::LinearFutureOrPerp,
                        position_lots: 10,
                        basis_quanta: 0,
                        mark_price_ticks: 1_000,
                        index_price_ticks: 1_000,
                        lot_size: 1,
                        contract_num: cnum,
                        contract_den: cden,
                        tick_size: 1,
                    }];
                    let cand = NewOrderInput {
                        instrument_id: InstrumentId(7),
                        kind: InstrumentKind::LinearFutureOrPerp,
                        side: Side::Buy,
                        qty_lots: 5,
                        limit_price_ticks: 1_010,
                        lot_size: 1,
                        contract_num: cnum,
                        contract_den: cden,
                        mark_price_ticks: 1_000,
                        index_price_ticks: 1_000,
                        tick_size: 1,
                        is_cancel: false,
                        reduce_only: false,
                        trigger: false,
                    };
                    cache.rebuild(&pos, &[], 0);
                    let (_, _, cache_req) = cache
                        .evaluate_candidate(1_000_000, &pos, &[], &cand, &ZeroFeeModel, None)
                        .unwrap();
                    let (_, _, cache_req_oracle) = cache
                        .evaluate_candidate(
                            1_000_000,
                            &pos,
                            &[],
                            &cand,
                            &ZeroFeeModel,
                            Some(&oracle),
                        )
                        .unwrap();

                    let (fl, rl, res, _, _) = risk_rs::compute_order_risk_terms(
                        cand.instrument_id,
                        cand.kind,
                        cand.side,
                        cand.qty_lots,
                        cand.limit_price_ticks,
                        cand.mark_price_ticks,
                        cand.index_price_ticks,
                        cand.lot_size,
                        cand.contract_num,
                        cand.contract_den,
                        cq,
                        fee,
                        &ZeroFeeModel,
                    )
                    .unwrap();
                    let cand_rest = RestingOrderExposure {
                        instrument_id: cand.instrument_id,
                        kind: cand.kind,
                        side: cand.side,
                        qty_lots: cand.qty_lots,
                        limit_price_ticks: cand.limit_price_ticks,
                        mark_price_ticks: cand.mark_price_ticks,
                        index_price_ticks: cand.index_price_ticks,
                        lot_size: cand.lot_size,
                        contract_num: cand.contract_num,
                        contract_den: cand.contract_den,
                        tick_size: cand.tick_size,
                        frag_loss_quanta: fl,
                        raw_loss_quanta: rl,
                        res_excluded: false,
                        res_quanta: res,
                    };
                    let oracle_res = oracle
                        .evaluate_margin(&MarginQuery {
                            account: AccountId(1),
                            collateral_quanta: 1_000_000,
                            fee_treatment: fee,
                            positions: &pos,
                            resting_orders: &[cand_rest],
                            candidate: Some(&cand),
                            ..MarginQuery::default()
                        })
                        .unwrap();
                    assert_eq!(cache_req, oracle_res.required_with_orders);
                    assert_eq!(cache_req_oracle, oracle_res.required_with_orders);
                }
            }
        }
    }

    #[test]
    fn issue16_warm_calls_and_no_panic_overflow_guards() {
        let tiers = [
            LinearMarginTier {
                floor_notional: 0,
                im_bps: 333,
                mm_bps: 111,
            },
            LinearMarginTier {
                floor_notional: 500,
                im_bps: 1_000,
                mm_bps: 500,
            },
        ];

        // cash_dp = 29 rejected cleanly.
        assert_eq!(
            MarginRsOracle::new(&tiers, 29, FillSubsetSemantics::WorstCaseFillSubset).unwrap_err(),
            RiskError::InvalidConfig("MarginRsOracle cash_dp must be <= 28")
        );

        // floor >= 2^96 rejected cleanly without panic.
        let big_floor = [
            LinearMarginTier {
                floor_notional: 0,
                im_bps: 333,
                mm_bps: 111,
            },
            LinearMarginTier {
                floor_notional: 1_u128 << 100,
                im_bps: 1_000,
                mm_bps: 500,
            },
        ];
        assert_eq!(
            MarginRsOracle::new(&big_floor, 0, FillSubsetSemantics::WorstCaseFillSubset)
                .unwrap_err(),
            RiskError::ArithmeticOverflow
        );

        // mark >= 2^96 rejected cleanly without panic.
        let oracle_0 =
            MarginRsOracle::new(&tiers, 0, FillSubsetSemantics::WorstCaseFillSubset).unwrap();
        let huge_mark_pos = [PositionEntry {
            instrument_id: InstrumentId(1),
            kind: InstrumentKind::LinearFutureOrPerp,
            position_lots: 1,
            basis_quanta: 0,
            mark_price_ticks: 1_u128 << 100,
            index_price_ticks: 1_u128 << 100,
            lot_size: 1,
            contract_num: 2,
            contract_den: 3,
            tick_size: 1,
        }];
        assert_eq!(
            oracle_0
                .evaluate_margin(&MarginQuery {
                    account: AccountId(1),
                    collateral_quanta: 0,
                    fee_treatment: FeeTreatment::RestingFeesIncluded,
                    positions: &huge_mark_pos,
                    resting_orders: &[],
                    candidate: None,
                    ..MarginQuery::default()
                })
                .unwrap_err(),
            RiskError::ArithmeticOverflow
        );

        // Warm-path repeated calls (including U768 wide path at cash_dp = 18 with fractional den)
        // execute deterministically with pre-allocated scratch buffers.
        let oracle_18 = MarginRsOracle::new_with_quantum(
            tiers,
            18,
            100,
            FillSubsetSemantics::WorstCaseFillSubset,
        )
        .unwrap();
        let table_18 = LinearTierTable::new(tiers.to_vec(), 100).unwrap();
        let wide_pos = [PositionEntry {
            instrument_id: InstrumentId(1),
            kind: InstrumentKind::LinearFutureOrPerp,
            position_lots: 7,
            basis_quanta: 0,
            mark_price_ticks: 1_000_000_000_000_000_001,
            index_price_ticks: 1_000_000_000_000_000_001,
            lot_size: 100_000_000_000,
            contract_num: 5,
            contract_den: 12,
            tick_size: 1,
        }];
        let expected_wide = table_18
            .margin_for_lots(7, 1_000_000_000_000_000_001, 100_000_000_000, 5, 12)
            .unwrap();
        for _ in 0..1_000 {
            let res = oracle_18
                .evaluate_margin(&MarginQuery {
                    account: AccountId(1),
                    collateral_quanta: 0,
                    fee_treatment: FeeTreatment::RestingFeesIncluded,
                    positions: &wide_pos,
                    resting_orders: &[],
                    candidate: None,
                    ..MarginQuery::default()
                })
                .unwrap();
            assert_eq!(
                (res.initial_margin_positions_only, res.maintenance_margin),
                expected_wide
            );
        }
    }
}
