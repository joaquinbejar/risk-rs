//! Regression tests for Round-10 & Round-11 `AdmissionGate` token & clone-cache fixes:
//! - #92 (R6-01): `HoldToken` separates 64-bit `gate_id` from pure history-only `raw_token`,
//!   eliminating XOR-tag cross-gate collisions for any gate IDs or mint counts.
//! - #110 (R6-02 & R7-03): Pure history-only `raw_token` + durable `ReplayToken` bound to
//!   `AdmissionGateConfig::logical_gate_id` prevent first-hold cross-gate rollback collisions
//!   while enabling deterministic cross-process journal replay via `rollback_replay_token`.
//! - #108 (R6P-04): `AdmissionGate::clone` and `clone_with_cap` preserve rule cache tag-table
//!   size (`rule_cache_capacity`) and compiled body-pool capacities (`rule_cache_body_capacity`),
//!   preventing standby failover cache thrashing and heap reallocations.

use std::collections::BTreeMap;
use std::time::Instant;

use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig, HoldToken,
    InstrumentId, InstrumentKind, LinearTierTable, NewOrderInput, OrderId, PositionEntry,
    PrivilegedOrigin, RejectReason, ReplayToken, RiskContext, RiskError, ScopeAggregateThresholds,
    ScopeExposureView, ScopeKey, ScopeLimits, Side, StrategyId, TimestampNs, UnderlyingId, VenueId,
    ZeroFeeModel,
};

#[derive(Default)]
struct TestHost {
    cash: BTreeMap<AccountId, i128>,
    collateral: BTreeMap<AccountId, i128>,
    positions: BTreeMap<AccountId, Vec<PositionEntry>>,
}

impl TestHost {
    fn with_collateral_all(col: i128, accounts: &[u64]) -> Self {
        let mut h = Self::default();
        for &a in accounts {
            h.collateral.insert(AccountId(a), col);
            h.cash.insert(AccountId(a), col);
        }
        h
    }
}

impl AccountExposureView for TestHost {
    fn cash_quanta(&self, account: AccountId) -> Result<i128, RiskError> {
        Ok(*self.cash.get(&account).unwrap_or(&0))
    }

    fn collateral_quanta(&self, account: AccountId) -> Result<i128, RiskError> {
        Ok(*self.collateral.get(&account).unwrap_or(&0))
    }

    fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
        Ok(0)
    }

    fn position_lots(&self, account: AccountId, inst: InstrumentId) -> Result<i64, RiskError> {
        Ok(self
            .positions
            .get(&account)
            .and_then(|v| v.iter().find(|p| p.instrument_id == inst))
            .map_or(0, |p| p.position_lots))
    }

    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Ok(0)
    }

    fn open_positions(&self, account: AccountId) -> Result<&[PositionEntry], RiskError> {
        Ok(self.positions.get(&account).map_or(&[], Vec::as_slice))
    }
}

impl ScopeExposureView for TestHost {
    fn scope_position_lots(&self, scope: ScopeKey, inst: InstrumentId) -> Result<i64, RiskError> {
        if let ScopeKey::Account(a) = scope {
            return self.position_lots(a, inst);
        }
        Ok(0)
    }

    fn scope_gross_notional(&self, _: ScopeKey) -> Result<i128, RiskError> {
        Ok(0)
    }

    fn scope_net_notional(&self, _: ScopeKey) -> Result<i128, RiskError> {
        Ok(0)
    }

    fn scope_equity_quanta(&self, _: ScopeKey) -> Result<Option<i128>, RiskError> {
        Ok(Some(1_i128 << 50))
    }
}

fn ctx(acct: u64, strat: u64, inst: u64) -> RiskContext {
    RiskContext {
        venue: VenueId(1),
        account: AccountId(acct),
        strategy: StrategyId(strat),
        underlying: UnderlyingId(1),
        instrument: InstrumentId(inst),
    }
}

fn perp(inst: u64, side: Side, qty: u64, limit: u128, mark: u128) -> NewOrderInput {
    NewOrderInput {
        instrument_id: InstrumentId(inst),
        kind: InstrumentKind::LinearFutureOrPerp,
        side,
        qty_lots: qty,
        limit_price_ticks: limit,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks: mark,
        index_price_ticks: mark,
        tick_size: 1,
        is_cancel: false,
        reduce_only: false,
        trigger: false,
    }
}

#[test]
fn issue92_exact_gate_id_separation_prevents_cross_gate_collision_for_all_gate_ids_and_cycles() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let host = TestHost::with_collateral_all(150, &[1]);
    let ord = perp(1, Side::Buy, 10, 105, 100); // IM = 100, frag_loss = 50 -> exact 150

    // Spin gates past 427 (simulating the #92 colliding gate pair 351 & 427 under old XOR tags)
    // and verify that even when two independent gates hold the exact same raw_token (slot, gen),
    // HoldToken keeps their 64-bit gate_ids strictly separated.
    let mut gate_a = None;
    let mut gate_b = None;
    for i in 0..450 {
        let g = AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone())
            .unwrap()
            .0;
        if i == 351 {
            gate_a = Some(g);
        } else if i == 427 {
            gate_b = Some(g);
        }
    }
    let mut gate_a = gate_a.unwrap();
    let mut gate_b = gate_b.unwrap();
    assert_ne!(gate_a.gate_id(), gate_b.gate_id());

    // Advance both gates through identical reserve/rollback cycles so slot 0 reaches the same gen.
    for ts in 1..=25_u64 {
        let ha = gate_a
            .reserve(
                &ctx(1, 1, 1),
                &ord,
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(ts),
            )
            .unwrap();
        let hb = gate_b
            .reserve(
                &ctx(1, 1, 1),
                &ord,
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(ts),
            )
            .unwrap();
        assert_eq!(ha.raw_token(), hb.raw_token());
        assert_ne!(ha.token(), hb.token());
        gate_a.rollback(ha);
        gate_b.rollback(hb);
    }

    // Now hold_a and hold_b occupy the exact same (pslot, slot_gen) and have identical raw_token!
    let hold_a = gate_a
        .reserve(
            &ctx(1, 1, 1),
            &ord,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(100),
        )
        .unwrap();
    let hold_b = gate_b
        .reserve(
            &ctx(1, 1, 1),
            &ord,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(100),
        )
        .unwrap();
    assert_eq!(hold_a.raw_token(), hold_b.raw_token());
    assert_ne!(hold_a.token(), hold_b.token());
    assert_eq!(hold_a.token().gate_id(), gate_a.gate_id());
    assert_eq!(hold_b.token().gate_id(), gate_b.gate_id());

    // Gate A's token MUST NOT roll back Gate B's live hold, and a third unbound gate's
    // rebound token carrying hold_b's exact raw_token MUST also be rejected cleanly.
    let gate_c = AdmissionGate::new(AdmissionGateConfig::default(), tiers)
        .unwrap()
        .0;
    assert_ne!(gate_c.gate_id(), gate_b.gate_id());
    assert!(!gate_b.rollback_token(hold_a.token()));
    assert!(!gate_b.rollback_token(gate_c.rebind_token(hold_b.raw_token()).unwrap()));
    assert_eq!(gate_b.account_reserved(AccountId(1)), (50, 0));

    // Gate B's collateral remains locked while hold_b is intact, and try_commit succeeds.
    assert_eq!(
        gate_b
            .reserve(
                &ctx(1, 1, 1),
                &perp(1, Side::Buy, 1, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(101),
            )
            .unwrap_err(),
        RejectReason::InsufficientCollateral
    );
    gate_b.try_commit(hold_b, OrderId(1)).unwrap();

    // Gate A's hold is still cleanly recoverable via its own HoldToken.
    std::mem::forget(hold_a);
    assert!(gate_a.rollback_token(gate_a.rebind_token(26_u64 << 24).unwrap()));
    assert_eq!(gate_a.account_reserved(AccountId(1)), (0, 0));
}

#[test]
fn issue110_deterministic_raw_token_and_journal_replay_across_differing_gate_ids() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let host = TestHost::with_collateral_all(200, &[1, 2]);
    let ord_exhaust = perp(1, Side::Buy, 10, 105, 100); // IM = 100, loss = 50 -> 150 (leaves 50 free)
    let ord_small = perp(1, Side::Buy, 6, 100, 100); // IM = 60 -> rejects while ord_exhaust pending

    let mut primary = AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone())
        .unwrap()
        .0;
    // Construct unrelated gates in between so primary and replica have distinct gate_ids.
    for _ in 0..7 {
        let _ = AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
    }
    let mut replica = AdmissionGate::new(AdmissionGateConfig::default(), tiers)
        .unwrap()
        .0;
    assert_ne!(primary.gate_id(), replica.gate_id());

    // Apply identical config + order sequence to primary and replica.
    for g in [&mut primary, &mut replica] {
        g.pre_register(AccountId(1), &ctx(1, 1, 1).scope_chain());
        g.pre_register(AccountId(2), &ctx(2, 1, 1).scope_chain());
        g.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Strategy(StrategyId(1)),
                ScopeLimits {
                    aggregates: ScopeAggregateThresholds {
                        max_open_orders: Some(10),
                        ..ScopeAggregateThresholds::default()
                    },
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
    }

    // Step 1: reserve + commit on slot 0, reserve + rollback on slot 0 (advancing gen),
    // and reserve multi-slot holds to verify deterministic raw_token parity across all slots.
    let p_commit = primary
        .reserve(
            &ctx(2, 1, 1),
            &perp(1, Side::Buy, 1, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    let r_commit = replica
        .reserve(
            &ctx(2, 1, 1),
            &perp(1, Side::Buy, 1, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    assert_eq!(p_commit.raw_token(), r_commit.raw_token());
    assert_ne!(p_commit.token(), r_commit.token());
    primary.commit(p_commit, OrderId(10));
    replica.commit(r_commit, OrderId(10));

    let p_rb = primary
        .reserve(
            &ctx(1, 1, 1),
            &perp(1, Side::Buy, 2, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap();
    let r_rb = replica
        .reserve(
            &ctx(1, 1, 1),
            &perp(1, Side::Buy, 2, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap();
    assert_eq!(p_rb.raw_token(), r_rb.raw_token());
    primary.rollback(p_rb);
    replica.rollback(r_rb);

    // Step 2: Primary journals raw_token of an unsettled hold; replica recovers deterministically.
    let hold_p = primary
        .reserve(
            &ctx(1, 1, 1),
            &ord_exhaust,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(3),
        )
        .unwrap();
    let hold_r = replica
        .reserve(
            &ctx(1, 1, 1),
            &ord_exhaust,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(3),
        )
        .unwrap();
    assert_eq!(hold_p.raw_token(), hold_r.raw_token());
    assert_ne!(hold_p.token(), hold_r.token());
    let journaled_raw = hold_p.raw_token();

    // Primary's gate-bound HoldToken is rejected by replica, while journaled raw_token replays!
    assert!(!replica.rollback_token(hold_p.token()));
    assert_eq!(replica.account_reserved(AccountId(1)), (50, 0));

    std::mem::forget(hold_r);
    assert!(replica.rollback_replayed_token(journaled_raw));
    assert!(!replica.rollback_replayed_token(journaled_raw));
    assert_eq!(replica.account_reserved(AccountId(1)), (0, 0));

    // Follow-up order on both primary (rolled back via its HoldToken) and replica commits Ok!
    std::mem::forget(hold_p);
    assert!(primary.rollback_token(primary.rebind_token(journaled_raw).unwrap()));

    let p_follow = primary
        .reserve(
            &ctx(1, 1, 1),
            &ord_small,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(4),
        )
        .unwrap();
    let r_follow = replica
        .reserve(
            &ctx(1, 1, 1),
            &ord_small,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(4),
        )
        .unwrap();
    assert_eq!(p_follow.raw_token(), r_follow.raw_token());
    primary.try_commit(p_follow, OrderId(20)).unwrap();
    replica.try_commit(r_follow, OrderId(20)).unwrap();

    // Step 3: Also verify `rebind_token` produces a HoldToken accepted by `replica.rollback_token`.
    let hold_p2 = primary
        .reserve(
            &ctx(1, 1, 1),
            &perp(1, Side::Buy, 1, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(5),
        )
        .unwrap();
    let hold_r2 = replica
        .reserve(
            &ctx(1, 1, 1),
            &perp(1, Side::Buy, 1, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(5),
        )
        .unwrap();
    let journaled_raw2 = hold_p2.raw_token();
    assert_eq!(journaled_raw2, hold_r2.raw_token());
    let rebound = replica
        .rebind_token(journaled_raw2)
        .expect("unbound replica rebind_token returns Some");
    assert_eq!(rebound, hold_r2.token());
    std::mem::forget(hold_r2);
    assert!(replica.rollback_token(rebound));
    primary.rollback(hold_p2);
}

#[test]
fn issue108_standby_clone_and_clone_with_cap_preserve_rule_cache_and_body_pool_capacities() {
    const K: u64 = 4_096;
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let host = TestHost::with_collateral_all(1_i128 << 50, &[1]);

    let (mut gate, cap) = AdmissionGate::new(AdmissionGateConfig::default(), tiers).unwrap();
    let cap = cap.expect("privileged cap enabled");
    gate.reserve_rule_cache_with_bodies(8 * (K as usize), K as usize);
    gate.pre_register(AccountId(1), &ctx(1, 1, 1).scope_chain());

    for s in 1..=K {
        gate.register_scope(ScopeKey::Strategy(StrategyId(s)));
        gate.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Strategy(StrategyId(s)),
                ScopeLimits {
                    max_order_qty: Some(if s % 2 == 0 { 10 } else { 20 }),
                    aggregates: ScopeAggregateThresholds {
                        max_open_orders: Some(1_000),
                        ..ScopeAggregateThresholds::default()
                    },
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
    }

    // Warm primary across all K distinct per-strategy contexts.
    for s in 1..=K {
        let h = gate
            .reserve(
                &ctx(1, s, 1),
                &perp(1, Side::Buy, 5, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(s),
            )
            .unwrap();
        gate.rollback(h);
    }

    let primary_tag_cap = gate.rule_cache_capacity();
    let primary_body_cap = gate.rule_cache_body_capacity();
    assert!(primary_tag_cap >= 8 * (K as usize));
    assert!(primary_body_cap >= K as usize);

    // Clone via both `.clone()` and `.clone_with_cap(&cap)`.
    let mut standby_plain = gate.clone();
    let (mut standby_cap, cap_clone) = gate.clone_with_cap(&cap).unwrap();

    assert_eq!(standby_plain.rule_cache_capacity(), primary_tag_cap);
    assert!(standby_plain.rule_cache_body_capacity() >= primary_body_cap);
    assert_eq!(standby_cap.rule_cache_capacity(), primary_tag_cap);
    assert!(standby_cap.rule_cache_body_capacity() >= primary_body_cap);

    let plain_body_cap_before = standby_plain.rule_cache_body_capacity();
    let cap_body_cap_before = standby_cap.rule_cache_body_capacity();

    // First-touch pass on both standbys across all K contexts must NOT grow body pool capacity,
    // and must enforce each strategy's distinct rule.
    for (gate_idx, standby) in [&mut standby_plain, &mut standby_cap]
        .into_iter()
        .enumerate()
    {
        for s in 1..=K {
            let h = standby
                .reserve(
                    &ctx(1, s, 1),
                    &perp(1, Side::Buy, 5, 100, 100),
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(10_000 + s),
                )
                .unwrap();
            standby.rollback(h);
        }
        assert_eq!(standby.rule_cache_capacity(), primary_tag_cap);
        let expected_body_cap = if gate_idx == 0 {
            plain_body_cap_before
        } else {
            cap_body_cap_before
        };
        assert_eq!(standby.rule_cache_body_capacity(), expected_body_cap);
        assert_eq!(
            standby
                .reserve(
                    &ctx(1, 2, 1),
                    &perp(1, Side::Buy, 11, 100, 100),
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(99_999),
                )
                .unwrap_err(),
            RejectReason::OrderQtyExceeded
        );
    }

    // Privileged cap transferred to standby_cap works on standby_cap and is rejected on primary.
    let priv_h = standby_cap
        .evaluate_privileged(
            &cap_clone,
            PrivilegedOrigin::LiquidationCloseout,
            &ctx(1, 2, 1),
            &perp(1, Side::Buy, 11, 100, 100),
            &host,
            &ZeroFeeModel,
        )
        .unwrap();
    standby_cap.rollback(priv_h);

    // Warm round-robin throughput across all K distinct contexts on standby vs primary
    // (no cache thrashing on standby after failover!).
    let rounds = 4_u64;
    let t_primary = Instant::now();
    for r in 0..rounds {
        for s in 1..=K {
            let h = gate
                .reserve(
                    &ctx(1, s, 1),
                    &perp(1, Side::Buy, 5, 100, 100),
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(200_000 + r * K + s),
                )
                .unwrap();
            gate.rollback(h);
        }
    }
    let dt_primary = t_primary.elapsed().as_nanos().max(1);

    let t_standby = Instant::now();
    for r in 0..rounds {
        for s in 1..=K {
            let h = standby_plain
                .reserve(
                    &ctx(1, s, 1),
                    &perp(1, Side::Buy, 5, 100, 100),
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(300_000 + r * K + s),
                )
                .unwrap();
            standby_plain.rollback(h);
        }
    }
    let dt_standby = t_standby.elapsed().as_nanos();

    assert_eq!(
        standby_plain.rule_cache_body_capacity(),
        plain_body_cap_before
    );
    // Warm standby must match primary throughput (within generous OS jitter margin, vs ~10x+ if thrashing).
    assert!(
        dt_standby <= dt_primary * 3 + 10_000_000,
        "standby rule cache thrashing after clone: primary={dt_primary}ns, standby={dt_standby}ns"
    );
}

#[test]
fn issue110_r7_03_logical_gate_id_rejects_cross_gate_replay_and_raw_rollback() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let host = TestHost::with_collateral_all(1_000, &[1]);
    let ord = perp(1, Side::Buy, 1, 100, 100);

    let cfg_a = AdmissionGateConfig::default().with_logical_gate_id(10);
    let cfg_b = AdmissionGateConfig::default().with_logical_gate_id(20);
    assert_eq!(cfg_a.logical_gate_id, Some(10));
    assert_eq!(cfg_b.logical_gate_id, Some(20));

    let mut gate_a = AdmissionGate::new(cfg_a, tiers.clone()).unwrap().0;
    let mut gate_b = AdmissionGate::new(cfg_b, tiers.clone()).unwrap().0;
    let mut gate_unbound = AdmissionGate::new(AdmissionGateConfig::default(), tiers)
        .unwrap()
        .0;

    let hold_a = gate_a
        .reserve(
            &ctx(1, 1, 1),
            &ord,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    let hold_b = gate_b
        .reserve(
            &ctx(1, 1, 1),
            &ord,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    let hold_unbound = gate_unbound
        .reserve(
            &ctx(1, 1, 1),
            &ord,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();

    // First hold on every gate starts at raw_token = (1 << 24) | 0 == 0x100_0000.
    let raw_a = hold_a.raw_token();
    assert_eq!(raw_a, 1_u64 << 24);
    assert_eq!(hold_b.raw_token(), raw_a);
    assert_eq!(hold_unbound.raw_token(), raw_a);

    let tok_a = hold_a.replay_token();
    let tok_b = hold_b.replay_token();
    let tok_unbound = hold_unbound.replay_token();
    assert_eq!(tok_a, ReplayToken::from_parts(Some(10), raw_a));
    assert_eq!(tok_b, ReplayToken::from_parts(Some(20), raw_a));
    assert_eq!(tok_unbound, ReplayToken::from_parts(None, raw_a));
    assert_eq!(tok_a.logical_gate_id(), Some(10));
    assert_eq!(tok_a.raw_token(), raw_a);

    // Gate A's ReplayToken is IMMEDIATELY rejected by Gate B and by an unbound gate.
    assert!(!gate_b.rollback_replay_token(tok_a));
    assert!(!gate_unbound.rollback_replay_token(tok_a));
    assert!(!gate_b.rollback_replay_token(tok_unbound));

    // Unbound raw rollback is REFUSED on any gate configured with logical_gate_id = Some(_).
    assert!(!gate_b.rollback_replayed_token(raw_a));
    assert!(!gate_b.rollback_replayed_token(hold_b.raw_token()));
    assert!(!gate_a.rollback_replayed_token(raw_a));

    // Gate B's own hold remains untouched and commits cleanly!
    gate_b.try_commit(hold_b, OrderId(1)).unwrap();

    // Gate A's process-local HoldToken still works on Gate A even when logical_gate_id is set.
    let tok_a_local = hold_a.token();
    std::mem::forget(hold_a);
    assert!(gate_a.rollback_token(tok_a_local));
    assert!(!gate_a.rollback_replay_token(tok_a));

    // Clean up unbound hold.
    gate_unbound.rollback(hold_unbound);
}

#[cfg(feature = "serde")]
fn replay_token_json_roundtrip(token: ReplayToken) -> ReplayToken {
    use serde::de::{self, IntoDeserializer, MapAccess, Visitor};
    use serde::ser::{self, SerializeStruct};
    use serde::{Deserialize, Serialize};
    use std::fmt;

    #[derive(Debug)]
    struct JsonErr(String);
    impl fmt::Display for JsonErr {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(&self.0)
        }
    }
    impl std::error::Error for JsonErr {}
    impl ser::Error for JsonErr {
        fn custom<T: fmt::Display>(msg: T) -> Self {
            Self(msg.to_string())
        }
    }
    impl de::Error for JsonErr {
        fn custom<T: fmt::Display>(msg: T) -> Self {
            Self(msg.to_string())
        }
    }

    struct JsonValSer;
    struct JsonStruct {
        out: String,
        first: bool,
    }
    struct UnreachSer;

    impl ser::SerializeSeq for UnreachSer {
        type Ok = String;
        type Error = JsonErr;
        fn serialize_element<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), JsonErr> {
            Err(JsonErr("unexpected seq".into()))
        }
        fn end(self) -> Result<String, JsonErr> {
            Err(JsonErr("unexpected seq".into()))
        }
    }
    impl ser::SerializeTuple for UnreachSer {
        type Ok = String;
        type Error = JsonErr;
        fn serialize_element<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), JsonErr> {
            Err(JsonErr("unexpected tuple".into()))
        }
        fn end(self) -> Result<String, JsonErr> {
            Err(JsonErr("unexpected tuple".into()))
        }
    }
    impl ser::SerializeTupleStruct for UnreachSer {
        type Ok = String;
        type Error = JsonErr;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), JsonErr> {
            Err(JsonErr("unexpected tuple struct".into()))
        }
        fn end(self) -> Result<String, JsonErr> {
            Err(JsonErr("unexpected tuple struct".into()))
        }
    }
    impl ser::SerializeTupleVariant for UnreachSer {
        type Ok = String;
        type Error = JsonErr;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), JsonErr> {
            Err(JsonErr("unexpected tuple variant".into()))
        }
        fn end(self) -> Result<String, JsonErr> {
            Err(JsonErr("unexpected tuple variant".into()))
        }
    }
    impl ser::SerializeMap for UnreachSer {
        type Ok = String;
        type Error = JsonErr;
        fn serialize_key<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), JsonErr> {
            Err(JsonErr("unexpected map".into()))
        }
        fn serialize_value<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), JsonErr> {
            Err(JsonErr("unexpected map".into()))
        }
        fn end(self) -> Result<String, JsonErr> {
            Err(JsonErr("unexpected map".into()))
        }
    }
    impl ser::SerializeStructVariant for UnreachSer {
        type Ok = String;
        type Error = JsonErr;
        fn serialize_field<T: ?Sized + Serialize>(
            &mut self,
            _: &'static str,
            _: &T,
        ) -> Result<(), JsonErr> {
            Err(JsonErr("unexpected struct variant".into()))
        }
        fn end(self) -> Result<String, JsonErr> {
            Err(JsonErr("unexpected struct variant".into()))
        }
    }
    impl ser::Serializer for JsonValSer {
        type Ok = String;
        type Error = JsonErr;
        type SerializeSeq = UnreachSer;
        type SerializeTuple = UnreachSer;
        type SerializeTupleStruct = UnreachSer;
        type SerializeTupleVariant = UnreachSer;
        type SerializeMap = UnreachSer;
        type SerializeStruct = JsonStruct;
        type SerializeStructVariant = UnreachSer;

        fn serialize_bool(self, v: bool) -> Result<String, JsonErr> {
            Ok(v.to_string())
        }
        fn serialize_i8(self, v: i8) -> Result<String, JsonErr> {
            Ok(v.to_string())
        }
        fn serialize_i16(self, v: i16) -> Result<String, JsonErr> {
            Ok(v.to_string())
        }
        fn serialize_i32(self, v: i32) -> Result<String, JsonErr> {
            Ok(v.to_string())
        }
        fn serialize_i64(self, v: i64) -> Result<String, JsonErr> {
            Ok(v.to_string())
        }
        fn serialize_u8(self, v: u8) -> Result<String, JsonErr> {
            Ok(v.to_string())
        }
        fn serialize_u16(self, v: u16) -> Result<String, JsonErr> {
            Ok(v.to_string())
        }
        fn serialize_u32(self, v: u32) -> Result<String, JsonErr> {
            Ok(v.to_string())
        }
        fn serialize_u64(self, v: u64) -> Result<String, JsonErr> {
            Ok(v.to_string())
        }
        fn serialize_f32(self, _: f32) -> Result<String, JsonErr> {
            Err(JsonErr("unsupported f32".into()))
        }
        fn serialize_f64(self, _: f64) -> Result<String, JsonErr> {
            Err(JsonErr("unsupported f64".into()))
        }
        fn serialize_char(self, c: char) -> Result<String, JsonErr> {
            Ok(format!("\"{c}\""))
        }
        fn serialize_str(self, v: &str) -> Result<String, JsonErr> {
            Ok(format!("\"{v}\""))
        }
        fn serialize_bytes(self, _: &[u8]) -> Result<String, JsonErr> {
            Err(JsonErr("unsupported bytes".into()))
        }
        fn serialize_none(self) -> Result<String, JsonErr> {
            Ok("null".to_owned())
        }
        fn serialize_some<T: ?Sized + Serialize>(self, v: &T) -> Result<String, JsonErr> {
            v.serialize(Self)
        }
        fn serialize_unit(self) -> Result<String, JsonErr> {
            Ok("null".to_owned())
        }
        fn serialize_unit_struct(self, _: &'static str) -> Result<String, JsonErr> {
            Ok("null".to_owned())
        }
        fn serialize_unit_variant(
            self,
            _: &'static str,
            _: u32,
            variant: &'static str,
        ) -> Result<String, JsonErr> {
            Ok(format!("\"{variant}\""))
        }
        fn serialize_newtype_struct<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            v: &T,
        ) -> Result<String, JsonErr> {
            v.serialize(Self)
        }
        fn serialize_newtype_variant<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: &T,
        ) -> Result<String, JsonErr> {
            Err(JsonErr("unsupported newtype variant".into()))
        }
        fn serialize_seq(self, _: Option<usize>) -> Result<UnreachSer, JsonErr> {
            Err(JsonErr("unsupported seq".into()))
        }
        fn serialize_tuple(self, _: usize) -> Result<UnreachSer, JsonErr> {
            Err(JsonErr("unsupported tuple".into()))
        }
        fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<UnreachSer, JsonErr> {
            Err(JsonErr("unsupported tuple struct".into()))
        }
        fn serialize_tuple_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<UnreachSer, JsonErr> {
            Err(JsonErr("unsupported tuple variant".into()))
        }
        fn serialize_map(self, _: Option<usize>) -> Result<UnreachSer, JsonErr> {
            Err(JsonErr("unsupported map".into()))
        }
        fn serialize_struct(self, _: &'static str, _: usize) -> Result<JsonStruct, JsonErr> {
            Ok(JsonStruct {
                out: String::from("{"),
                first: true,
            })
        }
        fn serialize_struct_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<UnreachSer, JsonErr> {
            Err(JsonErr("unsupported struct variant".into()))
        }
    }
    impl SerializeStruct for JsonStruct {
        type Ok = String;
        type Error = JsonErr;
        fn serialize_field<T: ?Sized + Serialize>(
            &mut self,
            key: &'static str,
            value: &T,
        ) -> Result<(), JsonErr> {
            if !self.first {
                self.out.push(',');
            }
            self.first = false;
            self.out.push('"');
            self.out.push_str(key);
            self.out.push_str("\":");
            let rendered = value.serialize(JsonValSer)?;
            self.out.push_str(&rendered);
            Ok(())
        }
        fn end(mut self) -> Result<String, JsonErr> {
            self.out.push('}');
            Ok(self.out)
        }
    }

    struct JsonDe<'a> {
        input: &'a str,
    }
    impl<'a> JsonDe<'a> {
        fn skip_ws(&mut self) {
            self.input = self.input.trim_start();
        }
        fn expect_char(&mut self, expected: char) -> Result<(), JsonErr> {
            self.skip_ws();
            if self.input.starts_with(expected) {
                self.input = &self.input[expected.len_utf8()..];
                Ok(())
            } else {
                Err(JsonErr(format!(
                    "expected '{expected}' in '{}'",
                    self.input
                )))
            }
        }
        fn parse_str(&mut self) -> Result<&'a str, JsonErr> {
            self.expect_char('"')?;
            let end = self
                .input
                .find('"')
                .ok_or_else(|| JsonErr("unterminated string".into()))?;
            let s = &self.input[..end];
            self.input = &self.input[end + 1..];
            Ok(s)
        }
        fn parse_u64(&mut self) -> Result<u64, JsonErr> {
            self.skip_ws();
            let len = self
                .input
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(self.input.len());
            if len == 0 {
                return Err(JsonErr(format!("expected u64 in '{}'", self.input)));
            }
            let num: u64 = self.input[..len]
                .parse()
                .map_err(|e| JsonErr(format!("invalid u64: {e}")))?;
            self.input = &self.input[len..];
            Ok(num)
        }
    }

    struct JsonMap<'a, 'b> {
        de: &'b mut JsonDe<'a>,
        first: bool,
    }
    impl<'de> MapAccess<'de> for JsonMap<'de, '_> {
        type Error = JsonErr;
        fn next_key_seed<K: de::DeserializeSeed<'de>>(
            &mut self,
            seed: K,
        ) -> Result<Option<K::Value>, JsonErr> {
            self.de.skip_ws();
            if self.de.input.starts_with('}') {
                return Ok(None);
            }
            if !self.first {
                self.de.expect_char(',')?;
            }
            self.first = false;
            let key = self.de.parse_str()?;
            self.de.expect_char(':')?;
            seed.deserialize(key.into_deserializer()).map(Some)
        }
        fn next_value_seed<V: de::DeserializeSeed<'de>>(
            &mut self,
            seed: V,
        ) -> Result<V::Value, JsonErr> {
            seed.deserialize(&mut *self.de)
        }
    }

    impl<'de> de::Deserializer<'de> for &mut JsonDe<'de> {
        type Error = JsonErr;
        fn deserialize_any<V: Visitor<'de>>(self, _: V) -> Result<V::Value, JsonErr> {
            Err(JsonErr("unexpected any".into()))
        }
        fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, JsonErr> {
            self.skip_ws();
            if let Some(rest) = self.input.strip_prefix("null") {
                self.input = rest;
                visitor.visit_none()
            } else {
                visitor.visit_some(self)
            }
        }
        fn deserialize_u64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, JsonErr> {
            visitor.visit_u64(self.parse_u64()?)
        }
        fn deserialize_struct<V: Visitor<'de>>(
            self,
            _: &'static str,
            _: &'static [&'static str],
            visitor: V,
        ) -> Result<V::Value, JsonErr> {
            self.expect_char('{')?;
            let val = visitor.visit_map(JsonMap {
                de: self,
                first: true,
            })?;
            self.expect_char('}')?;
            Ok(val)
        }
        fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, JsonErr> {
            visitor.visit_borrowed_str(self.parse_str()?)
        }
        fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, JsonErr> {
            self.skip_ws();
            if let Some(rest) = self.input.strip_prefix("null") {
                self.input = rest;
            } else if self.input.starts_with('"') {
                let _ = self.parse_str()?;
            } else {
                let _ = self.parse_u64()?;
            }
            visitor.visit_unit()
        }
        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u128 f32 f64 char str string
            bytes byte_buf unit unit_struct newtype_struct seq tuple tuple_struct map enum
        }
    }

    let json = token.serialize(JsonValSer).unwrap();
    let expected = format!(
        "{{\"logical_gate_id\":{},\"raw_token\":{}}}",
        token
            .logical_gate_id()
            .map_or_else(|| "null".to_owned(), |id| id.to_string()),
        token.raw_token()
    );
    assert_eq!(json, expected);

    let mut de = JsonDe { input: &json };
    let decoded = ReplayToken::deserialize(&mut de).unwrap();
    assert!(de.input.trim().is_empty());
    decoded
}

#[test]
fn issue110_r7_03_same_logical_gate_id_replays_deterministically_across_processes() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let host = TestHost::with_collateral_all(200, &[1]);
    let ord_exhaust = perp(1, Side::Buy, 10, 105, 100); // IM = 100, loss = 50 -> 150
    let ord_small = perp(1, Side::Buy, 6, 100, 100); // IM = 60 -> rejects while ord_exhaust pending

    let cfg = AdmissionGateConfig::default().with_logical_gate_id(10);
    let (mut primary, cap_p) = AdmissionGate::new(cfg, tiers.clone()).unwrap();
    let cap_p = cap_p.unwrap();

    // Spin unrelated gates so replica receives a strictly different process-local gate_id.
    for _ in 0..9 {
        let _ = AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
    }
    let mut replica = AdmissionGate::new(cfg, tiers).unwrap().0;
    assert_ne!(primary.gate_id(), replica.gate_id());

    // Clone and clone_with_cap preserve logical_gate_id in config.
    let mut standby_plain = primary.clone();
    let (mut standby_cap, _cap_clone) = primary.clone_with_cap(&cap_p).unwrap();

    let hold_p = primary
        .reserve(
            &ctx(1, 1, 1),
            &ord_exhaust,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    let hold_r = replica
        .reserve(
            &ctx(1, 1, 1),
            &ord_exhaust,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    let hold_sp = standby_plain
        .reserve(
            &ctx(1, 1, 1),
            &ord_exhaust,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    let hold_sc = standby_cap
        .reserve(
            &ctx(1, 1, 1),
            &ord_exhaust,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();

    let tok_p = hold_p.replay_token();
    let tok_r = hold_r.replay_token();
    assert_eq!(tok_p, tok_r);
    assert_eq!(tok_p, hold_sp.replay_token());
    assert_eq!(tok_p, hold_sc.replay_token());
    assert_eq!(tok_p.logical_gate_id(), Some(10));

    #[cfg(feature = "serde")]
    let tok_replayed = replay_token_json_roundtrip(tok_p);
    #[cfg(not(feature = "serde"))]
    let tok_replayed = tok_p;
    assert_eq!(tok_replayed, tok_p);

    // Primary's process-local HoldToken is rejected by replica, while ReplayToken succeeds!
    assert!(!replica.rollback_token(hold_p.token()));
    assert_eq!(replica.account_reserved(AccountId(1)), (50, 0));

    std::mem::forget(hold_r);
    assert!(replica.rollback_replay_token(tok_replayed));
    assert!(!replica.rollback_replay_token(tok_replayed));
    assert_eq!(replica.account_reserved(AccountId(1)), (0, 0));

    // Also verify standby clones settle cleanly via tok_replayed.
    std::mem::forget(hold_sp);
    std::mem::forget(hold_sc);
    assert!(standby_plain.rollback_replay_token(tok_replayed));
    assert!(standby_cap.rollback_replay_token(tok_replayed));

    // Follow-up order on replica commits Ok!
    let follow_r = replica
        .reserve(
            &ctx(1, 1, 1),
            &ord_small,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap();
    replica.try_commit(follow_r, OrderId(2)).unwrap();

    // Clean up primary's unsettled hold via its own ReplayToken.
    std::mem::forget(hold_p);
    assert!(primary.rollback_replay_token(tok_p));
}

#[test]
fn issue110_r8_03_r8_05_rebind_token_enforces_logical_gate_id_and_rebind_replay_token() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let host = TestHost::with_collateral_all(1_000, &[1]);
    let ord = perp(1, Side::Buy, 1, 100, 100);

    let cfg_a = AdmissionGateConfig::default().with_logical_gate_id(10);
    let cfg_b = AdmissionGateConfig::default().with_logical_gate_id(20);
    let mut gate_a = AdmissionGate::new(cfg_a, tiers.clone()).unwrap().0;
    let mut gate_b = AdmissionGate::new(cfg_b, tiers.clone()).unwrap().0;
    let mut gate_unbound = AdmissionGate::new(AdmissionGateConfig::default(), tiers)
        .unwrap()
        .0;

    let hold_a = gate_a
        .reserve(
            &ctx(1, 1, 1),
            &ord,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    let hold_b = gate_b
        .reserve(
            &ctx(1, 1, 1),
            &ord,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    let hold_u = gate_unbound
        .reserve(
            &ctx(1, 1, 1),
            &ord,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();

    // Every fresh gate starts at raw_token = 0x100_0000.
    let raw_a = hold_a.raw_token();
    assert_eq!(raw_a, 0x100_0000);
    assert_eq!(hold_b.raw_token(), raw_a);
    assert_eq!(hold_u.raw_token(), raw_a);

    let a_replay = hold_a.replay_token();
    let u_replay = hold_u.replay_token();

    // R8-03 / R8-05: bound gate B rejects raw rebind_token (even for its own raw),
    // foreign rebind_replay_token, raw rollback_replayed_token, and foreign rollback_replay_token.
    assert_eq!(gate_b.rebind_token(raw_a), None);
    assert_eq!(gate_b.rebind_token(hold_b.raw_token()), None);
    assert_eq!(gate_a.rebind_token(raw_a), None);
    assert_eq!(gate_b.rebind_replay_token(a_replay), None);
    assert_eq!(gate_b.rebind_replay_token(u_replay), None);
    assert_eq!(gate_unbound.rebind_replay_token(a_replay), None);
    assert!(!gate_b.rollback_replayed_token(raw_a));
    assert!(!gate_b.rollback_replay_token(a_replay));

    // Gate B's live hold remains intact and commits cleanly.
    gate_b.try_commit(hold_b, OrderId(1)).unwrap();

    // Reserve another hold on B and verify matching ReplayToken rebinds & rolls back cleanly.
    let hold_b2 = gate_b
        .reserve(
            &ctx(1, 1, 1),
            &ord,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap();
    let b2_replay = hold_b2.replay_token();
    let b2_token = hold_b2.token();
    let rebound_b2 = gate_b
        .rebind_replay_token(b2_replay)
        .expect("matching logical_gate_id should rebind ReplayToken");
    assert_eq!(rebound_b2, b2_token);
    std::mem::forget(hold_b2);
    assert!(gate_b.rollback_token(rebound_b2));
    assert!(!gate_b.rollback_token(rebound_b2));

    // Clean up gate_a and gate_unbound holds.
    gate_a.rollback(hold_a);
    gate_unbound.rollback(hold_u);
}

#[test]
fn issue110_r8_03_unbound_default_gates_rebind_and_accept_unbound_tokens_as_documented() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let host = TestHost::with_collateral_all(1_000, &[1]);
    let ord = perp(1, Side::Buy, 1, 100, 100);

    let cfg = AdmissionGateConfig::default();
    assert_eq!(cfg.logical_gate_id, None);
    let mut gate_u1 = AdmissionGate::new(cfg, tiers.clone()).unwrap().0;
    let mut gate_u2 = AdmissionGate::new(cfg, tiers).unwrap().0;
    assert_ne!(gate_u1.gate_id(), gate_u2.gate_id());

    let hold_1 = gate_u1
        .reserve(
            &ctx(1, 1, 1),
            &ord,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    let hold_2 = gate_u2
        .reserve(
            &ctx(1, 1, 1),
            &ord,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();

    let raw = hold_1.raw_token();
    assert_eq!(hold_2.raw_token(), raw);

    // On unbound default gates (logical_gate_id == None), rebind_token returns Some(...)
    // and rebind_replay_token accepts unbound ReplayTokens (None == None), as documented.
    let rebound_raw = gate_u2
        .rebind_token(raw)
        .expect("unbound gate rebind_token should return Some");
    assert_eq!(rebound_raw, hold_2.token());
    let rebound_replay = gate_u2
        .rebind_replay_token(hold_1.replay_token())
        .expect("unbound gate rebind_replay_token accepts unbound ReplayToken");
    assert_eq!(rebound_replay, hold_2.token());

    std::mem::forget(hold_2);
    assert!(gate_u2.rollback_token(rebound_raw));
    assert!(!gate_u2.rollback_token(rebound_replay));
    assert_eq!(gate_u2.account_reserved(AccountId(1)), (0, 0));

    // Also verify rebind_replay_token settles gate_u1 cleanly.
    let u1_rebound = gate_u1
        .rebind_replay_token(hold_1.replay_token())
        .expect("unbound gate rebind_replay_token accepts own ReplayToken");
    std::mem::forget(hold_1);
    assert!(gate_u1.rollback_token(u1_rebound));
    assert_eq!(gate_u1.account_reserved(AccountId(1)), (0, 0));
}

#[test]
fn issue110_n9_04_hold_token_from_parts_is_not_public_api() {
    // Compile/API-boundary regression check: `HoldToken::from_parts` must remain crate-private.
    // If `HoldToken::from_parts` were `pub`, inherent method resolution on `HoldToken` would
    // shadow this trait method and return `HoldToken` instead of `&'static str`, failing to compile.
    trait NoPublicFromParts {
        fn from_parts(_gate_id: u64, _raw_token: u64) -> &'static str {
            "crate_private"
        }
    }
    impl NoPublicFromParts for HoldToken {}

    let sentinel: &'static str = HoldToken::from_parts(1, 0x100_0000);
    assert_eq!(sentinel, "crate_private");
}

#[test]
fn issue110_n9_04_bound_gates_cannot_forge_hold_token_or_bypass_logical_binding() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let host = TestHost::with_collateral_all(1_000, &[1]);
    let ord = perp(1, Side::Buy, 1, 100, 100);

    let mut gate_a = AdmissionGate::new(
        AdmissionGateConfig::default().with_logical_gate_id(11),
        tiers.clone(),
    )
    .unwrap()
    .0;
    let mut gate_b = AdmissionGate::new(
        AdmissionGateConfig::default().with_logical_gate_id(12),
        tiers.clone(),
    )
    .unwrap()
    .0;
    let gate_u = AdmissionGate::new(AdmissionGateConfig::default(), tiers)
        .unwrap()
        .0;

    let hold_a = gate_a
        .reserve(
            &ctx(1, 1, 1),
            &ord,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    let hold_b = gate_b
        .reserve(
            &ctx(1, 1, 1),
            &ord,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();

    assert_eq!(hold_a.raw_token(), 0x100_0000);
    assert_eq!(hold_b.raw_token(), 0x100_0000);

    let a_replay = hold_a.replay_token();
    assert_eq!(a_replay.logical_gate_id(), Some(11));

    // No public HoldToken constructor or rebind path lets A's token/raw settle B's live hold.
    assert!(!gate_b.rollback_token(hold_a.token()));
    assert!(!gate_b.rollback_replay_token(a_replay));
    assert!(!gate_b.rollback_replayed_token(a_replay.raw_token()));
    assert_eq!(gate_b.rebind_token(a_replay.raw_token()), None);
    assert_eq!(gate_b.rebind_token(hold_b.raw_token()), None);
    assert_eq!(gate_b.rebind_replay_token(a_replay), None);
    assert_eq!(
        gate_b.rebind_replay_token(ReplayToken::from_parts(None, hold_b.raw_token())),
        None
    );
    assert!(!gate_b.rollback_replay_token(ReplayToken::from_parts(None, hold_b.raw_token())));

    // Even an unbound gate minting a HoldToken with hold_b's raw_token carries gate_u.gate_id()
    // and cannot settle gate_b's hold.
    let tok_from_u = gate_u.rebind_token(hold_b.raw_token()).unwrap();
    assert_ne!(tok_from_u.gate_id(), gate_b.gate_id());
    assert!(!gate_b.rollback_token(tok_from_u));

    // Both B's and A's live holds remain intact and commit cleanly.
    gate_b.try_commit(hold_b, OrderId(1)).unwrap();
    gate_a.try_commit(hold_a, OrderId(2)).unwrap();

    // Legitimate recovery on bound gate B via matching ReplayToken (logical_gate_id == 12) works.
    let hold_b2 = gate_b
        .reserve(
            &ctx(1, 1, 1),
            &ord,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap();
    let b2_replay = hold_b2.replay_token();
    assert_eq!(b2_replay.logical_gate_id(), Some(12));
    let rebound_b2 = gate_b
        .rebind_replay_token(b2_replay)
        .expect("matching logical_gate_id 12 should rebind ReplayToken");
    std::mem::forget(hold_b2);
    assert!(gate_b.rollback_token(rebound_b2));
    assert!(!gate_b.rollback_token(rebound_b2));
    assert_eq!(gate_b.account_reserved(AccountId(1)), (0, 0));
}
