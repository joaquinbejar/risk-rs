//! Regression test suite for R8 `#97` (`R5P-07`):
//! - `RiskMonitor::with_preallocated_reject_window`
//! - `RiskMonitor::reserve_reject_window`
//! - Lazy `min(limit, 1_024)` preallocation & pre-trim in `RiskMonitor::on_reject`
//! - Exact burst trigger, quiet-period expiry, and differential parity vs `RiskMonitor::new`
//! - `serde` roundtrip parity (`#[cfg(feature = "serde")]`)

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
fn issue97_constructors_and_reserve_preserve_state_and_handle_disabled_windows() {
    let cases = [
        (None, 60_000_000_000_u64, 1_024_usize),
        (Some(0), 60_000_000_000_u64, 1_024_usize),
        (Some(1), 60_000_000_000_u64, 1_024_usize),
        (Some(100), 0_u64, 1_024_usize),
        (Some(100), 1_000_000_000_u64, 0_usize),
        (Some(100), 1_000_000_000_u64, 50_usize),
        (Some(100), 1_000_000_000_u64, 100_usize),
        (Some(100), 1_000_000_000_u64, 10_000_usize),
        (Some(1_000_000), 1_000_000_000_u64, 1_024_usize),
    ];

    for &(limit, window_ns, prealloc) in &cases {
        let cfg = monitor_cfg(limit, window_ns);
        let base = RiskMonitor::new(cfg, 10_000, TimestampNs(42));
        let pre =
            RiskMonitor::with_preallocated_reject_window(cfg, 10_000, TimestampNs(42), prealloc);
        let mut res = RiskMonitor::new(cfg, 10_000, TimestampNs(42));
        res.reserve_reject_window(0);
        res.reserve_reject_window(prealloc);
        res.reserve_reject_window(usize::MAX);

        assert_eq!(base, pre);
        assert_eq!(base, res);
        assert_eq!(pre.current_mode(), KillSwitchMode::Active);
        assert_eq!(res.current_mode(), KillSwitchMode::Active);
    }

    // Verify disabled / trivial windows emit identical actions across all constructors.
    let mut m_none_base = RiskMonitor::new(monitor_cfg(None, 1_000), 0, TimestampNs(0));
    let mut m_none_pre = RiskMonitor::with_preallocated_reject_window(
        monitor_cfg(None, 1_000),
        0,
        TimestampNs(0),
        512,
    );
    for t in 0..50_u64 {
        assert_eq!(
            m_none_base.on_reject(TimestampNs(t)),
            m_none_pre.on_reject(TimestampNs(t))
        );
    }
    assert_eq!(m_none_base, m_none_pre);

    for limit in [0_u32, 1_u32] {
        let cfg = monitor_cfg(Some(limit), 1_000);
        let mut base = RiskMonitor::new(cfg, 0, TimestampNs(10));
        let mut pre = RiskMonitor::with_preallocated_reject_window(cfg, 0, TimestampNs(10), 64);
        let mut res = RiskMonitor::new(cfg, 0, TimestampNs(10));
        res.reserve_reject_window(64);
        let a_base = base.on_reject(TimestampNs(10));
        assert_halted_reject_burst(&a_base);
        assert_eq!(a_base, pre.on_reject(TimestampNs(10)));
        assert_eq!(a_base, res.on_reject(TimestampNs(10)));
        assert_eq!(base, pre);
        assert_eq!(base, res);
    }

    // window_ns == 0 counts same-timestamp rejects only.
    let cfg0 = monitor_cfg(Some(3), 0);
    let mut b0 = RiskMonitor::new(cfg0, 0, TimestampNs(100));
    let mut p0 = RiskMonitor::with_preallocated_reject_window(cfg0, 0, TimestampNs(100), 16);
    let mut r0 = RiskMonitor::new(cfg0, 0, TimestampNs(100));
    r0.reserve_reject_window(16);
    for ts in [100_u64, 100, 101, 50, 101, 102] {
        let ab = b0.on_reject(TimestampNs(ts));
        let ap = p0.on_reject(TimestampNs(ts));
        let ar = r0.on_reject(TimestampNs(ts));
        assert_eq!(ab, ap);
        assert_eq!(ab, ar);
        assert_eq!(b0, p0);
        assert_eq!(b0, r0);
    }
    assert_eq!(b0.current_mode(), KillSwitchMode::Halted);
}

#[test]
fn issue97_probe_a2_burst_and_quiet_period_expiry_parity() {
    // Mirrors R5P-07 probe `a2_on_reject_allocations`:
    // 1 s window, limit - 1 distinct rejects 1 ns apart, then a 10 s quiet jump expiring all
    // runs, followed by a fresh burst that trips on the `limit`-th in-window reject and
    // continues receiving distinct-timestamp rejects past `limit`.
    let window_ns = 1_000_000_000_u64;
    for limit in [2_u32, 100, 1_024, 1_025, 10_000] {
        let cfg = monitor_cfg(Some(limit), window_ns);
        let mut m_new = RiskMonitor::new(cfg, 0, TimestampNs(0));
        let mut m_pre_full =
            RiskMonitor::with_preallocated_reject_window(cfg, 0, TimestampNs(0), limit as usize);
        let mut m_pre_partial =
            RiskMonitor::with_preallocated_reject_window(cfg, 0, TimestampNs(0), 64);
        let mut m_reserved = RiskMonitor::new(cfg, 0, TimestampNs(0));
        m_reserved.reserve_reject_window(limit as usize);

        // Phase 1: limit - 1 rejects 1 ns apart -> must stay Active.
        for i in 0..u64::from(limit - 1) {
            let ts = TimestampNs(i);
            assert!(m_new.on_reject(ts).is_empty());
            assert!(m_pre_full.on_reject(ts).is_empty());
            assert!(m_pre_partial.on_reject(ts).is_empty());
            assert!(m_reserved.on_reject(ts).is_empty());
        }
        assert_eq!(m_new.current_mode(), KillSwitchMode::Active);
        assert_eq!(m_new, m_pre_full);
        assert_eq!(m_new, m_pre_partial);
        assert_eq!(m_new, m_reserved);

        // Reserve again mid-flight (already has `limit - 1` runs, must stay identical).
        m_pre_partial.reserve_reject_window(limit as usize);
        assert_eq!(m_new, m_pre_partial);

        // Phase 2: 10 s later (10_000_000_000 ns) -> one-off O(limit) expiry of all prior runs.
        let t_after_quiet = TimestampNs(10_000_000_000 + u64::from(limit));
        assert!(m_new.on_reject(t_after_quiet).is_empty());
        assert!(m_pre_full.on_reject(t_after_quiet).is_empty());
        assert!(m_pre_partial.on_reject(t_after_quiet).is_empty());
        assert!(m_reserved.on_reject(t_after_quiet).is_empty());
        assert_eq!(m_new.current_mode(), KillSwitchMode::Active);
        assert_eq!(m_new, m_pre_full);
        assert_eq!(m_new, m_pre_partial);
        assert_eq!(m_new, m_reserved);

        // Phase 3: add limit - 2 more rejects 1 ns apart (total = limit - 1) -> still Active.
        for i in 1..=u64::from(limit - 2) {
            let ts = TimestampNs(t_after_quiet.0 + i);
            assert!(m_new.on_reject(ts).is_empty());
            assert!(m_pre_full.on_reject(ts).is_empty());
            assert!(m_pre_partial.on_reject(ts).is_empty());
            assert!(m_reserved.on_reject(ts).is_empty());
        }
        assert_eq!(m_new.current_mode(), KillSwitchMode::Active);

        // `limit`-th in-window reject trips Halted across all variants.
        let trip_ts = TimestampNs(t_after_quiet.0 + u64::from(limit));
        let trip_actions = m_new.on_reject(trip_ts);
        assert_halted_reject_burst(&trip_actions);
        assert_eq!(trip_actions, m_pre_full.on_reject(trip_ts));
        assert_eq!(trip_actions, m_pre_partial.on_reject(trip_ts));
        assert_eq!(trip_actions, m_reserved.on_reject(trip_ts));
        assert_eq!(m_new, m_pre_full);
        assert_eq!(m_new, m_pre_partial);
        assert_eq!(m_new, m_reserved);

        // Phase 4: additional distinct timestamps past `limit` inside the window (exercises
        // pre-trim before `push_back` when `runs.len() == limit`) remain identical.
        for extra in 1..=64_u64 {
            let ts = TimestampNs(trip_ts.0 + extra);
            assert!(m_new.on_reject(ts).is_empty());
            assert!(m_pre_full.on_reject(ts).is_empty());
            assert!(m_pre_partial.on_reject(ts).is_empty());
            assert!(m_reserved.on_reject(ts).is_empty());
        }
        assert_eq!(m_new, m_pre_full);
        assert_eq!(m_new, m_pre_partial);
        assert_eq!(m_new, m_reserved);
    }
}

#[test]
fn issue97_exact_half_open_boundary_and_u64_max_parity() {
    let limit = 1_025_u32;
    let window_ns = 1_024_u64;
    let cfg = monitor_cfg(Some(limit), window_ns);

    // At t = 1_023, t = 0 is still inside `(1023 - 1024, 1023]` -> 1_025th halts.
    let mut base_keep = RiskMonitor::new(cfg, 0, TimestampNs(0));
    let mut pre_keep = RiskMonitor::with_preallocated_reject_window(cfg, 0, TimestampNs(0), 1_025);
    for i in 0..1_024_u64 {
        let ts = TimestampNs(i / 2);
        assert!(base_keep.on_reject(ts).is_empty());
        assert!(pre_keep.on_reject(ts).is_empty());
    }
    assert_eq!(base_keep, pre_keep);
    let a_base = base_keep.on_reject(TimestampNs(1_023));
    let a_pre = pre_keep.on_reject(TimestampNs(1_023));
    assert_halted_reject_burst(&a_base);
    assert_eq!(a_base, a_pre);
    assert_eq!(base_keep, pre_keep);

    // At t = 1_024, t = 0 expires (`0 + 1024 <= 1024`) -> stays Active.
    let mut base_exp = RiskMonitor::new(cfg, 0, TimestampNs(0));
    let mut pre_exp = RiskMonitor::with_preallocated_reject_window(cfg, 0, TimestampNs(0), 1_025);
    for _ in 0..1_024 {
        assert!(base_exp.on_reject(TimestampNs(0)).is_empty());
        assert!(pre_exp.on_reject(TimestampNs(0)).is_empty());
    }
    assert!(base_exp.on_reject(TimestampNs(1_024)).is_empty());
    assert!(pre_exp.on_reject(TimestampNs(1_024)).is_empty());
    assert_eq!(base_exp.current_mode(), KillSwitchMode::Active);
    assert_eq!(base_exp, pre_exp);

    // Overflow near u64::MAX must not falsely expire live runs.
    let base_ts = u64::MAX - 500;
    let mut m_base = RiskMonitor::new(cfg, 0, TimestampNs(base_ts));
    let mut m_pre =
        RiskMonitor::with_preallocated_reject_window(cfg, 0, TimestampNs(base_ts), 1_025);
    for i in 0..1_024_u64 {
        let ts = TimestampNs(base_ts + (i % 500));
        assert!(m_base.on_reject(ts).is_empty());
        assert!(m_pre.on_reject(ts).is_empty());
    }
    let a_b = m_base.on_reject(TimestampNs(u64::MAX));
    let a_p = m_pre.on_reject(TimestampNs(u64::MAX));
    assert_halted_reject_burst(&a_b);
    assert_eq!(a_b, a_p);
    assert_eq!(m_base, m_pre);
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

fn run_differential_parity_episode(
    limit: u32,
    window_ns: u64,
    start_ts: u64,
    seed: u64,
    steps: usize,
    roundtrip_fn: Option<&dyn Fn(&RiskMonitor) -> RiskMonitor>,
) {
    let cfg = monitor_cfg(Some(limit), window_ns);
    let mut m_new = RiskMonitor::new(cfg, 0, TimestampNs(start_ts));
    let mut m_pre_exact =
        RiskMonitor::with_preallocated_reject_window(cfg, 0, TimestampNs(start_ts), limit as usize);
    let mut m_pre_small =
        RiskMonitor::with_preallocated_reject_window(cfg, 0, TimestampNs(start_ts), 128);
    let mut m_res = RiskMonitor::new(cfg, 0, TimestampNs(start_ts));
    m_res.reserve_reject_window(64);
    let mut reference = NaiveSlidingRejectRef::new(limit, window_ns, start_ts);
    let mut rng = SplitMix64(seed);
    let mut sim_now = start_ts;

    for step in 0..steps {
        let ts_choice = rng.next_range(100);
        let ts = if ts_choice < 15 {
            let back = rng.next_range(window_ns.saturating_mul(2).max(10));
            sim_now.saturating_sub(back)
        } else if ts_choice < 40 {
            sim_now
        } else if ts_choice < 65 {
            sim_now = sim_now.saturating_add(1 + rng.next_range((window_ns / 4).max(2)));
            sim_now
        } else if ts_choice < 85 {
            let delta = match rng.next_range(3) {
                0 => window_ns.saturating_sub(1),
                1 => window_ns,
                _ => window_ns.saturating_add(1),
            };
            sim_now = sim_now.saturating_add(delta);
            sim_now
        } else {
            sim_now = sim_now.saturating_add(window_ns.saturating_mul(2 + rng.next_range(5)));
            sim_now
        };

        if step % 9 == 4 {
            m_res.reserve_reject_window((limit as usize) / 4 + 1);
            m_pre_small.reserve_reject_window(128);
        }

        let burst_max = u64::from((limit / 3).max(2));
        let burst = if rng.next_range(4) == 0 {
            1 + rng.next_range(burst_max)
        } else {
            1 + rng.next_range(32)
        };

        for _ in 0..burst {
            let a_new = m_new.on_reject(TimestampNs(ts));
            let a_exact = m_pre_exact.on_reject(TimestampNs(ts));
            let a_small = m_pre_small.on_reject(TimestampNs(ts));
            let a_res = m_res.on_reject(TimestampNs(ts));
            let ref_tripped = reference.on_reject(ts);

            if ref_tripped {
                assert_halted_reject_burst(&a_new);
            } else {
                assert!(
                    a_new.is_empty(),
                    "unexpected actions at step={step}, ts={ts}, limit={limit}, window={window_ns}: {a_new:?}"
                );
            }
            assert_eq!(a_new, a_exact);
            assert_eq!(a_new, a_small);
            assert_eq!(a_new, a_res);

            let expected_mode = if reference.halted {
                KillSwitchMode::Halted
            } else {
                KillSwitchMode::Active
            };
            assert_eq!(m_new.current_mode(), expected_mode);
            assert_eq!(m_new, m_pre_exact);
            assert_eq!(m_new, m_pre_small);
            assert_eq!(m_new, m_res);
        }

        if let Some(rt) = roundtrip_fn {
            if step % 7 == 3 {
                let d_new = rt(&m_new);
                let d_exact = rt(&m_pre_exact);
                let d_small = rt(&m_pre_small);
                let d_res = rt(&m_res);
                assert_eq!(d_new, m_new);
                assert_eq!(d_exact, m_new);
                assert_eq!(d_small, m_new);
                assert_eq!(d_res, m_new);
                m_new = d_new;
                m_pre_exact = d_exact;
                m_pre_small = d_small;
                m_res = d_res;
            }
        }
    }
}

#[test]
fn issue97_differential_parity_across_new_preallocated_and_reserved() {
    let configs = [
        (2_u32, 100_u64, 0_u64),
        (100_u32, 1_024_u64, 50_u64),
        (1_024_u32, 1_024_u64, 0_u64),
        (1_025_u32, 1_024_u64, 1_000_u64),
        (4_097_u32, 60_000_000_000_u64, 0_u64),
    ];

    for (idx, &(limit, window_ns, start_ts)) in configs.iter().enumerate() {
        for ep in 0..4_u64 {
            let seed = 0x517C_C1B7_2722_0A95_u64
                .wrapping_add((idx as u64) * 1_000)
                .wrapping_add(ep);
            run_differential_parity_episode(limit, window_ns, start_ts, seed, 80, None);
        }
    }
}

#[cfg(feature = "serde")]
#[test]
fn issue97_serde_roundtrip_parity_for_preallocated_and_reserved_monitors() {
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
    struct SeqSer(Vec<Val>);
    struct VariantSer(String, Vec<Val>);
    struct RejectMap;

    impl ser::Serializer for ValSer {
        type Ok = Val;
        type Error = SerErr;
        type SerializeSeq = SeqSer;
        type SerializeTuple = SeqSer;
        type SerializeTupleStruct = SeqSer;
        type SerializeTupleVariant = VariantSer;
        type SerializeMap = RejectMap;
        type SerializeStruct = SeqSer;
        type SerializeStructVariant = VariantSer;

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
            Err(SerErr("f32 unsupported".into()))
        }
        fn serialize_f64(self, _: f64) -> Result<Val, SerErr> {
            Err(SerErr("f64 unsupported".into()))
        }
        fn serialize_char(self, v: char) -> Result<Val, SerErr> {
            Ok(Val::Str(v.to_string()))
        }
        fn serialize_str(self, v: &str) -> Result<Val, SerErr> {
            Ok(Val::Str(v.to_owned()))
        }
        fn serialize_bytes(self, _: &[u8]) -> Result<Val, SerErr> {
            Err(SerErr("bytes unsupported".into()))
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
            _: u32,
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
            _: u32,
            variant: &'static str,
            v: &T,
        ) -> Result<Val, SerErr> {
            Ok(Val::NewtypeVariant(
                variant.to_owned(),
                Box::new(v.serialize(ValSer)?),
            ))
        }
        fn serialize_seq(self, _: Option<usize>) -> Result<SeqSer, SerErr> {
            Ok(SeqSer(Vec::new()))
        }
        fn serialize_tuple(self, _: usize) -> Result<SeqSer, SerErr> {
            Ok(SeqSer(Vec::new()))
        }
        fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<SeqSer, SerErr> {
            Ok(SeqSer(Vec::new()))
        }
        fn serialize_tuple_variant(
            self,
            _: &'static str,
            _: u32,
            variant: &'static str,
            _: usize,
        ) -> Result<VariantSer, SerErr> {
            Ok(VariantSer(variant.to_owned(), Vec::new()))
        }
        fn serialize_map(self, _: Option<usize>) -> Result<RejectMap, SerErr> {
            Err(SerErr("map unsupported".into()))
        }
        fn serialize_struct(self, _: &'static str, _: usize) -> Result<SeqSer, SerErr> {
            Ok(SeqSer(Vec::new()))
        }
        fn serialize_struct_variant(
            self,
            _: &'static str,
            _: u32,
            variant: &'static str,
            _: usize,
        ) -> Result<VariantSer, SerErr> {
            Ok(VariantSer(variant.to_owned(), Vec::new()))
        }
    }

    impl SerializeSeq for SeqSer {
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
    impl SerializeTuple for SeqSer {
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
    impl SerializeTupleStruct for SeqSer {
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
    impl SerializeStruct for SeqSer {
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
    impl SerializeTupleVariant for VariantSer {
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
    impl ser::SerializeStructVariant for VariantSer {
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

    // Empty preallocated and reserved monitors roundtrip identically to `new`.
    let cfg = monitor_cfg(Some(2_048), 1_000);
    let m_new_empty = RiskMonitor::new(cfg, 50_000, TimestampNs(10));
    let m_pre_empty =
        RiskMonitor::with_preallocated_reject_window(cfg, 50_000, TimestampNs(10), 2_048);
    let mut m_res_empty = RiskMonitor::new(cfg, 50_000, TimestampNs(10));
    m_res_empty.reserve_reject_window(2_048);

    let mut rt_new = roundtrip(&m_new_empty);
    let mut rt_pre = roundtrip(&m_pre_empty);
    let mut rt_res = roundtrip(&m_res_empty);
    assert_eq!(rt_new, m_new_empty);
    assert_eq!(rt_pre, m_new_empty);
    assert_eq!(rt_res, m_new_empty);

    // Populating after deserializing an empty preallocated monitor triggers lazy prealloc cleanly.
    for i in 0..2_047_u64 {
        let ts = TimestampNs(10 + (i % 500));
        assert!(rt_new.on_reject(ts).is_empty());
        assert!(rt_pre.on_reject(ts).is_empty());
        assert!(rt_res.on_reject(ts).is_empty());
    }
    assert_eq!(rt_new, rt_pre);
    assert_eq!(rt_new, rt_res);

    // Roundtrip mid-burst and verify expiry + trip parity post-deserialization.
    let mut rt_pre2 = roundtrip(&rt_pre);
    rt_pre2.reserve_reject_window(512);
    assert_eq!(rt_pre2, rt_new);
    // At t = 1_010, t = 10 expires (10 + 1_000 <= 1_010), freeing slots.
    assert!(rt_new.on_reject(TimestampNs(1_010)).is_empty());
    assert!(rt_pre2.on_reject(TimestampNs(1_010)).is_empty());
    assert_eq!(rt_new, rt_pre2);

    // Full differential parity with periodic serde roundtrips across all variants.
    run_differential_parity_episode(1_025, 1_024, 0, 0xCAFE_BABE_1234_5678, 70, Some(&roundtrip));
}
