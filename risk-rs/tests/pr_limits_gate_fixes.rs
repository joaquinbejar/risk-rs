//! Regression tests for PR-R1 (`fix/limits-gate-ratelimit`), covering issues
//! #8, #13, #15, #18, #20, #22, #25, #29, and #32.
#![allow(clippy::too_many_arguments)]

use std::collections::BTreeMap;

use risk_rs::limits::{compute_order_notional_with_ref, effective_order_notional_price};
use risk_rs::{
    AccountId, BucketedSlidingWindow, HierarchicalGate, InstrumentId, InstrumentKind,
    KillSwitchMode, NewOrderInput, OrderCheckInput, OrderLimits, PreTradeGate, ReferenceQuote,
    RejectReason, RingSlidingWindow, RiskContext, RiskError, RiskVerdict, ScopeAggregateThresholds,
    ScopeExposureView, ScopeKey, ScopeLimits, ScopeOrderLedger, Side, StrategyId, TimestampNs,
    UnderlyingId, VenueId, compute_order_notional,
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

fn ctx(account: u64, inst: u64) -> RiskContext {
    make_ctx(1, account, 1, 1, inst)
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

/// Issue #8: ScopeOrderLedger tracks per-(ScopeKey, InstrumentId) resting lots & notionals,
/// and HierarchicalGate incorporates resting + candidate same-side exposure into
/// max_position_abs, max_gross_notional, max_leverage_bps, and max_net_notional.
#[test]
fn issue_8_resting_orders_enforced_in_scope_caps() {
    let mut hg = HierarchicalGate::new();
    let acct = ScopeKey::Account(AccountId(1));
    hg.set_scope_limits(
        acct,
        ScopeLimits {
            aggregates: ScopeAggregateThresholds {
                max_position_abs: Some(10),
                max_gross_notional: Some(1_000),
                max_net_notional: Some(1_000),
                ..ScopeAggregateThresholds::default()
            },
            ..ScopeLimits::default()
        },
    )
    .unwrap();

    let host = MockScopeHost::default();
    let mut ledger = ScopeOrderLedger::new();
    let c = ctx(1, 1);
    let chain = c.scope_chain();
    ledger.register_scope_chain(&chain, InstrumentId(1));

    // First Buy 10 @ 100 (notional 1_000) is approved and committed.
    let buy10 = perp(1, Side::Buy, 10, 100, 100);
    assert_eq!(
        hg.evaluate(&c, &buy10, 0, 0, &host, &ledger, None, TimestampNs(1)),
        RiskVerdict::Approved
    );
    ledger.record_commit_order(&chain, InstrumentId(1), Side::Buy, 10, 1_000);

    assert_eq!(ledger.resting_lots(acct, InstrumentId(1)), (10, 0));
    assert_eq!(ledger.resting_notionals(acct, InstrumentId(1)), (1_000, 0));
    assert_eq!(ledger.scope_resting_gross_notional(acct), 1_000);
    assert_eq!(ledger.scope_resting_net_notional(acct), 1_000);

    // Probe b11 scenario: stacking a second Buy 10 @ 100 MUST be rejected!
    assert_eq!(
        hg.evaluate(&c, &buy10, 0, 0, &host, &ledger, None, TimestampNs(2)),
        RiskVerdict::Rejected(RejectReason::PositionLimitExceeded)
    );

    // Even a Buy 1 @ 100 must fail max_position_abs = 10 because 10 resting + 1 = 11 > 10.
    let buy1 = perp(1, Side::Buy, 1, 100, 100);
    assert_eq!(
        hg.evaluate(&c, &buy1, 0, 0, &host, &ledger, None, TimestampNs(3)),
        RiskVerdict::Rejected(RejectReason::PositionLimitExceeded)
    );

    // Partial fill of 4 lots leaves 6 resting lots (notional 600).
    ledger.record_fill_order(&chain, InstrumentId(1), Side::Buy, 4, 400);
    assert_eq!(ledger.resting_lots(acct, InstrumentId(1)), (6, 0));
    assert_eq!(ledger.resting_notionals(acct, InstrumentId(1)), (600, 0));
    assert_eq!(ledger.scope_resting_gross_notional(acct), 600);
    assert_eq!(ledger.scope_resting_net_notional(acct), 600);

    // Release remaining 6 lots -> back to zero resting exposure.
    ledger.record_release_order(&chain, InstrumentId(1), Side::Buy, 6, 600);
    assert_eq!(ledger.open_orders(acct), 0);
    assert_eq!(ledger.resting_lots(acct, InstrumentId(1)), (0, 0));
    assert_eq!(ledger.scope_resting_gross_notional(acct), 0);
    assert_eq!(ledger.scope_resting_net_notional(acct), 0);
}

#[test]
fn issue_8_resting_sell_cannot_mask_buy_under_max_net_and_gross_notional() {
    let mut hg = HierarchicalGate::new();
    let acct = ScopeKey::Account(AccountId(1));
    hg.set_scope_limits(
        acct,
        ScopeLimits {
            aggregates: ScopeAggregateThresholds {
                max_gross_notional: Some(1_500),
                max_net_notional: Some(1_000),
                ..ScopeAggregateThresholds::default()
            },
            ..ScopeLimits::default()
        },
    )
    .unwrap();

    let host = MockScopeHost::default();
    let mut ledger = ScopeOrderLedger::new();
    let c1 = ctx(1, 1);
    let c2 = ctx(1, 2);

    // Resting Buy 10 @ 100 on inst 1, resting Sell 10 @ 100 on inst 2.
    ledger.record_commit_order(&c1.scope_chain(), InstrumentId(1), Side::Buy, 10, 1_000);
    ledger.record_commit_order(&c2.scope_chain(), InstrumentId(2), Side::Sell, 10, 1_000);
    assert_eq!(ledger.scope_resting_gross_notional(acct), 2_000);
    assert_eq!(ledger.scope_resting_net_notional(acct), 0);

    // Candidate Buy 1 @ 100 on inst 1: gross = 2_100 > 1_500 -> GrossNotionalExceeded.
    let buy1 = perp(1, Side::Buy, 1, 100, 100);
    assert_eq!(
        hg.evaluate(&c1, &buy1, 0, 0, &host, &ledger, None, TimestampNs(1)),
        RiskVerdict::Rejected(RejectReason::GrossNotionalExceeded)
    );

    // With only max_net_notional = 1_000: resting Sell 10 (1_000) CANNOT net against
    // resting Buy 10 (1_000) + candidate Buy 1 (100) = 1_100 > 1_000!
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
    assert_eq!(
        hg.evaluate(&c1, &buy1, 0, 0, &host, &ledger, None, TimestampNs(2)),
        RiskVerdict::Rejected(RejectReason::NetNotionalExceeded)
    );

    // Replace resting Buy 10 (1_000) -> Buy 5 (500) via record_replace_order.
    ledger.record_replace_order(
        &c1.scope_chain(),
        InstrumentId(1),
        Side::Buy,
        10,
        1_000,
        Side::Buy,
        5,
        500,
    );
    assert_eq!(ledger.resting_lots(acct, InstrumentId(1)), (5, 0));
    // Now 500 + 100 = 600 <= 1_000 -> Approved!
    assert_eq!(
        hg.evaluate(&c1, &buy1, 0, 0, &host, &ledger, None, TimestampNs(3)),
        RiskVerdict::Approved
    );
}

/// Issue #13: Strictly position-reducing orders are allowed even when
/// max_position_abs, max_gross_notional, max_leverage_bps (or equity <= 0),
/// or max_net_notional (when reducing net) are reached/exceeded, in both
/// HierarchicalGate and PreTradeGate.
#[test]
fn issue_13_strictly_reducing_orders_allowed_in_hierarchical_and_pretrade_gates() {
    // 1) PreTradeGate: current_position = +20, max_position_abs = 10 -> Sell 5 allowed!
    let mut pre = PreTradeGate::new();
    pre.set_limits(
        1,
        OrderLimits {
            max_order_qty: Some(100),
            max_position_abs: Some(10),
            max_open_orders: Some(10),
        },
    );
    let sell_reduce = OrderCheckInput {
        instrument_id: 1,
        side: Side::Sell,
        qty: 5,
        current_position: 20,
        open_orders: 0,
        resting_reducing: 0,
    };
    assert_eq!(pre.evaluate(&sell_reduce), RiskVerdict::Approved);

    // PreTradeGate: short position -20, Buy 5 allowed even with max_position_abs = 0.
    pre.set_limits(
        1,
        OrderLimits {
            max_order_qty: Some(100),
            max_position_abs: Some(0),
            max_open_orders: Some(10),
        },
    );
    let buy_reduce = OrderCheckInput {
        instrument_id: 1,
        side: Side::Buy,
        qty: 5,
        current_position: -20,
        open_orders: 0,
        resting_reducing: 0,
    };
    assert_eq!(pre.evaluate(&buy_reduce), RiskVerdict::Approved);

    // PreTradeGate: flipping past 0 beyond max_position_abs = 10 (+20 -> -15) MUST reject!
    pre.set_limits(
        1,
        OrderLimits {
            max_order_qty: Some(100),
            max_position_abs: Some(10),
            max_open_orders: Some(10),
        },
    );
    let sell_flip = OrderCheckInput {
        instrument_id: 1,
        side: Side::Sell,
        qty: 35,
        current_position: 20,
        open_orders: 0,
        resting_reducing: 0,
    };
    assert_eq!(
        pre.evaluate(&sell_flip),
        RiskVerdict::Rejected(RejectReason::PositionLimitExceeded)
    );

    // 2) HierarchicalGate (probe b10 scenarios):
    let acct = ScopeKey::Account(AccountId(1));
    let ledger = ScopeOrderLedger::new();
    let c = ctx(1, 1);

    // 2a) Gross notional cap = 1_000, current gross = 1_000 (long 10 @ 100), Sell 5 allowed.
    let mut hg = HierarchicalGate::new();
    hg.set_scope_limits(
        acct,
        ScopeLimits {
            aggregates: ScopeAggregateThresholds {
                max_gross_notional: Some(1_000),
                ..ScopeAggregateThresholds::default()
            },
            ..ScopeLimits::default()
        },
    )
    .unwrap();
    let mut host = MockScopeHost::default();
    host.scope_gross.insert(acct, 1_000);
    host.scope_pos.insert((acct, InstrumentId(1)), 10);
    let sell5 = perp(1, Side::Sell, 5, 100, 100);
    assert_eq!(
        hg.evaluate(&c, &sell5, 10, 0, &host, &ledger, None, TimestampNs(1)),
        RiskVerdict::Approved
    );
    // Risk-increasing Buy 5 on the same state MUST reject with GrossNotionalExceeded.
    let buy5 = perp(1, Side::Buy, 5, 100, 100);
    assert_eq!(
        hg.evaluate(&c, &buy5, 10, 0, &host, &ledger, None, TimestampNs(1)),
        RiskVerdict::Rejected(RejectReason::GrossNotionalExceeded)
    );

    // 2b) Position cap = 10, current pos = 20, Sell 5 allowed; Sell 35 (flip to -15) rejected.
    hg.set_scope_limits(
        acct,
        ScopeLimits {
            aggregates: ScopeAggregateThresholds {
                max_position_abs: Some(10),
                ..ScopeAggregateThresholds::default()
            },
            ..ScopeLimits::default()
        },
    )
    .unwrap();
    host.scope_pos.insert((acct, InstrumentId(1)), 20);
    assert_eq!(
        hg.evaluate(&c, &sell5, 20, 0, &host, &ledger, None, TimestampNs(2)),
        RiskVerdict::Approved
    );
    let sell35 = perp(1, Side::Sell, 35, 100, 100);
    assert_eq!(
        hg.evaluate(&c, &sell35, 20, 0, &host, &ledger, None, TimestampNs(2)),
        RiskVerdict::Rejected(RejectReason::PositionLimitExceeded)
    );

    // 2c) Leverage cap exceeded AND equity <= 0: reducing Sell 5 allowed, Buy 5 rejected.
    hg.set_scope_limits(
        acct,
        ScopeLimits {
            aggregates: ScopeAggregateThresholds {
                max_leverage_bps: Some(10_000),
                max_net_notional: Some(1_000),
                ..ScopeAggregateThresholds::default()
            },
            ..ScopeLimits::default()
        },
    )
    .unwrap();
    host.scope_gross.insert(acct, 2_000);
    host.scope_net.insert(acct, 2_000);
    host.scope_equity.insert(acct, 0); // equity <= 0!
    assert_eq!(
        hg.evaluate(&c, &sell5, 20, 0, &host, &ledger, None, TimestampNs(3)),
        RiskVerdict::Approved
    );
    assert_eq!(
        hg.evaluate(&c, &buy5, 20, 0, &host, &ledger, None, TimestampNs(3)),
        RiskVerdict::Rejected(RejectReason::LeverageExceeded)
    );
    host.scope_equity.insert(acct, -500);
    assert_eq!(
        hg.evaluate(&c, &sell5, 20, 0, &host, &ledger, None, TimestampNs(4)),
        RiskVerdict::Approved
    );
}

/// Issue #15: check_scope_with_replace and HierarchicalGate::evaluate_compiled(..., replaces_existing)
/// allow replacements/resizes at max_open_orders while rejecting new orders.
#[test]
fn issue_15_replace_allowed_at_max_open_orders() {
    let mut hg = HierarchicalGate::new();
    let acct = ScopeKey::Account(AccountId(1));
    hg.set_scope_limits(
        acct,
        ScopeLimits {
            aggregates: ScopeAggregateThresholds {
                max_open_orders: Some(1),
                ..ScopeAggregateThresholds::default()
            },
            ..ScopeLimits::default()
        },
    )
    .unwrap();

    let mut ledger = ScopeOrderLedger::new();
    let c = ctx(1, 1);
    let chain = c.scope_chain();
    ledger.record_commit(&chain);
    assert_eq!(ledger.open_orders(acct), 1);

    // Direct ledger check_scope vs check_scope_with_replace:
    assert_eq!(
        ledger.check_scope(acct, Some(1), None, false, false),
        Err(RejectReason::MaxOpenOrdersExceeded)
    );
    assert_eq!(
        ledger.check_scope_with_replace(acct, Some(1), None, false, false, true),
        Ok(())
    );

    // Gate evaluate (new order) rejects at limit; evaluate_compiled(..., replaces_existing=true) approves.
    let host = MockScopeHost::default();
    let ord = perp(1, Side::Buy, 5, 99, 100);
    let rule = hg.compile_rule(&c);

    assert_eq!(
        hg.evaluate(&c, &ord, 0, 0, &host, &ledger, None, TimestampNs(1)),
        RiskVerdict::Rejected(RejectReason::MaxOpenOrdersExceeded)
    );
    assert_eq!(
        hg.evaluate_compiled(
            &rule,
            &c,
            &ord,
            0,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(1),
            false
        ),
        RiskVerdict::Rejected(RejectReason::MaxOpenOrdersExceeded)
    );
    assert_eq!(
        hg.evaluate_compiled(
            &rule,
            &c,
            &ord,
            0,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(1),
            true
        ),
        RiskVerdict::Approved
    );
}

/// Issue #18: Aggressive low-limit sells use max(limit, reference_or_mark) so they
/// cannot bypass max_order_notional, max_gross_notional, max_net_notional, or leverage caps.
#[test]
fn issue_18_sell_notional_floored_at_mark_or_reference_price() {
    let sell_low_limit = perp(1, Side::Sell, 1_000, 1, 100);
    assert_eq!(effective_order_notional_price(&sell_low_limit, None), 100);
    assert_eq!(compute_order_notional(&sell_low_limit).unwrap(), 100_000);

    // Quote with higher mark/index overrides zero order.mark_price_ticks too.
    let sell_zero_mark = perp(1, Side::Sell, 1_000, 1, 0);
    let quote = ReferenceQuote {
        index_ticks: 100,
        mark_ticks: Some(120),
        best_bid_ticks: Some(119),
        best_ask_ticks: Some(121),
        timestamp: TimestampNs(1),
        ..ReferenceQuote::default()
    };
    assert_eq!(
        compute_order_notional_with_ref(&sell_zero_mark, Some(&quote)).unwrap(),
        120_000
    );

    // Buy orders still use limit_price_ticks.
    let buy_low = perp(1, Side::Buy, 10, 50, 100);
    assert_eq!(compute_order_notional(&buy_low).unwrap(), 500);

    // Probe b14: max_order_notional = 1_000, mark = 100, Sell 1_000 @ limit 1 MUST reject!
    let mut hg = HierarchicalGate::new();
    hg.set_scope_limits(
        ScopeKey::Global,
        ScopeLimits {
            max_order_notional: Some(1_000),
            ..ScopeLimits::default()
        },
    )
    .unwrap();
    let host = MockScopeHost::default();
    let ledger = ScopeOrderLedger::new();
    let c = ctx(1, 1);
    assert_eq!(
        hg.evaluate(
            &c,
            &sell_low_limit,
            0,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(1)
        ),
        RiskVerdict::Rejected(RejectReason::OrderNotionalExceeded)
    );

    // Also blocks gross and net notional bypasses via low-limit sells.
    let mut hg_agg = HierarchicalGate::new();
    hg_agg
        .set_scope_limits(
            ScopeKey::Account(AccountId(1)),
            ScopeLimits {
                aggregates: ScopeAggregateThresholds {
                    max_gross_notional: Some(1_000),
                    max_net_notional: Some(1_000),
                    ..ScopeAggregateThresholds::default()
                },
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    assert_eq!(
        hg_agg.evaluate(
            &c,
            &sell_low_limit,
            0,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(1)
        ),
        RiskVerdict::Rejected(RejectReason::GrossNotionalExceeded)
    );
}

/// Issue #20: RingSlidingWindow enforces limits from TimestampNs(0) / t < window_ns,
/// and BucketedSlidingWindow covers at least window_ns via ceiling bucket width.
#[test]
fn issue_20_rate_limiter_zero_timestamp_and_bucket_coverage() {
    // Probe b06 / F16: RingSlidingWindow at t=0 and t < window_ns.
    let mut ring = RingSlidingWindow::new(2, 1_000_000_000, false).unwrap();
    assert!(ring.check_and_record(TimestampNs(0), false));
    assert!(ring.check_and_record(TimestampNs(0), false));
    assert!(!ring.check_and_record(TimestampNs(0), false));
    assert!(!ring.check_and_record(TimestampNs(5), false));
    assert!(!ring.check_and_record(TimestampNs(999_999_999), false));
    assert_eq!(ring.current_count(), 2);
    // Expires exactly at t = 1_000_000_000.
    assert!(ring.check_and_record(TimestampNs(1_000_000_000), false));
    assert!(ring.check_and_record(TimestampNs(1_000_000_000), false));
    assert!(!ring.check_and_record(TimestampNs(1_000_000_000), false));

    // Probe b17: BucketedSlidingWindow(1, 127, 64, false) MUST reject 64ns later.
    let mut bw = BucketedSlidingWindow::new(1, 127, 64, false).unwrap();
    assert!(bw.check_and_record(TimestampNs(1_000), false));
    assert!(!bw.check_and_record(TimestampNs(1_064), false));
    assert!(!bw.check_and_record(TimestampNs(1_126), false));
    // Bucket width = div_ceil(127, 64) = 2; 64 + 1 tracked epochs cover [500..=564] at epoch 564
    // (since t = 1_001 in epoch 500 is < 127ns from t = 1_127); expires at t = 1_130 (epoch 565).
    assert!(!bw.check_and_record(TimestampNs(1_128), false));
    assert!(bw.check_and_record(TimestampNs(1_130), false));
}

/// Issue #22: ctx.instrument != order.instrument_id is rejected with InvalidState.
#[test]
fn issue_22_mismatched_context_instrument_rejected() {
    let hg = HierarchicalGate::new();
    let host = MockScopeHost::default();
    let ledger = ScopeOrderLedger::new();
    let mismatched_ctx = ctx(1, 1);
    let ord = perp(2, Side::Buy, 5, 100, 100);
    let rule = hg.compile_rule(&mismatched_ctx);

    assert_eq!(
        hg.evaluate(
            &mismatched_ctx,
            &ord,
            0,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(1)
        ),
        RiskVerdict::Rejected(RejectReason::InvalidState)
    );
    assert_eq!(
        hg.evaluate_compiled(
            &rule,
            &mismatched_ctx,
            &ord,
            0,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(1),
            false
        ),
        RiskVerdict::Rejected(RejectReason::InvalidState)
    );
    let mut cancel = ord;
    cancel.is_cancel = true;
    assert_eq!(
        hg.evaluate(
            &mismatched_ctx,
            &cancel,
            0,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(1)
        ),
        RiskVerdict::Rejected(RejectReason::InvalidState)
    );
}

/// Issue #29: Dense storage across all 6 tiers + sparse fallback + evaluate_compiled
/// equivalence and automatic epoch refresh.
#[test]
fn issue_29_dense_and_sparse_tiers_and_compiled_rule_refresh() {
    let mut hg = HierarchicalGate::new();
    let mut ledger = ScopeOrderLedger::new();

    // Configure dense (< 4096) and sparse (>= 4096) scopes across all tiers.
    let dense_ctx = make_ctx(10, 20, 30, 40, 50);
    let sparse_ctx = make_ctx(10_000, 20_000, 30_000, 40_000, 50_000);

    for c in [&dense_ctx, &sparse_ctx] {
        hg.set_scope_limits(
            ScopeKey::Venue(c.venue),
            ScopeLimits {
                max_order_qty: Some(100),
                ..ScopeLimits::default()
            },
        )
        .unwrap();
        hg.set_scope_limits(
            ScopeKey::Account(c.account),
            ScopeLimits {
                aggregates: ScopeAggregateThresholds {
                    max_open_orders: Some(2),
                    max_position_abs: Some(15),
                    ..ScopeAggregateThresholds::default()
                },
                ..ScopeLimits::default()
            },
        )
        .unwrap();
        hg.set_scope_limits(
            ScopeKey::Strategy(c.strategy),
            ScopeLimits {
                max_order_notional: Some(2_000),
                ..ScopeLimits::default()
            },
        )
        .unwrap();
        hg.set_scope_limits(
            ScopeKey::Underlying(c.underlying),
            ScopeLimits {
                price_band_bps: Some(500),
                ..ScopeLimits::default()
            },
        )
        .unwrap();
        hg.set_scope_limits(
            ScopeKey::Instrument(c.instrument),
            ScopeLimits {
                max_order_qty: Some(12),
                ..ScopeLimits::default()
            },
        )
        .unwrap();
        ledger.register_scope_chain(&c.scope_chain(), c.instrument);
    }

    let host = MockScopeHost::default();
    let quote = ReferenceQuote {
        index_ticks: 100,
        mark_ticks: Some(100),
        best_bid_ticks: Some(99),
        best_ask_ticks: Some(101),
        timestamp: TimestampNs(10),
        ..ReferenceQuote::default()
    };

    for c in [&dense_ctx, &sparse_ctx] {
        let rule = hg.compile_rule(c);
        assert_eq!(rule.epoch, hg.config_epoch());

        let ok_ord = perp(c.instrument.0, Side::Buy, 10, 100, 100);
        assert_eq!(
            hg.evaluate(
                c,
                &ok_ord,
                0,
                0,
                &host,
                &ledger,
                Some(&quote),
                TimestampNs(10)
            ),
            RiskVerdict::Approved
        );
        assert_eq!(
            hg.evaluate_compiled(
                &rule,
                c,
                &ok_ord,
                0,
                0,
                &host,
                &ledger,
                Some(&quote),
                TimestampNs(10),
                false
            ),
            RiskVerdict::Approved
        );

        let too_big_qty = perp(c.instrument.0, Side::Buy, 13, 100, 100);
        assert_eq!(
            hg.evaluate_compiled(
                &rule,
                c,
                &too_big_qty,
                0,
                0,
                &host,
                &ledger,
                Some(&quote),
                TimestampNs(10),
                false
            ),
            RiskVerdict::Rejected(RejectReason::OrderQtyExceeded)
        );
    }

    // Mutate dense_ctx Instrument limit -> config_epoch advances; stale rule must auto-refresh!
    let stale_rule = hg.compile_rule(&dense_ctx);
    hg.set_scope_limits(
        ScopeKey::Instrument(dense_ctx.instrument),
        ScopeLimits {
            kill_switch: KillSwitchMode::Halted,
            ..ScopeLimits::default()
        },
    )
    .unwrap();
    let ok_ord = perp(dense_ctx.instrument.0, Side::Buy, 5, 100, 100);
    assert_eq!(
        hg.evaluate_compiled(
            &stale_rule,
            &dense_ctx,
            &ok_ord,
            0,
            0,
            &host,
            &ledger,
            Some(&quote),
            TimestampNs(10),
            false
        ),
        RiskVerdict::Rejected(RejectReason::KillSwitchHalted)
    );
}

/// Issue #32: Differential equivalence test of O(1) BucketedSlidingWindow against a
/// brute-force reference across slow advances, large jumps, backward clocks, and cancels.
#[test]
fn issue_32_bucketed_window_differential_against_reference() {
    struct ReferenceBucketed {
        buckets: Vec<u64>,
        bucket_epochs: Vec<u64>,
        bucket_width_ns: u64,
        num_buckets: usize,
        max_commands: u64,
        last_ts: u64,
        exempt_cancels: bool,
    }
    impl ReferenceBucketed {
        fn check_and_record(&mut self, now: TimestampNs, is_cancel: bool) -> bool {
            if is_cancel && self.exempt_cancels {
                return true;
            }
            let eff = now.0.max(self.last_ts);
            self.last_ts = eff;
            let cur_epoch = eff / self.bucket_width_ns;
            let nb = self.num_buckets as u64;
            let slot_count = self.buckets.len() as u64;
            let min_active = cur_epoch.saturating_sub(nb);
            let mut total = 0_u64;
            for i in 0..self.buckets.len() {
                if self.bucket_epochs[i] != u64::MAX && self.bucket_epochs[i] >= min_active {
                    total = total.saturating_add(self.buckets[i]);
                }
            }
            if total >= self.max_commands {
                return false;
            }
            let slot = (cur_epoch % slot_count) as usize;
            if self.bucket_epochs[slot] != cur_epoch {
                self.bucket_epochs[slot] = cur_epoch;
                self.buckets[slot] = 0;
            }
            self.buckets[slot] += 1;
            true
        }
    }

    for &(max_cmd, win_ns, nb) in &[(5_u64, 100_u64, 1_usize), (7, 127, 8), (12, 1_000, 64)] {
        let mut fast = BucketedSlidingWindow::new(max_cmd, win_ns, nb, true).unwrap();
        let bw = win_ns.div_ceil(nb as u64);
        let mut reference = ReferenceBucketed {
            buckets: vec![0; nb + 1],
            bucket_epochs: vec![u64::MAX; nb + 1],
            bucket_width_ns: bw,
            num_buckets: nb,
            max_commands: max_cmd,
            last_ts: 0,
            exempt_cancels: true,
        };

        let mut rng = 0x517c_c1b7_2722_0a95_u64;
        let mut ts = 0_u64;
        for step in 0..2_000_u64 {
            rng = rng
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let jump = match (rng >> 32) % 10 {
                0 => 0,                // same timestamp
                1 => 1,                // tiny step
                2 => win_ns * 3,       // jump across full window (delta >= nb)
                _ => (rng >> 16) % 25, // intra-window advance
            };
            // Every 50th step test backward timestamp handling.
            let call_ts = if step % 50 == 7 && ts > 5 {
                ts - 5
            } else {
                ts = ts.saturating_add(jump);
                ts
            };
            let is_cancel = (rng & 7) == 0;
            assert_eq!(
                fast.check_and_record(TimestampNs(call_ts), is_cancel),
                reference.check_and_record(TimestampNs(call_ts), is_cancel),
                "mismatch at step {step} ts={call_ts} nb={nb}"
            );
        }
    }

    // u64::MAX epoch boundary test with bucket_width_ns = 1.
    let mut edge = BucketedSlidingWindow::new(2, 4, 4, false).unwrap();
    assert!(edge.check_and_record(TimestampNs(u64::MAX - 1), false));
    assert!(edge.check_and_record(TimestampNs(u64::MAX), false));
    assert!(!edge.check_and_record(TimestampNs(u64::MAX), false));

    // Large bucket count check (65_536 buckets, O(1) amortized).
    let mut big = BucketedSlidingWindow::new(u64::MAX, 60_000_000_000, 65_536, false).unwrap();
    for i in 0..5_000_u64 {
        assert!(big.check_and_record(TimestampNs(i * 1_000_000), false));
    }
}

/// Issue #25: HierarchicalGate, ScopeOrderLedger, and BorrowTracker must serialize
/// all maps using JSON-compatible string/non-aggregate keys (never enum/tuple map keys).
#[cfg(feature = "serde")]
#[test]
fn issue_25_serde_rejects_no_non_string_map_keys_and_roundtrips() {
    use core::fmt;
    use risk_rs::{AssetId, BorrowTracker};
    use serde::ser::{
        SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant, SerializeTuple,
        SerializeTupleStruct, SerializeTupleVariant,
    };
    use serde::{Serialize, Serializer};

    #[derive(Debug)]
    struct JsonKeyError(String);
    impl fmt::Display for JsonKeyError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(&self.0)
        }
    }
    impl std::error::Error for JsonKeyError {}
    impl serde::ser::Error for JsonKeyError {
        fn custom<T: fmt::Display>(msg: T) -> Self {
            Self(msg.to_string())
        }
    }

    /// Minimal serializer matching serde_json's map-key constraint (`key must be a string`).
    struct JsonKeyCheckSerializer;
    struct KeyCheck;
    struct Sink;

    impl Serializer for JsonKeyCheckSerializer {
        type Ok = ();
        type Error = JsonKeyError;
        type SerializeSeq = Sink;
        type SerializeTuple = Sink;
        type SerializeTupleStruct = Sink;
        type SerializeTupleVariant = Sink;
        type SerializeMap = Sink;
        type SerializeStruct = Sink;
        type SerializeStructVariant = Sink;

        fn serialize_bool(self, _: bool) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_i8(self, _: i8) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_i16(self, _: i16) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_i32(self, _: i32) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_i64(self, _: i64) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_u8(self, _: u8) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_u16(self, _: u16) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_u32(self, _: u32) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_u64(self, _: u64) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_i128(self, _: i128) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_u128(self, _: u128) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_f32(self, _: f32) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_f64(self, _: f64) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_char(self, _: char) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_str(self, _: &str) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_bytes(self, _: &[u8]) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_none(self) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_some<T: ?Sized + Serialize>(self, v: &T) -> Result<(), JsonKeyError> {
            v.serialize(self)
        }
        fn serialize_unit(self) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_unit_struct(self, _: &'static str) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_unit_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
        ) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_newtype_struct<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            v: &T,
        ) -> Result<(), JsonKeyError> {
            v.serialize(self)
        }
        fn serialize_newtype_variant<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            v: &T,
        ) -> Result<(), JsonKeyError> {
            v.serialize(self)
        }
        fn serialize_seq(self, _: Option<usize>) -> Result<Sink, JsonKeyError> {
            Ok(Sink)
        }
        fn serialize_tuple(self, _: usize) -> Result<Sink, JsonKeyError> {
            Ok(Sink)
        }
        fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<Sink, JsonKeyError> {
            Ok(Sink)
        }
        fn serialize_tuple_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Sink, JsonKeyError> {
            Ok(Sink)
        }
        fn serialize_map(self, _: Option<usize>) -> Result<Sink, JsonKeyError> {
            Ok(Sink)
        }
        fn serialize_struct(self, _: &'static str, _: usize) -> Result<Sink, JsonKeyError> {
            Ok(Sink)
        }
        fn serialize_struct_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Sink, JsonKeyError> {
            Ok(Sink)
        }
    }

    impl Serializer for KeyCheck {
        type Ok = ();
        type Error = JsonKeyError;
        type SerializeSeq = Sink;
        type SerializeTuple = Sink;
        type SerializeTupleStruct = Sink;
        type SerializeTupleVariant = Sink;
        type SerializeMap = Sink;
        type SerializeStruct = Sink;
        type SerializeStructVariant = Sink;

        fn serialize_bool(self, _: bool) -> Result<(), JsonKeyError> {
            Err(JsonKeyError("key must be a string".into()))
        }
        fn serialize_i8(self, _: i8) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_i16(self, _: i16) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_i32(self, _: i32) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_i64(self, _: i64) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_u8(self, _: u8) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_u16(self, _: u16) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_u32(self, _: u32) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_u64(self, _: u64) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_i128(self, _: i128) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_u128(self, _: u128) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_f32(self, _: f32) -> Result<(), JsonKeyError> {
            Err(JsonKeyError("key must be a string".into()))
        }
        fn serialize_f64(self, _: f64) -> Result<(), JsonKeyError> {
            Err(JsonKeyError("key must be a string".into()))
        }
        fn serialize_char(self, _: char) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_str(self, _: &str) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_bytes(self, _: &[u8]) -> Result<(), JsonKeyError> {
            Err(JsonKeyError("key must be a string".into()))
        }
        fn serialize_none(self) -> Result<(), JsonKeyError> {
            Err(JsonKeyError("key must be a string".into()))
        }
        fn serialize_some<T: ?Sized + Serialize>(self, _: &T) -> Result<(), JsonKeyError> {
            Err(JsonKeyError("key must be a string".into()))
        }
        fn serialize_unit(self) -> Result<(), JsonKeyError> {
            Err(JsonKeyError("key must be a string".into()))
        }
        fn serialize_unit_struct(self, _: &'static str) -> Result<(), JsonKeyError> {
            Err(JsonKeyError("key must be a string".into()))
        }
        fn serialize_unit_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
        ) -> Result<(), JsonKeyError> {
            Ok(())
        }
        fn serialize_newtype_struct<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            _: &T,
        ) -> Result<(), JsonKeyError> {
            Err(JsonKeyError("key must be a string".into()))
        }
        fn serialize_newtype_variant<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: &T,
        ) -> Result<(), JsonKeyError> {
            Err(JsonKeyError("key must be a string".into()))
        }
        fn serialize_seq(self, _: Option<usize>) -> Result<Sink, JsonKeyError> {
            Err(JsonKeyError("key must be a string".into()))
        }
        fn serialize_tuple(self, _: usize) -> Result<Sink, JsonKeyError> {
            Err(JsonKeyError("key must be a string".into()))
        }
        fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<Sink, JsonKeyError> {
            Err(JsonKeyError("key must be a string".into()))
        }
        fn serialize_tuple_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Sink, JsonKeyError> {
            Err(JsonKeyError("key must be a string".into()))
        }
        fn serialize_map(self, _: Option<usize>) -> Result<Sink, JsonKeyError> {
            Err(JsonKeyError("key must be a string".into()))
        }
        fn serialize_struct(self, _: &'static str, _: usize) -> Result<Sink, JsonKeyError> {
            Err(JsonKeyError("key must be a string".into()))
        }
        fn serialize_struct_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Sink, JsonKeyError> {
            Err(JsonKeyError("key must be a string".into()))
        }
    }

    impl SerializeSeq for Sink {
        type Ok = ();
        type Error = JsonKeyError;
        fn serialize_element<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), JsonKeyError> {
            v.serialize(JsonKeyCheckSerializer)
        }
        fn end(self) -> Result<(), JsonKeyError> {
            Ok(())
        }
    }
    impl SerializeTuple for Sink {
        type Ok = ();
        type Error = JsonKeyError;
        fn serialize_element<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), JsonKeyError> {
            v.serialize(JsonKeyCheckSerializer)
        }
        fn end(self) -> Result<(), JsonKeyError> {
            Ok(())
        }
    }
    impl SerializeTupleStruct for Sink {
        type Ok = ();
        type Error = JsonKeyError;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), JsonKeyError> {
            v.serialize(JsonKeyCheckSerializer)
        }
        fn end(self) -> Result<(), JsonKeyError> {
            Ok(())
        }
    }
    impl SerializeTupleVariant for Sink {
        type Ok = ();
        type Error = JsonKeyError;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), JsonKeyError> {
            v.serialize(JsonKeyCheckSerializer)
        }
        fn end(self) -> Result<(), JsonKeyError> {
            Ok(())
        }
    }
    impl SerializeMap for Sink {
        type Ok = ();
        type Error = JsonKeyError;
        fn serialize_key<T: ?Sized + Serialize>(&mut self, k: &T) -> Result<(), JsonKeyError> {
            k.serialize(KeyCheck)
        }
        fn serialize_value<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), JsonKeyError> {
            v.serialize(JsonKeyCheckSerializer)
        }
        fn end(self) -> Result<(), JsonKeyError> {
            Ok(())
        }
    }
    impl SerializeStruct for Sink {
        type Ok = ();
        type Error = JsonKeyError;
        fn serialize_field<T: ?Sized + Serialize>(
            &mut self,
            _: &'static str,
            v: &T,
        ) -> Result<(), JsonKeyError> {
            v.serialize(JsonKeyCheckSerializer)
        }
        fn end(self) -> Result<(), JsonKeyError> {
            Ok(())
        }
    }
    impl SerializeStructVariant for Sink {
        type Ok = ();
        type Error = JsonKeyError;
        fn serialize_field<T: ?Sized + Serialize>(
            &mut self,
            _: &'static str,
            v: &T,
        ) -> Result<(), JsonKeyError> {
            v.serialize(JsonKeyCheckSerializer)
        }
        fn end(self) -> Result<(), JsonKeyError> {
            Ok(())
        }
    }

    // Verify our KeyCheck rejects raw BTreeMap<ScopeKey, _> and BTreeMap<(AccountId, AssetId), _>.
    let mut raw_bad = BTreeMap::new();
    raw_bad.insert(ScopeKey::Account(AccountId(1)), 1_u64);
    assert!(raw_bad.serialize(JsonKeyCheckSerializer).is_err());

    // Now verify HierarchicalGate, ScopeOrderLedger, and BorrowTracker (both dense and sparse!)
    // serialize cleanly under JSON map-key constraints!
    let mut hg = HierarchicalGate::new();
    hg.set_scope_limits(ScopeKey::Account(AccountId(1)), ScopeLimits::default())
        .unwrap();
    hg.set_scope_limits(ScopeKey::Account(AccountId(10_000)), ScopeLimits::default())
        .unwrap();
    hg.serialize(JsonKeyCheckSerializer).unwrap();

    let mut ledger = ScopeOrderLedger::new();
    let sparse_c = make_ctx(10_000, 10_000, 10_000, 10_000, 10_000);
    ledger.record_commit_order(
        &sparse_c.scope_chain(),
        InstrumentId(10_000),
        Side::Buy,
        5,
        500,
    );
    ledger.serialize(JsonKeyCheckSerializer).unwrap();

    let mut bt = BorrowTracker::new();
    bt.set_allocated_borrow(AccountId(1), AssetId(2), 5);
    bt.serialize(JsonKeyCheckSerializer).unwrap();

    let mut pg = PreTradeGate::new();
    pg.set_limits(10_000, OrderLimits::default());
    pg.serialize(JsonKeyCheckSerializer).unwrap();
}
