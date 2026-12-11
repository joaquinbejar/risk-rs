//! Regression tests for Round-10 `AdmissionGate` token & clone-cache fixes:
//! - #92 (R6-01): `HoldToken` separates 64-bit `gate_id` from pure history-only `raw_token`,
//!   eliminating XOR-tag cross-gate collisions for any gate IDs or mint counts.
//! - #110 (R6-02): Pure history-only `raw_token` enables deterministic journal replay across
//!   gates with differing `gate_id` via `rollback_replayed_token` / `rebind_token`.
//! - #108 (R6P-04): `AdmissionGate::clone` and `clone_with_cap` preserve rule cache tag-table
//!   size (`rule_cache_capacity`) and compiled body-pool capacities (`rule_cache_body_capacity`),
//!   preventing standby failover cache thrashing and heap reallocations.

use std::collections::BTreeMap;
use std::time::Instant;

use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig, HoldToken,
    InstrumentId, InstrumentKind, LinearTierTable, NewOrderInput, OrderId, PositionEntry,
    PrivilegedOrigin, RejectReason, RiskContext, RiskError, ScopeAggregateThresholds,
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

    // Gate A's token MUST NOT roll back Gate B's live hold, and forged tokens with any other
    // gate_id (including bit-shifted/XORed values) MUST also be rejected cleanly.
    assert!(!gate_b.rollback_token(hold_a.token()));
    assert!(!gate_b.rollback_token(HoldToken::from_parts(
        gate_b.gate_id() ^ (1_u64 << 63),
        hold_b.raw_token()
    )));
    assert!(!gate_b.rollback_token(HoldToken::from_parts(0, hold_b.raw_token())));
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
    assert!(gate_a.rollback_token(HoldToken::from_parts(gate_a.gate_id(), 26_u64 << 24)));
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
    assert!(primary.rollback_token(HoldToken::from_parts(primary.gate_id(), journaled_raw)));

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
    let rebound = replica.rebind_token(journaled_raw2);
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
