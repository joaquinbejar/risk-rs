//! Regression tests for Round-6 `AdmissionGate` performance and footprint fixes:
//! - #64 (R4P-01): Compact split probe/body 4-way rule cache (`RuleCacheTag` <= 64 B,
//!   NOOP rules store/read 0 bodies, direct bump/reuse body pool, capacity-scaled
//!   set count, cold `Clone`, and 16k/65k context scaling).
//! - #78 (R4P-02): `rollback_token` `O(1)` via self-locating gate-bound `(gen40^tag | slot)`
//!   token (no linear scan over freed `pending_holds` slab).

use std::cell::Cell;
use std::collections::BTreeMap;
use std::time::Instant;

use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig, HoldToken,
    InstrumentId, InstrumentKind, LinearTierTable, NewOrderInput, OrderId, PositionEntry,
    RejectReason, RiskContext, RiskError, ScopeAggregateThresholds, ScopeExposureView, ScopeKey,
    ScopeLimits, Side, StrategyId, TimestampNs, UnderlyingId, VenueId, ZeroFeeModel,
};

#[derive(Default)]
struct TestHost {
    cash: BTreeMap<AccountId, i128>,
    collateral: BTreeMap<AccountId, i128>,
    positions: BTreeMap<AccountId, Vec<PositionEntry>>,
    open_positions_calls: Cell<usize>,
}

impl TestHost {
    fn with_collateral(col: i128) -> Self {
        let mut h = Self::default();
        h.collateral.insert(AccountId(1), col);
        h.cash.insert(AccountId(1), col);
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
        self.open_positions_calls
            .set(self.open_positions_calls.get() + 1);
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
        Ok(Some(100_000_000))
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

fn configure_6_level_limits(gate: &mut AdmissionGate, strat_count: u64, with_strat_limits: bool) {
    gate.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Global,
            ScopeLimits {
                max_order_qty: Some(1_000),
                aggregates: ScopeAggregateThresholds {
                    max_open_orders: Some(1_000_000),
                    ..ScopeAggregateThresholds::default()
                },
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    gate.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Venue(VenueId(1)),
            ScopeLimits {
                max_order_notional: Some(10_000_000),
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    gate.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Account(AccountId(1)),
            ScopeLimits {
                max_order_qty: Some(500),
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    gate.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Underlying(UnderlyingId(1)),
            ScopeLimits {
                max_order_qty: Some(250),
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    gate.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Instrument(InstrumentId(1)),
            ScopeLimits {
                max_order_qty: Some(100),
                ..ScopeLimits::default()
            },
        )
        .unwrap();

    if with_strat_limits {
        for s in 1..=strat_count {
            let cap = if s % 2 == 0 { 10 } else { 20 };
            gate.hierarchy_mut()
                .set_scope_limits(
                    ScopeKey::Strategy(StrategyId(s)),
                    ScopeLimits {
                        max_order_qty: Some(cap),
                        ..ScopeLimits::default()
                    },
                )
                .unwrap();
        }
    }
}

#[test]
fn issue64_cold_clone_parity_and_epoch_invalidation() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let mut gate = AdmissionGate::new(AdmissionGateConfig::with_capacities(4_096), tiers)
        .unwrap()
        .0;
    gate.reserve_rule_cache_capacity(131_072);
    configure_6_level_limits(&mut gate, 256, true);
    let host = TestHost::with_collateral(100_000_000);

    // Warm rule cache across 256 strategies and create 1 resting + 1 pending order on original gate.
    for s in 1..=256_u64 {
        let h = gate
            .reserve_with_positions_version(
                &ctx(1, s, 1),
                &perp(1, Side::Buy, 5, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(s),
                1,
            )
            .unwrap();
        if s == 1 {
            gate.commit(h, OrderId(100));
        } else {
            gate.rollback(h);
        }
    }
    let orig_pending = gate
        .reserve_with_positions_version(
            &ctx(1, 2, 1),
            &perp(1, Side::Buy, 5, 105, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(300),
            1,
        )
        .unwrap();
    let orig_tok = orig_pending.token();

    // Clone after reserve_rule_cache_capacity(131_072): cold rule cache in clone must be fast and isolated.
    let t_clone = Instant::now();
    let mut cloned = gate.clone();
    let dt_first_clone = t_clone.elapsed();
    assert_ne!(cloned.gate_id(), gate.gate_id());
    // Cold clone cannot settle original gate's pending hold.
    assert!(!cloned.rollback_token(orig_tok));
    let (returned_hold, err) = cloned
        .try_commit_or_return(orig_pending, OrderId(101))
        .unwrap_err();
    assert_eq!(err, RejectReason::InvalidState);
    gate.rollback(returned_hold.expect("foreign hold returned"));

    // Cloned gate preserves committed resting order (5@100 => IM 5) and 6-level limits.
    let h_c = cloned
        .reserve_with_positions_version(
            &ctx(1, 1, 1),
            &perp(1, Side::Buy, 20, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(400),
            1,
        )
        .unwrap();
    cloned.rollback(h_c);
    assert_eq!(
        cloned
            .reserve_with_positions_version(
                &ctx(1, 1, 1),
                &perp(1, Side::Buy, 21, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(401),
                1,
            )
            .unwrap_err(),
        RejectReason::OrderQtyExceeded
    );

    // Mutating cloned gate's hierarchy bumps only cloned's epoch and invalidates its rule cache.
    cloned
        .hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Strategy(StrategyId(1)),
            ScopeLimits {
                max_order_qty: Some(4),
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    assert_eq!(
        cloned
            .reserve_with_positions_version(
                &ctx(1, 1, 1),
                &perp(1, Side::Buy, 5, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(402),
                1,
            )
            .unwrap_err(),
        RejectReason::OrderQtyExceeded
    );
    // Original gate still enforces qty 20 on Strategy 1.
    let h_orig_ok = gate
        .reserve_with_positions_version(
            &ctx(1, 1, 1),
            &perp(1, Side::Buy, 20, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(403),
            1,
        )
        .unwrap();
    gate.rollback(h_orig_ok);

    // Repeated cloning of a gate with 131_072 rule cache slots stays fast (cold rule cache).
    let t_batch = Instant::now();
    for _ in 0..32 {
        let c2 = gate.clone();
        assert_ne!(c2.gate_id(), gate.gate_id());
    }
    let dt_batch = t_batch.elapsed();
    assert!(
        dt_first_clone.as_millis() < 250 && dt_batch.as_millis() < 1_000,
        "cloning gate took too long: first={dt_first_clone:?}, 32x={dt_batch:?}"
    );
}

#[test]
fn issue64_many_contexts_16k_and_65k_correctness_and_scaling() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let host = TestHost::with_collateral(100_000_000);

    // 1) Correctness across K = 16_384 and K = 65_536 contexts:
    //    both no-limits (NOOP path) and 6-level limits (with & without reserve_rule_cache_capacity).
    for &(k_count, reserve_cache, with_limits) in &[
        (16_384_u64, false, false),
        (16_384_u64, true, false),
        (16_384_u64, false, true),
        (16_384_u64, true, true),
        (65_536_u64, true, false),
        (65_536_u64, true, true),
    ] {
        let mut gate =
            AdmissionGate::new(AdmissionGateConfig::with_capacities(4_096), tiers.clone())
                .unwrap()
                .0;
        if reserve_cache {
            gate.reserve_rule_cache_capacity((k_count as usize) * 2);
        }
        gate.pre_register(AccountId(1), &ctx(1, 1, 1).scope_chain());
        for s in 1..=k_count {
            gate.register_scope(ScopeKey::Strategy(StrategyId(s)));
        }
        if with_limits {
            configure_6_level_limits(&mut gate, k_count, true);
        }

        // Two round-robin passes so pass 2 exercises cached hits when reserve_cache == true.
        for pass in 0..2_u64 {
            for s in 1..=k_count {
                let c = ctx(1, s, 1);
                let allowed_qty = if with_limits {
                    if s % 2 == 0 { 10 } else { 20 }
                } else {
                    10
                };
                let ok_hold = gate
                    .reserve_with_positions_version(
                        &c,
                        &perp(1, Side::Buy, allowed_qty, 100, 100),
                        &host,
                        &host,
                        &ZeroFeeModel,
                        None,
                        None,
                        TimestampNs(pass * 100_000 + s),
                        1,
                    )
                    .unwrap();
                gate.rollback(ok_hold);

                if with_limits && (s & 255) == 0 {
                    let err = gate
                        .reserve_with_positions_version(
                            &c,
                            &perp(1, Side::Buy, allowed_qty + 1, 100, 100),
                            &host,
                            &host,
                            &ZeroFeeModel,
                            None,
                            None,
                            TimestampNs(pass * 100_000 + s),
                            1,
                        )
                        .unwrap_err();
                    assert_eq!(err, RejectReason::OrderQtyExceeded);
                }
            }
        }

        if with_limits {
            // Epoch invalidation on last strategy must take effect immediately.
            gate.hierarchy_mut()
                .set_scope_limits(
                    ScopeKey::Strategy(StrategyId(k_count)),
                    ScopeLimits {
                        max_order_qty: Some(3),
                        ..ScopeLimits::default()
                    },
                )
                .unwrap();
            let err = gate
                .reserve_with_positions_version(
                    &ctx(1, k_count, 1),
                    &perp(1, Side::Buy, 4, 100, 100),
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(999_999),
                    1,
                )
                .unwrap_err();
            assert_eq!(err, RejectReason::OrderQtyExceeded);
        }
    }

    // 2) Distinct aggregate rules across 1,024 strategies on default 512-way cache:
    //    forces body eviction & slot recycling in rule_cache_bodies without leaking or panicking.
    {
        let mut gate = AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone())
            .unwrap()
            .0;
        gate.pre_register(AccountId(1), &ctx(1, 1, 1).scope_chain());
        for s in 1..=1_024_u64 {
            gate.register_scope(ScopeKey::Strategy(StrategyId(s)));
            gate.hierarchy_mut()
                .set_scope_limits(
                    ScopeKey::Strategy(StrategyId(s)),
                    ScopeLimits {
                        aggregates: ScopeAggregateThresholds {
                            max_open_orders: Some(if s % 3 == 0 { 0 } else { 100 }),
                            ..ScopeAggregateThresholds::default()
                        },
                        ..ScopeLimits::default()
                    },
                )
                .unwrap();
        }
        for round in 0..2_u64 {
            for s in 1..=1_024_u64 {
                let res = gate.reserve_with_positions_version(
                    &ctx(1, s, 1),
                    &perp(1, Side::Buy, 1, 100, 100),
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(round * 2_000 + s),
                    1,
                );
                if s % 3 == 0 {
                    assert_eq!(res.unwrap_err(), RejectReason::MaxOpenOrdersExceeded);
                } else {
                    gate.rollback(res.unwrap());
                }
            }
        }
    }

    // 3) Latency scaling probe: K=1 vs K=16_384 with reserve_rule_cache_capacity(32_768).
    let measure_k = |k_count: usize, with_limits: bool| -> u128 {
        let mut gate =
            AdmissionGate::new(AdmissionGateConfig::with_capacities(4_096), tiers.clone())
                .unwrap()
                .0;
        gate.reserve_rule_cache_capacity((k_count * 2).max(512));
        gate.pre_register(AccountId(1), &ctx(1, 1, 1).scope_chain());
        for s in 1..=k_count as u64 {
            gate.register_scope(ScopeKey::Strategy(StrategyId(s)));
        }
        if with_limits {
            configure_6_level_limits(&mut gate, k_count as u64, false);
            for s in 1..=k_count as u64 {
                gate.hierarchy_mut()
                    .set_scope_limits(
                        ScopeKey::Strategy(StrategyId(s)),
                        ScopeLimits {
                            max_order_qty: Some(50),
                            ..ScopeLimits::default()
                        },
                    )
                    .unwrap();
            }
        }
        let ctxs: Vec<RiskContext> = (1..=k_count as u64).map(|s| ctx(1, s, 1)).collect();
        let ord = perp(1, Side::Buy, 5, 100, 100);
        // Warm all K contexts once.
        for c in &ctxs {
            let h = gate
                .reserve_with_positions_version(
                    c,
                    &ord,
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(1),
                    1,
                )
                .unwrap();
            gate.rollback(h);
        }
        let iters = 65_536_usize;
        let t0 = Instant::now();
        for i in 0..iters {
            let c = &ctxs[i % k_count];
            let h = gate
                .reserve_with_positions_version(
                    c,
                    &ord,
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(2 + i as u64),
                    1,
                )
                .unwrap();
            gate.rollback(h);
        }
        t0.elapsed().as_nanos()
    };

    for with_limits in [false, true] {
        let ns_1 = measure_k(1, with_limits).max(1);
        let ns_16k = measure_k(16_384, with_limits);
        let ns_65k = measure_k(65_536, with_limits);
        // Compact <=64B tag array fits in L2/L3 even at 131k slots, so K=16k and K=65k stay fast.
        let max_factor = if cfg!(debug_assertions) { 6 } else { 4 };
        assert!(
            ns_16k <= ns_1 * max_factor + 2_000_000,
            "K=16k regressed vs K=1 (with_limits={with_limits}): K=1={ns_1}ns, K=16k={ns_16k}ns"
        );
        assert!(
            ns_65k <= ns_1 * max_factor + 2_000_000,
            "K=65k regressed vs K=1 (with_limits={with_limits}): K=1={ns_1}ns, K=65k={ns_65k}ns"
        );
    }
}

#[test]
fn issue78_rollback_token_o1_after_50k_pending_peak_and_exact_release() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let peak = 50_000_usize;
    let mut gate = AdmissionGate::new(AdmissionGateConfig::with_capacities(peak), tiers)
        .unwrap()
        .0;
    let host = TestHost::with_collateral(100_000_000);
    let c = ctx(1, 1, 1);
    gate.pre_register(AccountId(1), &c.scope_chain());
    let ord = perp(1, Side::Buy, 10, 105, 100); // IM = 100, frag_loss = 50

    // Peak pending_holds at 50,000 concurrent holds, then roll all back.
    let mut holds = Vec::with_capacity(peak);
    for i in 0..peak as u64 {
        let h = gate
            .reserve_with_positions_version(
                &c,
                &ord,
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1 + i),
                1,
            )
            .unwrap();
        holds.push(h);
    }
    assert_eq!(gate.account_reserved(AccountId(1)), (50 * peak as i128, 0));
    for h in holds {
        gate.rollback(h);
    }
    assert_eq!(gate.account_reserved(AccountId(1)), (0, 0));

    // Measure normal reserve + rollback(hold) vs reserve + rollback_token(token).
    let iters = 2_000_u64;
    let t_hold = Instant::now();
    for i in 0..iters {
        let h = gate
            .reserve_with_positions_version(
                &c,
                &ord,
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(100_000 + i),
                1,
            )
            .unwrap();
        gate.rollback(h);
    }
    let dt_hold = t_hold.elapsed().as_nanos().max(1);

    let t_tok = Instant::now();
    for i in 0..iters {
        let h = gate
            .reserve_with_positions_version(
                &c,
                &ord,
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(200_000 + i),
                1,
            )
            .unwrap();
        let tok = h.token();
        std::mem::forget(h);
        assert!(gate.rollback_token(tok));
    }
    let dt_tok = t_tok.elapsed().as_nanos();
    assert_eq!(gate.account_reserved(AccountId(1)), (0, 0));

    // Also measure unknown/already-settled tokens (must also be O(1), no slab scan).
    let t_unknown = Instant::now();
    for i in 0..iters {
        let unknown_tok: HoldToken = gate.rebind_token(0xDEAD_0000_0000_0000 | i).unwrap();
        assert!(!gate.rollback_token(unknown_tok));
    }
    let dt_unknown = t_unknown.elapsed().as_nanos();

    let factor = if cfg!(debug_assertions) { 6 } else { 4 };
    assert!(
        dt_tok <= dt_hold * factor + 2_000_000,
        "rollback_token regressed toward O(peak): hold={dt_hold}ns, token={dt_tok}ns"
    );
    assert!(
        dt_unknown <= dt_hold * factor + 2_000_000,
        "unknown rollback_token regressed toward O(peak): hold={dt_hold}ns, unknown={dt_unknown}ns"
    );
}

#[test]
fn issue78_self_locating_token_generation_and_slot_reuse_safety() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let mut gate = AdmissionGate::new(AdmissionGateConfig::default(), tiers)
        .unwrap()
        .0;
    let host = TestHost::with_collateral(150);
    let c = ctx(1, 1, 1);
    let ord = perp(1, Side::Buy, 10, 105, 100); // IM = 100, frag_loss = 50 -> exact 150

    // Invalid sentinel tokens must return false cleanly.
    assert!(!gate.rollback_token(gate.rebind_token(0).unwrap()));
    assert!(!gate.rollback_token(gate.rebind_token(u64::MAX).unwrap()));
    assert!(!gate.rollback_replayed_token(0));
    assert!(!gate.rollback_replayed_token(u64::MAX));

    let h1 = gate
        .reserve(
            &c,
            &ord,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    let tok1 = h1.token();
    assert_ne!(tok1.raw_token(), 0);
    assert_eq!(gate.account_reserved(AccountId(1)), (50, 0));
    // Locked collateral rejects a second order.
    assert_eq!(
        gate.reserve(
            &c,
            &perp(1, Side::Buy, 1, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap_err(),
        RejectReason::InsufficientCollateral
    );

    // Roll back via token; keep h1 forgotten since token settled it.
    assert!(gate.rollback_token(tok1));
    assert!(!gate.rollback_token(tok1));
    assert_eq!(gate.account_reserved(AccountId(1)), (0, 0));
    // Trying to commit the already token-settled hold must fail safely without corrupting state.
    assert_eq!(
        gate.try_commit(h1, OrderId(1)).unwrap_err(),
        RejectReason::InvalidState
    );
    assert_eq!(gate.account_reserved(AccountId(1)), (0, 0));

    // Next reserve reuses slot 0 with bumped generation; stale tok1 must NOT affect h2!
    let h2 = gate
        .reserve(
            &c,
            &ord,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(3),
        )
        .unwrap();
    let tok2 = h2.token();
    assert_ne!(tok2, tok1);
    assert_eq!(
        tok2.raw_token() & 0x00FF_FFFF,
        tok1.raw_token() & 0x00FF_FFFF
    );
    assert!(!gate.rollback_token(tok1));
    assert_eq!(gate.account_reserved(AccountId(1)), (50, 0));

    // Rolling back tok2 releases h2 accurately.
    std::mem::forget(h2);
    assert!(gate.rollback_token(tok2));
    assert_eq!(gate.account_reserved(AccountId(1)), (0, 0));
}
