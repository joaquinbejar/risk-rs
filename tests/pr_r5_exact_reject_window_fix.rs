//! Regression test suite for R5 exact sliding reject window (`#77`):
//! - Exact `#77` reproducer (`limit = 4_097`, `window_ns = 1_024`)
//! - Exact half-open boundary semantics (`oldest + window_ns <= effective_now` expires)
//! - Differential equivalence of `RiskMonitor::on_reject` (`limit = 4_097` and `10_000`)
//!   against an exact naive `Vec<u64>` reference across bursts, time jumps, backward
//!   timestamps, and `serde` roundtrips.

use risk_rs::{
    KillSwitchActionFilter, KillSwitchMode, RiskAction, RiskMonitor, RiskMonitorConfig, ScopeKey,
    TimestampNs,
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
fn issue77_exact_reproducer_stays_active_and_halts_on_in_window_4097th() {
    let limit = 4_097_u32;
    let window_ns = 1_024_u64;
    let mut monitor = RiskMonitor::new(monitor_cfg(Some(limit), window_ns), 0, TimestampNs(0));

    // 4,096 rejects at t = 0: below limit, remains Active.
    for _ in 0..4_096 {
        let actions = monitor.on_reject(TimestampNs(0));
        assert!(actions.is_empty());
    }
    assert_eq!(monitor.current_mode(), KillSwitchMode::Active);

    // 1 reject at t = 1,025: 0 + 1,024 <= 1,025 -> t = 0 expires, only 1 active reject.
    let actions = monitor.on_reject(TimestampNs(1_025));
    assert!(actions.is_empty());
    assert_eq!(monitor.current_mode(), KillSwitchMode::Active);

    // Add 4,095 more rejects inside (1_025 - 1_024, 2_048] -> 4,096 total, still Active.
    for _ in 0..4_095 {
        assert!(monitor.on_reject(TimestampNs(1_025)).is_empty());
    }
    assert_eq!(monitor.current_mode(), KillSwitchMode::Active);

    // 4,097th reject at t = 2,048 (1,025 + 1,024 = 2,049 > 2,048, so all 4,096 are still live) -> Halted.
    let trip_actions = monitor.on_reject(TimestampNs(2_048));
    assert_halted_reject_burst(&trip_actions);
    assert_eq!(monitor.current_mode(), KillSwitchMode::Halted);

    // Subsequent rejects after halting emit no duplicate trip actions.
    assert!(monitor.on_reject(TimestampNs(2_048)).is_empty());
}

#[test]
fn issue77_exact_half_open_window_boundary_1023_vs_1024() {
    let limit = 4_097_u32;
    let window_ns = 1_024_u64;

    // Boundary 1: t = 1,023 keeps t = 0 alive (0 + 1,024 = 1,024 > 1,023) -> 4,097th halts.
    let mut m_keep = RiskMonitor::new(monitor_cfg(Some(limit), window_ns), 0, TimestampNs(0));
    for _ in 0..4_096 {
        assert!(m_keep.on_reject(TimestampNs(0)).is_empty());
    }
    assert_eq!(m_keep.current_mode(), KillSwitchMode::Active);
    let actions = m_keep.on_reject(TimestampNs(1_023));
    assert_halted_reject_burst(&actions);
    assert_eq!(m_keep.current_mode(), KillSwitchMode::Halted);

    // Boundary 2: t = 1,024 expires t = 0 (0 + 1,024 = 1,024 <= 1,024) -> stays Active.
    let mut m_expire = RiskMonitor::new(monitor_cfg(Some(limit), window_ns), 0, TimestampNs(0));
    for _ in 0..4_096 {
        assert!(m_expire.on_reject(TimestampNs(0)).is_empty());
    }
    assert!(m_expire.on_reject(TimestampNs(1_024)).is_empty());
    assert_eq!(m_expire.current_mode(), KillSwitchMode::Active);

    // Partial expiry across multiple runs:
    // 2,000 at t = 0, 2,096 at t = 500 -> 4,096 active.
    let mut m_multi = RiskMonitor::new(monitor_cfg(Some(limit), window_ns), 0, TimestampNs(0));
    for _ in 0..2_000 {
        assert!(m_multi.on_reject(TimestampNs(0)).is_empty());
    }
    for _ in 0..2_096 {
        assert!(m_multi.on_reject(TimestampNs(500)).is_empty());
    }
    // At t = 1,024: t = 0 expires (leaving 2,096 from t = 500). Adding 2,000 gives 4,096 -> Active.
    for _ in 0..2_000 {
        assert!(m_multi.on_reject(TimestampNs(1_024)).is_empty());
    }
    assert_eq!(m_multi.current_mode(), KillSwitchMode::Active);

    // Clone check at boundary: at t = 1,524, t = 500 expires (500 + 1,024 <= 1,524), leaving 2,001 -> Active.
    let mut m_multi_expire = m_multi.clone();
    assert!(m_multi_expire.on_reject(TimestampNs(1_524)).is_empty());
    assert_eq!(m_multi_expire.current_mode(), KillSwitchMode::Active);

    // At t = 1,523, t = 500 is still live (500 + 1,024 = 1,524 > 1,523), so 4,097th -> Halted.
    assert_halted_reject_burst(&m_multi.on_reject(TimestampNs(1_523)));
    assert_eq!(m_multi.current_mode(), KillSwitchMode::Halted);
}

#[test]
fn issue77_u64_max_checked_add_does_not_falsely_expire() {
    let limit = 4_097_u32;
    let window_ns = 1_024_u64;
    let base = u64::MAX - 500;
    let mut monitor = RiskMonitor::new(monitor_cfg(Some(limit), window_ns), 0, TimestampNs(base));

    for _ in 0..4_096 {
        assert!(monitor.on_reject(TimestampNs(base)).is_empty());
    }
    assert_eq!(monitor.current_mode(), KillSwitchMode::Active);

    // base + 1,024 overflows u64, so t = base is strictly within (u64::MAX - 1,024, u64::MAX].
    let actions = monitor.on_reject(TimestampNs(u64::MAX));
    assert_halted_reject_burst(&actions);
    assert_eq!(monitor.current_mode(), KillSwitchMode::Halted);
}

struct NaiveSlidingRejectRef {
    limit: u32,
    window_ns: u64,
    last_ts: u64,
    events: Vec<u64>,
    halted: bool,
}

impl NaiveSlidingRejectRef {
    fn new(limit: u32, window_ns: u64, start_ts: u64) -> Self {
        Self {
            limit,
            window_ns,
            last_ts: start_ts,
            events: Vec::new(),
            halted: false,
        }
    }

    fn on_reject(&mut self, now: u64) -> bool {
        let effective_now = now.max(self.last_ts);
        self.last_ts = effective_now;
        self.events.retain(|&ts| {
            ts.checked_add(self.window_ns)
                .is_none_or(|exp| exp > effective_now)
        });
        self.events.push(effective_now);
        while self.events.len() > self.limit as usize {
            self.events.remove(0);
        }
        if self.events.len() >= self.limit as usize && !self.halted {
            self.halted = true;
            return true;
        }
        false
    }
}

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_range(&mut self, upper_exclusive: u64) -> u64 {
        self.next_u64() % upper_exclusive
    }
}

fn run_differential_episode(
    limit: u32,
    window_ns: u64,
    start_ts: u64,
    seed: u64,
    steps: usize,
    roundtrip_fn: Option<&dyn Fn(&RiskMonitor) -> RiskMonitor>,
) {
    let mut monitor = RiskMonitor::new(
        monitor_cfg(Some(limit), window_ns),
        0,
        TimestampNs(start_ts),
    );
    let mut reference = NaiveSlidingRejectRef::new(limit, window_ns, start_ts);
    let mut rng = SplitMix64(seed);
    let mut sim_now = start_ts;

    for step in 0..steps {
        // Choose next timestamp: backward jump, same ts, small step, exact boundary, or large jump.
        let ts_choice = rng.next_range(100);
        let ts = if ts_choice < 15 {
            // Backward timestamp relative to sim_now.
            let back = rng.next_range(window_ns.saturating_mul(2).max(10));
            sim_now.saturating_sub(back)
        } else if ts_choice < 40 {
            // Same timestamp (tests run-length coalescing).
            sim_now
        } else if ts_choice < 65 {
            // Small forward step within window.
            sim_now = sim_now.saturating_add(1 + rng.next_range((window_ns / 4).max(2)));
            sim_now
        } else if ts_choice < 85 {
            // Exact boundary jump around window_ns - 1, window_ns, window_ns + 1.
            let delta = match rng.next_range(3) {
                0 => window_ns.saturating_sub(1),
                1 => window_ns,
                _ => window_ns.saturating_add(1),
            };
            sim_now = sim_now.saturating_add(delta);
            sim_now
        } else {
            // Large time jump (multiple windows).
            sim_now = sim_now.saturating_add(window_ns.saturating_mul(2 + rng.next_range(5)));
            sim_now
        };

        // Burst count: mix of singletons, medium bursts, and large bursts up to ~limit/3.
        let burst_max = u64::from((limit / 3).max(2));
        let burst = if rng.next_range(4) == 0 {
            1 + rng.next_range(burst_max)
        } else {
            1 + rng.next_range(64)
        };

        for _ in 0..burst {
            let actions = monitor.on_reject(TimestampNs(ts));
            let ref_tripped = reference.on_reject(ts);
            if ref_tripped {
                assert_halted_reject_burst(&actions);
            } else {
                assert!(
                    actions.is_empty(),
                    "unexpected actions at step={step}, ts={ts}, limit={limit}, window={window_ns}: {actions:?}"
                );
            }
            let expected_mode = if reference.halted {
                KillSwitchMode::Halted
            } else {
                KillSwitchMode::Active
            };
            assert_eq!(monitor.current_mode(), expected_mode);
        }

        if let Some(rt) = roundtrip_fn {
            if step % 7 == 3 {
                let decoded = rt(&monitor);
                assert_eq!(decoded, monitor);
                monitor = decoded;
            }
        }
    }
}

#[test]
fn issue77_differential_equivalence_against_naive_reference() {
    let configs = [
        (4_097_u32, 1_024_u64, 0_u64),
        (4_097_u32, 60_000_000_000_u64, 1_000_000_u64),
        (10_000_u32, 1_024_u64, 500_u64),
        (10_000_u32, 60_000_000_000_u64, 0_u64),
        (10_000_u32, 17_u64, 100_u64),
    ];

    for (idx, &(limit, window_ns, start_ts)) in configs.iter().enumerate() {
        for ep in 0..6_u64 {
            let seed = 0xDEAD_BEEF_CAFE_0001_u64
                .wrapping_add((idx as u64) * 1_000)
                .wrapping_add(ep);
            run_differential_episode(limit, window_ns, start_ts, seed, 80, None);
        }
    }
}

#[cfg(feature = "serde")]
#[test]
fn issue77_differential_equivalence_with_serde_roundtrips() {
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

    run_differential_episode(4_097, 1_024, 0, 0x1234_5678_9ABC_DEF0, 70, Some(&roundtrip));
    run_differential_episode(
        10_000,
        60_000_000_000,
        1_000,
        0x0FED_CBA9_8765_4321,
        70,
        Some(&roundtrip),
    );

    // Explicit multi-run roundtrip at exact window boundary (4,097 limit, 1,024 ns window).
    let mut m = RiskMonitor::new(monitor_cfg(Some(4_097), 1_024), 0, TimestampNs(0));
    for _ in 0..2_048 {
        assert!(m.on_reject(TimestampNs(0)).is_empty());
    }
    for _ in 0..2_048 {
        assert!(m.on_reject(TimestampNs(500)).is_empty());
    }
    let mut m_rt = roundtrip(&m);
    assert_eq!(m, m_rt);
    // At t = 1,024, t = 0 run expires (leaving 2,048 at t = 500) -> 2,049 total, Active.
    assert!(m_rt.on_reject(TimestampNs(1_024)).is_empty());
    assert_eq!(m_rt.current_mode(), KillSwitchMode::Active);
    // At t = 1,523, add 2,048 more -> 4,097 total -> Halted.
    for _ in 0..2_047 {
        assert!(m_rt.on_reject(TimestampNs(1_523)).is_empty());
    }
    assert_halted_reject_burst(&m_rt.on_reject(TimestampNs(1_523)));
}
