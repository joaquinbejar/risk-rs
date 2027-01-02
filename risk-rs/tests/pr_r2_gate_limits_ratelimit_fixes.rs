//! Regression tests for Round-2 PR (`fix/r2-rate-limit-and-gate-perf`),
//! covering issues #20 (R2-04 & R6), #8 (R2-03 gate side), #29 (R3), and #53.
#![allow(clippy::too_many_arguments)]

use std::collections::BTreeMap;

use risk_rs::{
    AccountId, BucketedSlidingWindow, HierarchicalGate, InstrumentId, InstrumentKind,
    KillSwitchMode, NewOrderInput, RejectReason, RiskContext, RiskError, RiskVerdict,
    ScopeAggregateThresholds, ScopeExposureView, ScopeKey, ScopeLimits, ScopeOrderLedger, Side,
    StrategyId, TimestampNs, UnderlyingId, VenueId,
};

#[derive(Default)]
struct MockScopeHost {
    scope_pos: BTreeMap<(ScopeKey, InstrumentId), i64>,
    scope_gross: BTreeMap<ScopeKey, i128>,
    scope_net: BTreeMap<ScopeKey, i128>,
    scope_equity: BTreeMap<ScopeKey, i128>,
}

impl ScopeExposureView for MockScopeHost {
    fn scope_position_lots(
        &self,
        scope: ScopeKey,
        instrument: InstrumentId,
    ) -> Result<i64, RiskError> {
        Ok(*self.scope_pos.get(&(scope, instrument)).unwrap_or(&0))
    }

    fn scope_gross_notional(&self, scope: ScopeKey) -> Result<i128, RiskError> {
        Ok(*self.scope_gross.get(&scope).unwrap_or(&0))
    }

    fn scope_net_notional(&self, scope: ScopeKey) -> Result<i128, RiskError> {
        Ok(*self.scope_net.get(&scope).unwrap_or(&0))
    }

    fn scope_equity_quanta(&self, scope: ScopeKey) -> Result<Option<i128>, RiskError> {
        Ok(self.scope_equity.get(&scope).copied())
    }
}

fn make_ctx(venue: u64, account: u64, strategy: u64, underlying: u64, inst: u64) -> RiskContext {
    RiskContext {
        venue: VenueId(venue),
        account: AccountId(account),
        strategy: StrategyId(strategy),
        underlying: UnderlyingId(underlying),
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

/// Issue #20 (R2-04 & R6): BucketedSlidingWindow tracks `nb + 1` epoch slots so the
/// covered span is always `>= window_ns` regardless of phase inside the current bucket.
#[test]
fn pr_r2_issue20_bucketed_sliding_window_always_covers_full_window_ns() {
    // R2-04 failing case 1: new(1, 127, 2, false) (bucket_width = 64).
    // Command at t = 127 (epoch 1) and t = 192 (epoch 3, 65 ns later) MUST NOT both pass.
    let mut bw1 = BucketedSlidingWindow::new(1, 127, 2, false).unwrap();
    assert!(bw1.check_and_record(TimestampNs(127), false));
    assert!(!bw1.check_and_record(TimestampNs(192), false));
    assert!(!bw1.check_and_record(TimestampNs(255), false));
    // Epoch 1 covers [64..128); at t = 256 (epoch 4), cur_min = 4 - 2 = 2 > 1 -> expired.
    assert!(bw1.check_and_record(TimestampNs(256), false));

    // R2-04 failing case 2: new(100, 1_000_000_000, 10, false).
    // 100 commands at t = 1_099_999_999 (epoch 10); 100 more at t = 2_000_000_000 (epoch 20,
    // 900_000_001 ns later) MUST all be rejected.
    let mut bw2 = BucketedSlidingWindow::new(100, 1_000_000_000, 10, false).unwrap();
    for _ in 0..100 {
        assert!(bw2.check_and_record(TimestampNs(1_099_999_999), false));
    }
    for _ in 0..100 {
        assert!(!bw2.check_and_record(TimestampNs(2_000_000_000), false));
    }
    // Expires at t = 2_100_000_000 (epoch 21, cur_min = 11 > 10).
    assert!(bw2.check_and_record(TimestampNs(2_100_000_000), false));

    // R6 failing case: new(1, 1_000, 10, false).
    // First at t = 99 (epoch 0), second at t = 1_000 (epoch 10, 901 ns later) MUST be rejected.
    let mut bw3 = BucketedSlidingWindow::new(1, 1_000, 10, false).unwrap();
    assert!(bw3.check_and_record(TimestampNs(99), false));
    assert!(!bw3.check_and_record(TimestampNs(1_000), false));
    assert!(!bw3.check_and_record(TimestampNs(1_099), false));
    assert!(bw3.check_and_record(TimestampNs(1_100), false));

    // Systematic phase sweep: for any (window_ns, nb) and any t1, no t2 < t1 + window_ns
    // can bypass max_commands = 1.
    for &(win_ns, nb) in &[(100_u64, 1_usize), (127, 2), (1_000, 10), (999, 7)] {
        let bw_ns = win_ns.div_ceil(nb as u64);
        for phase in 0..bw_ns.min(17) {
            let mut w = BucketedSlidingWindow::new(1, win_ns, nb, false).unwrap();
            let t1 = 10_000 + phase;
            assert!(w.check_and_record(TimestampNs(t1), false));
            for delta in [1_u64, win_ns / 2, win_ns - 1] {
                assert!(
                    !w.check_and_record(TimestampNs(t1 + delta), false),
                    "false accept for win={win_ns} nb={nb} t1={t1} delta={delta}"
                );
            }
        }
    }
}

/// Issue #8 (R2-03 gate side): `evaluate_compiled_with_replaced` nets out the replaced
/// live order's `(old_side, old_lots, old_notional)` before projecting `max_position_abs`,
/// `max_gross_notional`, `max_net_notional`, `max_leverage_bps`, and `same_side_resting`.
#[test]
fn pr_r2_issue8_evaluate_compiled_with_replaced_nets_live_order_at_scope_caps() {
    let c = make_ctx(1, 10_000, 1, 1, 10_000);
    let acct = ScopeKey::Account(c.account);
    let chain = c.scope_chain();
    let mut ledger = ScopeOrderLedger::new();
    ledger.register_scope_chain(&chain, c.instrument);

    // Resting Buy 10 @ 100 (notional 1_000), no filled position.
    ledger.record_commit_order(&chain, c.instrument, Side::Buy, 10, 1_000);

    let mut host = MockScopeHost::default();
    host.scope_equity.insert(acct, 1_000);

    // 1) max_position_abs = 10 + max_open_orders = 1
    let mut hg = HierarchicalGate::new();
    hg.set_scope_limits(
        acct,
        ScopeLimits {
            aggregates: ScopeAggregateThresholds {
                max_open_orders: Some(1),
                max_position_abs: Some(10),
                ..ScopeAggregateThresholds::default()
            },
            ..ScopeLimits::default()
        },
    )
    .unwrap();
    let rule = hg.compile_rule(&c);
    let reprice = perp(c.instrument.0, Side::Buy, 10, 99, 100);
    let size_down = perp(c.instrument.0, Side::Buy, 5, 100, 100);
    let size_up = perp(c.instrument.0, Side::Buy, 11, 100, 100);

    // Old path without replaced notional/lots rejects with PositionLimitExceeded.
    assert_eq!(
        hg.evaluate_compiled(
            &rule,
            &c,
            &reprice,
            0,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(1),
            true
        ),
        RiskVerdict::Rejected(RejectReason::PositionLimitExceeded)
    );
    // New path with replaced = Some((Buy, 10, 1_000)) approves reprice and size-down, rejects size-up.
    assert_eq!(
        hg.evaluate_compiled_with_replaced(
            &c,
            &rule,
            &reprice,
            0,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(1),
            Some((Side::Buy, 10, 1_000)),
        ),
        RiskVerdict::Approved
    );
    assert_eq!(
        hg.evaluate_compiled_with_replaced(
            &c,
            &rule,
            &size_down,
            0,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(1),
            Some((Side::Buy, 10, 1_000)),
        ),
        RiskVerdict::Approved
    );
    assert_eq!(
        hg.evaluate_compiled_with_replaced(
            &c,
            &rule,
            &size_up,
            0,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(1),
            Some((Side::Buy, 10, 1_000)),
        ),
        RiskVerdict::Rejected(RejectReason::PositionLimitExceeded)
    );

    // 2) max_gross_notional = 1_000 + max_leverage_bps = 10_000 (equity = 1_000)
    hg.set_scope_limits(
        acct,
        ScopeLimits {
            aggregates: ScopeAggregateThresholds {
                max_gross_notional: Some(1_000),
                max_leverage_bps: Some(10_000),
                ..ScopeAggregateThresholds::default()
            },
            ..ScopeLimits::default()
        },
    )
    .unwrap();
    let rule = hg.compile_rule(&c);
    let size_down_1 = perp(c.instrument.0, Side::Buy, 1, 100, 100);
    assert_eq!(
        hg.evaluate_compiled_with_replaced(
            &c,
            &rule,
            &reprice,
            0,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(2),
            Some((Side::Buy, 10, 1_000)),
        ),
        RiskVerdict::Approved
    );
    assert_eq!(
        hg.evaluate_compiled_with_replaced(
            &c,
            &rule,
            &size_down_1,
            0,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(2),
            Some((Side::Buy, 10, 1_000)),
        ),
        RiskVerdict::Approved
    );
    assert_eq!(
        hg.evaluate_compiled_with_replaced(
            &c,
            &rule,
            &size_up,
            0,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(2),
            Some((Side::Buy, 10, 1_000)),
        ),
        RiskVerdict::Rejected(RejectReason::GrossNotionalExceeded)
    );

    // Leverage cap alone (max_gross_notional = None, max_leverage_bps = 10_000):
    hg.set_scope_limits(
        acct,
        ScopeLimits {
            aggregates: ScopeAggregateThresholds {
                max_leverage_bps: Some(10_000),
                ..ScopeAggregateThresholds::default()
            },
            ..ScopeLimits::default()
        },
    )
    .unwrap();
    // Intentionally pass stale `rule` to verify epoch-mismatch fallback ALSO honors `replaced`!
    assert_eq!(
        hg.evaluate_compiled_with_replaced(
            &c,
            &rule,
            &reprice,
            0,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(3),
            Some((Side::Buy, 10, 1_000)),
        ),
        RiskVerdict::Approved
    );
    assert_eq!(
        hg.evaluate_compiled_with_replaced(
            &c,
            &rule,
            &size_up,
            0,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(3),
            Some((Side::Buy, 10, 1_000)),
        ),
        RiskVerdict::Rejected(RejectReason::LeverageExceeded)
    );

    // 3) max_net_notional = 1_000
    hg.set_scope_limits(
        acct,
        ScopeLimits {
            aggregates: ScopeAggregateThresholds {
                max_net_notional: Some(1_000),
                ..ScopeAggregateThresholds::default()
            },
            ..ScopeLimits::default()
        },
    )
    .unwrap();
    let rule = hg.compile_rule(&c);
    assert_eq!(
        hg.evaluate_compiled_with_replaced(
            &c,
            &rule,
            &size_down_1,
            0,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(4),
            Some((Side::Buy, 10, 1_000)),
        ),
        RiskVerdict::Approved
    );
    assert_eq!(
        hg.evaluate_compiled_with_replaced(
            &c,
            &rule,
            &size_up,
            0,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(4),
            Some((Side::Buy, 10, 1_000)),
        ),
        RiskVerdict::Rejected(RejectReason::NetNotionalExceeded)
    );

    // 4) same_side_resting in query_scope_pos: long +10, resting Sell 10@100, cap = 5.
    // Sizing down resting Sell 10 -> Sell 5 must be strictly reducing (`scope_red = true`)!
    let mut sell_ledger = ScopeOrderLedger::new();
    sell_ledger.record_commit_order(&chain, c.instrument, Side::Sell, 10, 1_000);
    host.scope_pos.insert((acct, c.instrument), 10);
    host.scope_gross.insert(acct, 1_000);
    hg.set_scope_limits(
        acct,
        ScopeLimits {
            aggregates: ScopeAggregateThresholds {
                max_position_abs: Some(5),
                max_gross_notional: Some(100),
                ..ScopeAggregateThresholds::default()
            },
            ..ScopeLimits::default()
        },
    )
    .unwrap();
    let rule = hg.compile_rule(&c);
    let sell5 = perp(c.instrument.0, Side::Sell, 5, 100, 100);
    assert_eq!(
        hg.evaluate_compiled_with_replaced(
            &c,
            &rule,
            &sell5,
            10,
            0,
            &host,
            &sell_ledger,
            None,
            TimestampNs(5),
            Some((Side::Sell, 10, 1_000)),
        ),
        RiskVerdict::Approved
    );
}

/// Issue #29 (R3): Realistic population (6 scopes, 100k accounts, 10k strategies, 1k
/// underlyings, 10k sparse instruments >= 1_000_000) with SplitMix64 open-addressing
/// hash tables and pre-sizing / pre-registration helpers.
#[test]
fn pr_r2_issue29_realistic_population_parity_and_pre_sizing() {
    let lim = ScopeLimits {
        max_order_qty: Some(1_000),
        max_order_notional: Some(10_u128.pow(12)),
        aggregates: ScopeAggregateThresholds {
            max_open_orders: Some(1_000_000),
            max_position_abs: Some(1_000_000),
            max_gross_notional: Some(10_u128.pow(15)),
            max_net_notional: Some(10_u128.pow(15)),
            max_leverage_bps: None,
            open_order_limit: None,
        },
        ..ScopeLimits::default()
    };

    let mut hg = HierarchicalGate::with_sparse_capacities(0, 96_000, 6_000, 0, 10_000);
    let mut ledger = ScopeOrderLedger::with_capacity(96_000, 10_000);
    ledger.reserve_sparse_scopes(0, 96_000, 6_000, 0, 10_000);

    hg.set_scope_limits(ScopeKey::Global, lim).unwrap();
    hg.set_scope_limits(ScopeKey::Venue(VenueId(1)), lim)
        .unwrap();
    ledger.register_scope(ScopeKey::Global);
    ledger.register_scope(ScopeKey::Venue(VenueId(1)));

    for a in 0..100_000_u64 {
        let k = ScopeKey::Account(AccountId(a));
        hg.set_scope_limits(k, lim).unwrap();
        ledger.register_scope(k);
    }
    for s in 0..10_000_u64 {
        let k = ScopeKey::Strategy(StrategyId(s));
        hg.set_scope_limits(k, lim).unwrap();
        ledger.register_scope(k);
    }
    for u in 0..1_000_u64 {
        let k = ScopeKey::Underlying(UnderlyingId(u));
        hg.set_scope_limits(k, lim).unwrap();
        ledger.register_scope(k);
    }
    for i in 0..10_000_u64 {
        let k = ScopeKey::Instrument(InstrumentId(1_000_000 + i));
        hg.set_scope_limits(k, lim).unwrap();
        ledger.register_scope(k);
    }

    assert_eq!(hg.sparse_scope_count(), 95_904 + 5_904 + 10_000);
    assert_eq!(ledger.sparse_scope_count(), 95_904 + 5_904 + 10_000);

    // Override a few sparse accounts & instruments to verify exact lookup + rule compilation.
    hg.set_scope_limits(
        ScopeKey::Account(AccountId(77_777)),
        ScopeLimits {
            max_order_qty: Some(4),
            ..lim
        },
    )
    .unwrap();
    hg.set_scope_limits(
        ScopeKey::Instrument(InstrumentId(1_005_432)),
        ScopeLimits {
            kill_switch: KillSwitchMode::Halted,
            ..lim
        },
    )
    .unwrap();

    let host = MockScopeHost::default();
    let mut rng = 0x9E37_79B9_7F4A_7C15_u64;
    for _ in 0..1_000 {
        rng = rng
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let r = rng >> 16;
        let inst = 1_000_000 + (r % 10_000);
        let cx = RiskContext {
            venue: VenueId(1),
            account: AccountId((r >> 8) % 100_000),
            strategy: StrategyId((r >> 20) % 10_000),
            underlying: UnderlyingId((r >> 30) % 1_000),
            instrument: InstrumentId(inst),
        };
        let o = perp(inst, Side::Buy, 5, 100, 100);
        let rule = hg.compile_rule(&cx);
        let v_eval = hg.evaluate(&cx, &o, 10, 0, &host, &ledger, None, TimestampNs(10));
        let v_comp = hg.evaluate_compiled(
            &rule,
            &cx,
            &o,
            10,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(10),
            false,
        );
        assert_eq!(v_eval, v_comp);
    }

    // Specific overridden sparse keys must reject accurately.
    let cx_qty = make_ctx(1, 77_777, 5_000, 10, 1_000_123);
    assert_eq!(
        hg.evaluate(
            &cx_qty,
            &perp(1_000_123, Side::Buy, 5, 100, 100),
            0,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(10),
        ),
        RiskVerdict::Rejected(RejectReason::OrderQtyExceeded)
    );
    let cx_halt = make_ctx(1, 50_000, 5_000, 10, 1_005_432);
    assert_eq!(
        hg.evaluate(
            &cx_halt,
            &perp(1_005_432, Side::Buy, 1, 100, 100),
            0,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(10),
        ),
        RiskVerdict::Rejected(RejectReason::KillSwitchHalted)
    );
}

/// Issue #53: `ScopeOrderLedger::inst_exposures` reclaims zeroed `(ScopeKey, InstrumentId)`
/// entries via backward-shift deletion and reuses slab slots without unbounded growth.
#[test]
fn pr_r2_issue53_inst_exposures_reclaims_zeroed_entries_and_reuses_slab_slots() {
    let mut ledger = ScopeOrderLedger::new();
    let acct = AccountId(50_000);
    let strat = StrategyId(60_000);
    let venue = VenueId(5_000);
    let underlying = UnderlyingId(5_000);

    // 1) Sequential churn across 5_000 distinct sparse instruments:
    // Each commit creates sparse (ScopeKey, InstrumentId) entries for the 6 scopes,
    // and fill/release returns them to zero -> removed and slab slots recycled!
    for i in 0..5_000_u64 {
        let inst = InstrumentId(1_000_000 + i);
        let chain = make_ctx(venue.0, acct.0, strat.0, underlying.0, inst.0).scope_chain();
        ledger.record_commit_order(&chain, inst, Side::Buy, 10, 1_000);
        assert_eq!(ledger.active_inst_exposure_count(), 6);
        assert_eq!(ledger.resting_lots(ScopeKey::Account(acct), inst), (10, 0));

        // Partial fill, then release remaining -> back to zero -> all 6 removed!
        ledger.record_fill_order(&chain, inst, Side::Buy, 4, 400);
        assert_eq!(ledger.active_inst_exposure_count(), 6);
        ledger.record_release_order(&chain, inst, Side::Buy, 6, 600);
        assert_eq!(ledger.active_inst_exposure_count(), 0);
        assert_eq!(ledger.resting_lots(ScopeKey::Account(acct), inst), (0, 0));
        assert_eq!(
            ledger.resting_notionals(ScopeKey::Account(acct), inst),
            (0, 0)
        );
    }
    // Slab stayed bounded to the peak concurrency (6 entries), NOT 5_000 * 6 = 30_000!
    assert_eq!(ledger.inst_exposure_slab_len(), 6);

    // 2) Overlapping resting orders on the same (scope, instrument), plus replace-to-zero,
    // plus backward-shift deletion correctness with 200 concurrent sparse entries.
    let mut active_insts = Vec::new();
    for i in 0..200_u64 {
        let inst = InstrumentId(2_000_000 + i);
        let chain = make_ctx(venue.0, acct.0, strat.0, underlying.0, inst.0).scope_chain();
        ledger.record_commit_order(&chain, inst, Side::Buy, 10 + i, 100 * (10 + i as u128));
        active_insts.push(inst);
    }
    // Remove every even instrument (half via release, half via replace-to-zero).
    for (idx, &inst) in active_insts.iter().enumerate() {
        let chain = make_ctx(venue.0, acct.0, strat.0, underlying.0, inst.0).scope_chain();
        if idx % 2 == 0 {
            if idx % 4 == 0 {
                ledger.record_release_order(
                    &chain,
                    inst,
                    Side::Buy,
                    10 + idx as u64,
                    100 * (10 + idx as u128),
                );
            } else {
                ledger.record_replace_order(
                    &chain,
                    inst,
                    Side::Buy,
                    10 + idx as u64,
                    100 * (10 + idx as u128),
                    Side::Buy,
                    0,
                    0,
                );
                ledger.record_release(&chain);
            }
        }
    }
    // Every odd instrument must still report its exact resting lots & notionals after backward shifts!
    for (idx, &inst) in active_insts.iter().enumerate() {
        let expected = if idx % 2 == 1 {
            (10 + idx as u64, 0)
        } else {
            (0, 0)
        };
        assert_eq!(
            ledger.resting_lots(ScopeKey::Account(acct), inst),
            expected,
            "idx={idx}"
        );
    }
    // Release remaining odd instruments -> active count returns to 0.
    for (idx, &inst) in active_insts.iter().enumerate() {
        if idx % 2 == 1 {
            let chain = make_ctx(venue.0, acct.0, strat.0, underlying.0, inst.0).scope_chain();
            ledger.record_release_order(
                &chain,
                inst,
                Side::Buy,
                10 + idx as u64,
                100 * (10 + idx as u128),
            );
        }
    }
    assert_eq!(ledger.active_inst_exposure_count(), 0);

    // 3) Calling record_fill_order / record_release_order on an absent sparse pair does not insert.
    let ghost_inst = InstrumentId(9_999_999);
    let ghost_chain = make_ctx(venue.0, acct.0, strat.0, underlying.0, ghost_inst.0).scope_chain();
    ledger.record_fill_order(&ghost_chain, ghost_inst, Side::Buy, 1, 100);
    ledger.record_release_order(&ghost_chain, ghost_inst, Side::Buy, 1, 100);
    assert_eq!(ledger.active_inst_exposure_count(), 0);

    // 4) pre_register_scopes & pre_register_scope_instruments bulk helpers work end-to-end.
    let mut bulk = ScopeOrderLedger::new();
    bulk.pre_register_scopes(&[
        ScopeKey::Global,
        ScopeKey::Account(AccountId(10_001)),
        ScopeKey::Strategy(StrategyId(10_002)),
        ScopeKey::Instrument(InstrumentId(10_003)),
    ]);
    assert_eq!(bulk.sparse_scope_count(), 3);
    bulk.pre_register_scope_instruments(&[
        (ScopeKey::Account(AccountId(10_001)), InstrumentId(10_003)),
        (ScopeKey::Strategy(StrategyId(10_002)), InstrumentId(10_003)),
    ]);
    assert_eq!(bulk.active_inst_exposure_count(), 3);
}

#[cfg(feature = "serde")]
#[test]
fn pr_r2_issue25_and_29_slotmap_serde_roundtrip_with_free_slots() {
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
            Err(SerErr("non-string map unsupported".into()))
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

    let mut hg = HierarchicalGate::new();
    let lim = ScopeLimits {
        max_order_qty: Some(42),
        aggregates: ScopeAggregateThresholds {
            max_open_orders: Some(7),
            max_position_abs: Some(50),
            ..ScopeAggregateThresholds::default()
        },
        ..ScopeLimits::default()
    };
    hg.set_scope_limits(ScopeKey::Global, lim).unwrap();
    hg.set_scope_limits(ScopeKey::Venue(VenueId(5_001)), lim)
        .unwrap();
    hg.set_scope_limits(ScopeKey::Account(AccountId(5_002)), lim)
        .unwrap();
    hg.set_scope_limits(ScopeKey::Strategy(StrategyId(5_003)), lim)
        .unwrap();
    hg.set_scope_limits(ScopeKey::Underlying(UnderlyingId(5_004)), lim)
        .unwrap();
    hg.set_scope_limits(ScopeKey::Instrument(InstrumentId(5_005)), lim)
        .unwrap();

    let encoded_hg = hg.serialize(ValSer).unwrap();
    let decoded_hg = HierarchicalGate::deserialize(ValDe(encoded_hg)).unwrap();
    assert_eq!(decoded_hg, hg);

    let mut ledger = ScopeOrderLedger::new();
    let c1 = make_ctx(5_001, 5_002, 5_003, 5_004, 5_005);
    let c2 = make_ctx(5_001, 5_002, 5_003, 5_004, 5_006);
    ledger.record_commit_order(&c1.scope_chain(), c1.instrument, Side::Buy, 5, 500);
    ledger.record_commit_order(&c2.scope_chain(), c2.instrument, Side::Sell, 3, 300);
    // Remove c1 so SlotMap has freed slab slots + backward-shifted buckets before roundtrip!
    ledger.record_release_order(&c1.scope_chain(), c1.instrument, Side::Buy, 5, 500);

    let encoded_ledger = ledger.serialize(ValSer).unwrap();
    let decoded_ledger = ScopeOrderLedger::deserialize(ValDe(encoded_ledger)).unwrap();
    assert_eq!(decoded_ledger, ledger);
    assert_eq!(
        decoded_ledger.resting_lots(ScopeKey::Account(c2.account), c2.instrument),
        (0, 3)
    );
}
