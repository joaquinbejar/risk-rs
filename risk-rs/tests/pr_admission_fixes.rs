//! Comprehensive regression tests for PR-R5 (`fix/admission-core-and-scaling`),
//! covering issues #1, #2, #4, #5, #6, #7, #8, #9, #10, #11, #12, #14, #15, #17,
//! #19, #21, #22, #25, #27, and #28.
#![allow(clippy::too_many_arguments)]

use std::cell::Cell;
use std::collections::BTreeMap;

use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    FeeTreatment, FillSubsetSemantics, IncrementalAccountCache, InstrumentId, InstrumentKind,
    KillSwitchMode, LinearTierTable, MarginOracle, MarginQuery, MarginResult, NewOrderInput,
    OptionBuybackPolicy, OrderId, OrderShape, PositionEntry, PriceSource, PrivilegedOrigin,
    ProportionalFeeModel, ReferenceQuote, RejectReason, RestingOrderExposure, RiskContext,
    RiskError, ScopeAggregateThresholds, ScopeExposureView, ScopeKey, ScopeLimits, Side,
    StrategyId, TimestampNs, UnderlyingId, VenueId, ZeroFeeModel,
};

#[derive(Default)]
struct MockHost {
    cash: BTreeMap<AccountId, i128>,
    collateral: BTreeMap<AccountId, i128>,
    base: BTreeMap<(AccountId, u64), i128>,
    positions: BTreeMap<AccountId, Vec<PositionEntry>>,
    scope_pos: BTreeMap<(ScopeKey, InstrumentId), i64>,
    scope_gross: BTreeMap<ScopeKey, i128>,
    scope_net: BTreeMap<ScopeKey, i128>,
    scope_equity: BTreeMap<ScopeKey, i128>,
}

impl AccountExposureView for MockHost {
    fn cash_quanta(&self, account: AccountId) -> Result<i128, RiskError> {
        Ok(*self.cash.get(&account).unwrap_or(&0))
    }
    fn collateral_quanta(&self, account: AccountId) -> Result<i128, RiskError> {
        Ok(*self.collateral.get(&account).unwrap_or(&0))
    }
    fn base_quanta(&self, account: AccountId, asset: u64) -> Result<i128, RiskError> {
        Ok(*self.base.get(&(account, asset)).unwrap_or(&0))
    }
    fn position_lots(
        &self,
        account: AccountId,
        instrument: InstrumentId,
    ) -> Result<i64, RiskError> {
        Ok(self
            .positions
            .get(&account)
            .and_then(|v| v.iter().find(|p| p.instrument_id == instrument))
            .map_or(0, |p| p.position_lots))
    }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn open_positions(&self, account: AccountId) -> Result<&[PositionEntry], RiskError> {
        Ok(self.positions.get(&account).map_or(&[], |v| v.as_slice()))
    }
}

impl ScopeExposureView for MockHost {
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

fn ctx(account: u64, instrument: u64) -> RiskContext {
    RiskContext {
        venue: VenueId(1),
        account: AccountId(account),
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument: InstrumentId(instrument),
    }
}

fn order(
    kind: InstrumentKind,
    inst: u64,
    side: Side,
    qty: u64,
    limit: u128,
    mark: u128,
) -> NewOrderInput {
    NewOrderInput {
        instrument_id: InstrumentId(inst),
        kind,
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

fn perp(inst: u64, side: Side, qty: u64, limit: u128, mark: u128) -> NewOrderInput {
    order(
        InstrumentKind::LinearFutureOrPerp,
        inst,
        side,
        qty,
        limit,
        mark,
    )
}

fn position(kind: InstrumentKind, inst: u64, lots: i64, mark: u128) -> PositionEntry {
    PositionEntry {
        instrument_id: InstrumentId(inst),
        kind,
        position_lots: lots,
        basis_quanta: 0,
        mark_price_ticks: mark,
        index_price_ticks: mark,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
    }
}

fn gate_with(cfg: AdmissionGateConfig) -> (AdmissionGate, risk_rs::PrivilegedCap) {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let (g, cap) = AdmissionGate::new(cfg, tiers).unwrap();
    (g, cap.unwrap())
}

fn gate() -> (AdmissionGate, risk_rs::PrivilegedCap) {
    gate_with(AdmissionGateConfig::default())
}

fn reserve(
    g: &mut AdmissionGate,
    host: &MockHost,
    c: &RiskContext,
    o: &NewOrderInput,
) -> Result<risk_rs::AdmissionHold, RejectReason> {
    g.reserve(c, o, host, host, &ZeroFeeModel, None, None, TimestampNs(1))
}

#[test]
fn issue_1_and_4_additive_per_instrument_aggregation_and_isolation() {
    // 1) Probe b01 & i1: flat account, collateral 100, 10% IM, 50 instruments each needing IM 100.
    let (mut g, _) = gate();
    let mut host = MockHost::default();
    host.collateral.insert(AccountId(1), 100);
    let mut approved = 0;
    for inst in 1..=50_u64 {
        let o = perp(inst, Side::Buy, 10, 100, 100);
        if let Ok(h) = reserve(&mut g, &host, &ctx(1, inst), &o) {
            g.commit(h, OrderId(inst));
            approved += 1;
        }
    }
    assert_eq!(approved, 1, "only 1 order fits in collateral=100");

    // 2) Probe audit_additive_other_instrument (#1): pos +1 on B, resting buy 10 on B (IM 110).
    let (mut g, _) = gate();
    let mut host = MockHost::default();
    host.positions.insert(
        AccountId(1),
        vec![position(InstrumentKind::LinearFutureOrPerp, 2, 1, 100)],
    );
    host.collateral.insert(AccountId(1), 110);
    let h = reserve(&mut g, &host, &ctx(1, 2), &perp(2, Side::Buy, 10, 100, 100)).unwrap();
    g.commit(h, OrderId(1));
    assert_eq!(
        reserve(&mut g, &host, &ctx(1, 1), &perp(1, Side::Buy, 1, 100, 100)).unwrap_err(),
        RejectReason::InsufficientCollateral
    );
    host.collateral.insert(AccountId(1), 120);
    let h2 = reserve(&mut g, &host, &ctx(1, 1), &perp(1, Side::Buy, 1, 100, 100)).unwrap();
    g.rollback(h2);

    // 3) Probe b01b & i2: under-count with pos +10 on inst 1 + resting Buy 100 on inst 1 -> IM(110)=1100.
    let (mut g, _) = gate();
    let mut host = MockHost::default();
    host.collateral.insert(AccountId(1), 1_100);
    host.positions.insert(
        AccountId(1),
        vec![position(InstrumentKind::LinearFutureOrPerp, 1, 10, 100)],
    );
    let h = reserve(
        &mut g,
        &host,
        &ctx(1, 1),
        &perp(1, Side::Buy, 100, 100, 100),
    )
    .unwrap();
    g.commit(h, OrderId(1));
    assert_eq!(
        reserve(&mut g, &host, &ctx(1, 2), &perp(2, Side::Buy, 10, 100, 100)).unwrap_err(),
        RejectReason::InsufficientCollateral
    );

    // 4) Probe b01b & i3: over-count prevention (pos +10 on inst 2, resting Buy 100 on inst 1).
    let (mut g, _) = gate();
    let mut host = MockHost::default();
    host.collateral.insert(AccountId(1), 1_110);
    host.positions.insert(
        AccountId(1),
        vec![position(InstrumentKind::LinearFutureOrPerp, 2, 10, 100)],
    );
    let h = reserve(
        &mut g,
        &host,
        &ctx(1, 1),
        &perp(1, Side::Buy, 100, 100, 100),
    )
    .unwrap();
    g.commit(h, OrderId(1));
    // True req: inst 2 IM(10)=100 + inst 1 IM(101)=1010 => 1110 <= 1110.
    let h2 = reserve(&mut g, &host, &ctx(1, 1), &perp(1, Side::Buy, 1, 100, 100)).unwrap();
    g.rollback(h2);
}

#[test]
fn issue_2_and_27_lazy_oracle_calls_and_gate_wide_isolation() {
    struct CountingOracle {
        calls: Cell<u64>,
        req_after: i128,
        req_before: i128,
    }
    impl MarginOracle for CountingOracle {
        fn fill_subset_semantics(&self) -> FillSubsetSemantics {
            FillSubsetSemantics::WorstCaseFillSubset
        }
        fn evaluate_margin(&self, q: &MarginQuery<'_>) -> Result<MarginResult, RiskError> {
            self.calls.set(self.calls.get() + 1);
            let req = if q.candidate.is_some() {
                self.req_after
            } else {
                self.req_before
            };
            Ok(MarginResult {
                initial_margin_positions_only: req,
                maintenance_margin: req / 2,
                required_with_orders: req,
            })
        }
    }

    // 1) Probe c_oracle_calls_per_reserve: approved risk-increasing order calls oracle ONCE!
    let (mut g, _) = gate();
    let mut host = MockHost::default();
    host.collateral.insert(AccountId(1), 1_000_000);
    host.positions.insert(
        AccountId(1),
        vec![position(InstrumentKind::LinearFutureOrPerp, 1, 10, 100)],
    );
    let oracle_ok = CountingOracle {
        calls: Cell::new(0),
        req_after: 500,
        req_before: 400,
    };
    let ord_inc = perp(1, Side::Buy, 5, 100, 100);
    for _ in 0..10 {
        let h = g
            .reserve(
                &ctx(1, 1),
                &ord_inc,
                &host,
                &host,
                &ZeroFeeModel,
                Some(&oracle_ok),
                None,
                TimestampNs(1),
            )
            .unwrap();
        g.rollback(h);
    }
    assert_eq!(
        oracle_ok.calls.get(),
        10,
        "expected 1 oracle call per approved reserve"
    );

    // 2) Rejected risk-increasing order also calls oracle ONCE.
    let oracle_fail = CountingOracle {
        calls: Cell::new(0),
        req_after: 2_000_000,
        req_before: 400,
    };
    assert_eq!(
        g.reserve(
            &ctx(1, 1),
            &ord_inc,
            &host,
            &host,
            &ZeroFeeModel,
            Some(&oracle_fail),
            None,
            TimestampNs(1),
        )
        .unwrap_err(),
        RejectReason::InsufficientCollateral
    );
    assert_eq!(oracle_fail.calls.get(), 1);

    // 3) Failing free-collateral risk-reducing order evaluates `before` lazily (2 calls) for XM3-13b.
    let oracle_xm3 = CountingOracle {
        calls: Cell::new(0),
        req_after: 1_500_000,
        req_before: 2_000_000,
    };
    let ord_red = perp(1, Side::Sell, 5, 100, 100);
    let h = g
        .reserve(
            &ctx(1, 1),
            &ord_red,
            &host,
            &host,
            &ZeroFeeModel,
            Some(&oracle_xm3),
            None,
            TimestampNs(1),
        )
        .unwrap();
    g.rollback(h);
    assert_eq!(oracle_xm3.calls.get(), 2);

    // 4) Unrelated accounts + freed slab slots + dynamic position removal stay consistent.
    let (mut big, _) = gate_with(AdmissionGateConfig {
        initial_order_capacity: 512,
        ..AdmissionGateConfig::default()
    });
    let mut host2 = MockHost::default();
    for a in 10..=110_u64 {
        host2.collateral.insert(AccountId(a), 1_000_000);
        let h = reserve(
            &mut big,
            &host2,
            &ctx(a, 1),
            &perp(1, Side::Buy, 5, 100, 100),
        )
        .unwrap();
        big.commit(h, OrderId(10_000 + a));
        if a % 2 == 0 {
            big.release(OrderId(10_000 + a));
        }
    }
    host2.collateral.insert(AccountId(1), 150);
    host2.positions.insert(
        AccountId(1),
        vec![
            position(InstrumentKind::LinearFutureOrPerp, 1, 10, 100), // IM 100
            position(InstrumentKind::LinearFutureOrPerp, 2, 10, 100), // IM 100
        ],
    );
    // Needs 200 already -> 150 rejects.
    assert_eq!(
        reserve(
            &mut big,
            &host2,
            &ctx(1, 3),
            &perp(3, Side::Buy, 1, 100, 100)
        )
        .unwrap_err(),
        RejectReason::InsufficientCollateral
    );
    // Drop position on inst 2 -> now only inst 1 (IM 100) remains -> Buy 5 on inst 3 (IM 50) passes!
    host2.positions.insert(
        AccountId(1),
        vec![position(InstrumentKind::LinearFutureOrPerp, 1, 10, 100)],
    );
    let h = reserve(
        &mut big,
        &host2,
        &ctx(1, 3),
        &perp(3, Side::Buy, 5, 100, 100),
    )
    .unwrap();
    big.rollback(h);
}

#[test]
fn issue_5_unsettled_pending_holds_are_tracked_and_rolled_back() {
    // 1) Probe b02: max_open_orders=1 and collateral=100.
    let (mut g, _) = gate();
    g.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Account(AccountId(1)),
            ScopeLimits {
                aggregates: ScopeAggregateThresholds {
                    max_open_orders: Some(1),
                    ..ScopeAggregateThresholds::default()
                },
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    let mut host = MockHost::default();
    host.collateral.insert(AccountId(1), 10_000);
    let o = perp(1, Side::Buy, 10, 100, 100);
    let h1 = reserve(&mut g, &host, &ctx(1, 1), &o).unwrap();
    assert_eq!(
        reserve(&mut g, &host, &ctx(1, 1), &o).unwrap_err(),
        RejectReason::MaxOpenOrdersExceeded
    );
    // Rollback h1 frees the pending open order slot cleanly.
    g.rollback(h1);
    let h1_again = reserve(&mut g, &host, &ctx(1, 1), &o).unwrap();
    g.commit(h1_again, OrderId(1));

    // 2) Pending collateral / loss / spot cash / spot base isolation.
    let (mut g, _) = gate();
    let mut host = MockHost::default();
    host.collateral.insert(AccountId(1), 150);
    let h1 = reserve(&mut g, &host, &ctx(1, 1), &perp(1, Side::Buy, 10, 100, 100)).unwrap(); // IM 100
    assert_eq!(
        reserve(&mut g, &host, &ctx(1, 2), &perp(2, Side::Buy, 10, 100, 100)).unwrap_err(),
        RejectReason::InsufficientCollateral
    );
    // Rolling back h1 makes collateral 150 free again.
    g.rollback(h1);
    let h2 = reserve(&mut g, &host, &ctx(1, 2), &perp(2, Side::Buy, 10, 100, 100)).unwrap();
    g.rollback(h2);

    // 3) Pending Spot Buy cash and Spot Sell base reservations.
    host.cash.insert(AccountId(1), 100);
    host.base.insert((AccountId(1), 9), 10);
    let sb = order(InstrumentKind::Spot, 8, Side::Buy, 1, 60, 60);
    let h_sb = reserve(&mut g, &host, &ctx(1, 8), &sb).unwrap();
    assert_eq!(g.account_reserved(AccountId(1)), (60, 0));
    assert_eq!(
        reserve(&mut g, &host, &ctx(1, 8), &sb).unwrap_err(),
        RejectReason::InsufficientCash
    );
    g.rollback(h_sb);
    assert_eq!(g.account_reserved(AccountId(1)), (0, 0));

    let ss = order(InstrumentKind::Spot, 9, Side::Sell, 6, 100, 100);
    let h_ss = reserve(&mut g, &host, &ctx(1, 9), &ss).unwrap();
    assert_eq!(g.account_reserved(AccountId(1)), (0, 6));
    assert_eq!(
        reserve(&mut g, &host, &ctx(1, 9), &ss).unwrap_err(),
        RejectReason::InsufficientCollateral
    );
    g.rollback(h_ss);
    assert_eq!(g.account_reserved(AccountId(1)), (0, 0));

    // 4) Pending holds are visible to scope position / gross / net caps too.
    let (mut g, _) = gate();
    g.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Account(AccountId(1)),
            ScopeLimits {
                aggregates: ScopeAggregateThresholds {
                    max_position_abs: Some(10),
                    max_gross_notional: Some(1_000),
                    ..ScopeAggregateThresholds::default()
                },
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    let mut host = MockHost::default();
    host.collateral.insert(AccountId(1), 100_000);
    let h1 = reserve(&mut g, &host, &ctx(1, 1), &perp(1, Side::Buy, 10, 100, 100)).unwrap();
    assert_eq!(
        reserve(&mut g, &host, &ctx(1, 1), &perp(1, Side::Buy, 1, 100, 100)).unwrap_err(),
        RejectReason::PositionLimitExceeded
    );
    assert_eq!(
        reserve(&mut g, &host, &ctx(1, 2), &perp(2, Side::Sell, 1, 100, 100)).unwrap_err(),
        RejectReason::GrossNotionalExceeded
    );
    g.rollback(h1);
    let h2 = reserve(&mut g, &host, &ctx(1, 2), &perp(2, Side::Sell, 1, 100, 100)).unwrap();
    g.rollback(h2);
}

#[test]
fn issue_6_resting_orders_recompute_at_current_mark_and_resize_uses_current_mark() {
    // Probe b26 exact sequence:
    let (mut g, _) = gate();
    let mut host = MockHost::default();
    host.collateral.insert(AccountId(1), 100);
    // Mark 100: Buy 10 @ 100 -> IM 100, frag_loss 0.
    let h = reserve(&mut g, &host, &ctx(1, 1), &perp(1, Side::Buy, 10, 100, 100)).unwrap();
    g.commit(h, OrderId(1));

    // Mark falls to 50. Resting Buy 10 @ 100 now has loss = 500; candidate Buy 1 @ 50 needs IM(11@50)=55 + 500 = 555 > 100.
    assert_eq!(
        reserve(&mut g, &host, &ctx(1, 1), &perp(1, Side::Buy, 1, 50, 50)).unwrap_err(),
        RejectReason::InsufficientCollateral
    );

    // resize() at collateral 100 MUST also reject because current mark is 50 (loss = 10*(99-50) = 490, IM = 50 -> 540 > 100).
    assert_eq!(
        g.resize(
            &ctx(1, 1),
            OrderId(1),
            &OrderShape {
                side: Side::Buy,
                qty_lots: 10,
                limit_price_ticks: 100,
                reduce_only: false,
                trigger: false,
            },
            &OrderShape {
                side: Side::Buy,
                qty_lots: 10,
                limit_price_ticks: 99,
                reduce_only: false,
                trigger: false,
            },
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

    // At collateral 600, resize succeeds and reserves the true loss 490!
    host.collateral.insert(AccountId(1), 600);
    let h_res = g
        .resize(
            &ctx(1, 1),
            OrderId(1),
            &OrderShape {
                side: Side::Buy,
                qty_lots: 10,
                limit_price_ticks: 100,
                reduce_only: false,
                trigger: false,
            },
            &OrderShape {
                side: Side::Buy,
                qty_lots: 10,
                limit_price_ticks: 99,
                reduce_only: false,
                trigger: false,
            },
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(3),
        )
        .unwrap();
    assert_eq!(h_res.reserved_cash(), 490);
    g.commit(h_res, OrderId(1));

    // Also verify refresh_mark via PriceSource updates resting loss on an unrelated instrument.
    struct StaticPriceSource(u128);
    impl PriceSource for StaticPriceSource {
        fn quote(&self, instrument: InstrumentId) -> Option<ReferenceQuote> {
            (instrument == InstrumentId(1)).then_some(ReferenceQuote {
                index_ticks: self.0,
                mark_ticks: Some(self.0),
                best_bid_ticks: None,
                best_ask_ticks: None,
                timestamp: TimestampNs(10),
                ..ReferenceQuote::default()
            })
        }
    }
    assert!(g.refresh_mark(InstrumentId(1), &StaticPriceSource(20)));
    // At mark 20, Buy 10 @ 99 has loss 790 + IM(10@20)=20 = 810 > 600 -> candidate on inst 2 rejects!
    assert_eq!(
        reserve(&mut g, &host, &ctx(1, 2), &perp(2, Side::Buy, 1, 20, 20)).unwrap_err(),
        RejectReason::InsufficientCollateral
    );
}

#[test]
fn issue_7_all_orders_filled_signed_dv_and_floored_sell_proceeds() {
    let cfg = AdmissionGateConfig {
        fill_subset_semantics: FillSubsetSemantics::AllOrdersFilled,
        fee_treatment: FeeTreatment::Adr0014,
        ..AdmissionGateConfig::default()
    };
    let (mut g, _) = gate_with(cfg);
    let mut host = MockHost::default();
    host.collateral.insert(AccountId(1), 0);

    // Buy 10 @ 200 with mark 100: IM=100, dv=-1000 => req = 100 - (-1000) = 1100 > 0 -> rejected!
    assert_eq!(
        reserve(&mut g, &host, &ctx(1, 1), &perp(1, Side::Buy, 10, 200, 100)).unwrap_err(),
        RejectReason::InsufficientCollateral
    );

    // Buy 10 @ 50 with mark 100: IM=100, dv=+500 => req = 100 - 500 = -400 <= 0 -> approved!
    let h = reserve(&mut g, &host, &ctx(1, 1), &perp(1, Side::Buy, 10, 50, 100)).unwrap();
    g.rollback(h);

    // Buy 10 @ 110 with mark 100: IM=100, dv=-100 => req = 200.
    host.collateral.insert(AccountId(1), 199);
    assert_eq!(
        reserve(&mut g, &host, &ctx(1, 1), &perp(1, Side::Buy, 10, 110, 100)).unwrap_err(),
        RejectReason::InsufficientCollateral
    );
    host.collateral.insert(AccountId(1), 200);
    let h = reserve(&mut g, &host, &ctx(1, 1), &perp(1, Side::Buy, 10, 110, 100)).unwrap();
    g.rollback(h);

    // Floored sell proceeds with cash_quantum = 10:
    // Sell 1 @ 99 (mark 100): floor(99 / 10)*10 = 90 cash_sell, value_new = -100 => dv = 90 - 100 = -10;
    // IM(1 @ 100, 10%) = 10 => req = 10 - (-10) = 20!
    let tiers = LinearTierTable::flat(1_000, 500, 10).unwrap();
    let (mut gq, _) = AdmissionGate::new(
        AdmissionGateConfig {
            cash_quantum: 10,
            ..cfg
        },
        tiers,
    )
    .unwrap();
    host.collateral.insert(AccountId(1), 19);
    assert_eq!(
        reserve(&mut gq, &host, &ctx(1, 1), &perp(1, Side::Sell, 1, 99, 100)).unwrap_err(),
        RejectReason::InsufficientCollateral
    );
    host.collateral.insert(AccountId(1), 20);
    let h = reserve(&mut gq, &host, &ctx(1, 1), &perp(1, Side::Sell, 1, 99, 100)).unwrap();
    g.rollback(h);
}

#[test]
fn issue_8_and_15_scope_caps_with_resting_orders_and_resize_at_max_open_orders() {
    // 1) Probe b11: max_position_abs=10, max_gross_notional=1000, position 0.
    let (mut g, _) = gate();
    let acct = ScopeKey::Account(AccountId(1));
    g.hierarchy_mut()
        .set_scope_limits(
            acct,
            ScopeLimits {
                aggregates: ScopeAggregateThresholds {
                    max_open_orders: Some(1),
                    max_position_abs: Some(10),
                    max_gross_notional: Some(1_000),
                    ..ScopeAggregateThresholds::default()
                },
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    let mut host = MockHost::default();
    host.collateral.insert(AccountId(1), 1_000_000);

    let h = reserve(&mut g, &host, &ctx(1, 1), &perp(1, Side::Buy, 10, 100, 100)).unwrap();
    g.commit(h, OrderId(1));
    assert_eq!(
        g.scope_orders().resting_lots(acct, InstrumentId(1)),
        (10, 0)
    );

    // Second order rejected at max_open_orders=1.
    assert_eq!(
        reserve(&mut g, &host, &ctx(1, 1), &perp(1, Side::Buy, 1, 100, 100)).unwrap_err(),
        RejectReason::MaxOpenOrdersExceeded
    );

    // Issue #15 (probe b08): size-down replace of OrderId(1) at max_open_orders=1 MUST be allowed
    // when max_position_abs allows or on open-order limit only!
    let (mut g15, _) = gate();
    g15.hierarchy_mut()
        .set_scope_limits(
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
    let h = reserve(
        &mut g15,
        &host,
        &ctx(1, 1),
        &perp(1, Side::Buy, 10, 100, 100),
    )
    .unwrap();
    g15.commit(h, OrderId(1));
    let hr = g15
        .resize(
            &ctx(1, 1),
            OrderId(1),
            &OrderShape {
                side: Side::Buy,
                qty_lots: 10,
                limit_price_ticks: 100,
                reduce_only: false,
                trigger: false,
            },
            &OrderShape {
                side: Side::Buy,
                qty_lots: 5,
                limit_price_ticks: 99,
                reduce_only: false,
                trigger: false,
            },
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap();
    g15.commit(hr, OrderId(1));
    assert_eq!(g15.scope_orders().open_orders(acct), 1);
    assert_eq!(
        g15.scope_orders().resting_lots(acct, InstrumentId(1)),
        (5, 0)
    );
    g15.on_fill(OrderId(1), 2, 0, 0);
    assert_eq!(
        g15.scope_orders().resting_lots(acct, InstrumentId(1)),
        (3, 0)
    );
    g15.release(OrderId(1));
    assert_eq!(g15.scope_orders().open_orders(acct), 0);
    assert_eq!(
        g15.scope_orders().resting_lots(acct, InstrumentId(1)),
        (0, 0)
    );
    assert_eq!(g15.scope_orders().scope_resting_gross_notional(acct), 0);

    // Position/gross cap check across multiple committed orders (b11):
    let (mut g_pos, _) = gate();
    g_pos
        .hierarchy_mut()
        .set_scope_limits(
            acct,
            ScopeLimits {
                aggregates: ScopeAggregateThresholds {
                    max_position_abs: Some(10),
                    max_gross_notional: Some(1_000),
                    ..ScopeAggregateThresholds::default()
                },
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    let h1 = reserve(
        &mut g_pos,
        &host,
        &ctx(1, 1),
        &perp(1, Side::Buy, 10, 100, 100),
    )
    .unwrap();
    g_pos.commit(h1, OrderId(1));
    assert_eq!(
        reserve(
            &mut g_pos,
            &host,
            &ctx(1, 1),
            &perp(1, Side::Buy, 1, 100, 100)
        )
        .unwrap_err(),
        RejectReason::PositionLimitExceeded
    );
}

#[test]
fn issue_9_frag_loss_not_double_counted_matches_cache_and_oracle() {
    // Probe b04 & acceptance.rs:218-222 scenario:
    // Resting Buy 10 @ 105 (mark 100, frag_loss 50) + candidate Sell 10 @ 95 (mark 100, frag_loss 50).
    // IM = 100 -> true requirement = 200.
    let (mut g, _) = gate();
    let mut host = MockHost::default();
    host.collateral.insert(AccountId(1), 200);
    let h = reserve(&mut g, &host, &ctx(1, 1), &perp(1, Side::Buy, 10, 105, 100)).unwrap();
    g.commit(h, OrderId(1));

    let sell10 = perp(1, Side::Sell, 10, 95, 100);
    let h2 = reserve(&mut g, &host, &ctx(1, 1), &sell10).unwrap();
    g.rollback(h2);

    // At 199 must reject.
    host.collateral.insert(AccountId(1), 199);
    assert_eq!(
        reserve(&mut g, &host, &ctx(1, 1), &sell10).unwrap_err(),
        RejectReason::InsufficientCollateral
    );

    // Matches IncrementalAccountCache identically.
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let mut cache = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        tiers,
    )
    .unwrap();
    let resting = [RestingOrderExposure {
        instrument_id: InstrumentId(1),
        kind: InstrumentKind::LinearFutureOrPerp,
        side: Side::Buy,
        qty_lots: 10,
        limit_price_ticks: 105,
        mark_price_ticks: 100,
        index_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
        frag_loss_quanta: 50,
        raw_loss_quanta: 50,
        res_excluded: false,
        res_quanta: 0,
    }];
    cache.rebuild(&[], &resting, 0);
    assert_eq!(
        cache
            .evaluate_candidate(200, &[], &resting, &sell10, &ZeroFeeModel, None)
            .unwrap(),
        (true, 200, 200)
    );
}

#[test]
fn issue_10_collateral_delta_short_option_buyback_and_privileged_exemption() {
    // Probe b09: short 10 options, mark 100, collateral 50, IM 100. Buy 10 @ 100 (frag_loss=0).
    let (mut g, cap) = gate_with(AdmissionGateConfig {
        option_buyback_policy: OptionBuybackPolicy::CollateralDelta,
        ..AdmissionGateConfig::default()
    });
    let mut host = MockHost::default();
    host.collateral.insert(AccountId(1), 50);
    host.positions.insert(
        AccountId(1),
        vec![position(InstrumentKind::Option, 5, -10, 100)],
    );

    let buyback_at_mark = order(InstrumentKind::Option, 5, Side::Buy, 10, 100, 100);
    let h_norm = reserve(&mut g, &host, &ctx(1, 5), &buyback_at_mark).unwrap();
    g.rollback(h_norm);

    let h_priv = g
        .evaluate_privileged(
            &cap,
            PrivilegedOrigin::LiquidationCloseout,
            &ctx(1, 5),
            &buyback_at_mark,
            &host,
            &ZeroFeeModel,
        )
        .unwrap();
    g.rollback(h_priv);

    // Buying back above mark with frag_loss 60 > free_collateral(50):
    // normal reserve MUST reject; evaluate_privileged MUST approve!
    let buyback_above_mark = order(InstrumentKind::Option, 5, Side::Buy, 10, 106, 100);
    assert_eq!(
        reserve(&mut g, &host, &ctx(1, 5), &buyback_above_mark).unwrap_err(),
        RejectReason::InsufficientCollateral
    );
    let h_priv2 = g
        .evaluate_privileged(
            &cap,
            PrivilegedOrigin::LiquidationCloseout,
            &ctx(1, 5),
            &buyback_above_mark,
            &host,
            &ZeroFeeModel,
        )
        .unwrap();
    g.rollback(h_priv2);

    // Negative equity (-100) closing at mark (loss 0 <= max(0, -100) = 0) passes!
    host.collateral.insert(AccountId(1), -100);
    let h_neg = reserve(&mut g, &host, &ctx(1, 5), &buyback_at_mark).unwrap();
    g.rollback(h_neg);
}

#[test]
fn issue_11_rejects_zero_multipliers_tick_size_and_non_option_zero_mark() {
    let (mut g, _) = gate();
    let host = MockHost::default();

    let mut o_lot = perp(1, Side::Buy, 10, 100, 100);
    o_lot.lot_size = 0;
    assert_eq!(
        reserve(&mut g, &host, &ctx(1, 1), &o_lot).unwrap_err(),
        RejectReason::InvalidState
    );

    let mut o_num = perp(1, Side::Buy, 10, 100, 100);
    o_num.contract_num = 0;
    assert_eq!(
        reserve(&mut g, &host, &ctx(1, 1), &o_num).unwrap_err(),
        RejectReason::InvalidState
    );

    let mut o_den = perp(1, Side::Buy, 10, 100, 100);
    o_den.contract_den = 0;
    assert_eq!(
        reserve(&mut g, &host, &ctx(1, 1), &o_den).unwrap_err(),
        RejectReason::InvalidState
    );

    let mut o_tick = perp(1, Side::Buy, 10, 100, 100);
    o_tick.tick_size = 0;
    assert_eq!(
        reserve(&mut g, &host, &ctx(1, 1), &o_tick).unwrap_err(),
        RejectReason::InvalidState
    );

    let o_perp_zero_mark = perp(1, Side::Sell, 10, 100, 0);
    assert_eq!(
        reserve(&mut g, &host, &ctx(1, 1), &o_perp_zero_mark).unwrap_err(),
        RejectReason::InvalidState
    );

    let o_spot_zero_mark = order(InstrumentKind::Spot, 1, Side::Buy, 10, 100, 0);
    assert_eq!(
        reserve(&mut g, &host, &ctx(1, 1), &o_spot_zero_mark).unwrap_err(),
        RejectReason::InvalidState
    );

    // Option with mark_price_ticks == 0 (deep OTM) is still permitted.
    let mut host_ok = MockHost::default();
    host_ok.collateral.insert(AccountId(1), 1_000);
    let opt_zero_mark = order(InstrumentKind::Option, 1, Side::Buy, 1, 5, 0);
    let h = reserve(&mut g, &host_ok, &ctx(1, 1), &opt_zero_mark).unwrap();
    g.rollback(h);
}

#[test]
fn issue_12_duplicate_order_id_commit_no_leak_and_try_commit() {
    // 1) Probe b03: commit two holds under OrderId(7), release once -> zero reserved & 0 open orders.
    let (mut g, _) = gate();
    let mut host = MockHost::default();
    host.collateral.insert(AccountId(1), 10_000);
    let o = perp(1, Side::Buy, 10, 110, 100);
    let h1 = reserve(&mut g, &host, &ctx(1, 1), &o).unwrap();
    g.commit(h1, OrderId(7));
    let h2 = reserve(&mut g, &host, &ctx(1, 1), &o).unwrap();
    g.commit(h2, OrderId(7));
    assert_eq!(g.account_reserved(AccountId(1)), (100, 0));
    assert_eq!(
        g.scope_orders()
            .open_orders(ScopeKey::Account(AccountId(1))),
        1
    );
    g.release(OrderId(7));
    assert_eq!(g.account_reserved(AccountId(1)), (0, 0));
    assert_eq!(
        g.scope_orders()
            .open_orders(ScopeKey::Account(AccountId(1))),
        0
    );

    // 2) try_commit rejects duplicate live OrderId with InvalidState and rolls back hold cleanly.
    let h3 = reserve(&mut g, &host, &ctx(1, 1), &o).unwrap();
    g.try_commit(h3, OrderId(9)).unwrap();
    let h4 = reserve(&mut g, &host, &ctx(1, 1), &o).unwrap();
    assert_eq!(g.account_reserved(AccountId(1)), (200, 0));
    assert_eq!(
        g.try_commit(h4, OrderId(9)).unwrap_err(),
        RejectReason::InvalidState
    );
    // h4 was rolled back cleanly, leaving only OrderId(9)'s 100 reserved!
    assert_eq!(g.account_reserved(AccountId(1)), (100, 0));
    assert_eq!(
        g.scope_orders()
            .open_orders(ScopeKey::Account(AccountId(1))),
        1
    );
    g.release(OrderId(9));
    assert_eq!(g.account_reserved(AccountId(1)), (0, 0));
}

#[test]
fn issue_14_spot_sell_reserved_base_per_asset_and_resize_exclusion() {
    // Probe b07: 10 units of asset 1 with resting spot Sell 10; 100 units of asset 2.
    let (mut g, _) = gate();
    let mut host = MockHost::default();
    host.base.insert((AccountId(1), 1), 10);
    host.base.insert((AccountId(1), 2), 100);

    let sell_a = order(InstrumentKind::Spot, 1, Side::Sell, 10, 100, 100);
    let h = reserve(&mut g, &host, &ctx(1, 1), &sell_a).unwrap();
    g.commit(h, OrderId(1));

    // Selling 95 of asset 2 MUST succeed (asset 1 reservation does not leak!).
    let sell_b = order(InstrumentKind::Spot, 2, Side::Sell, 95, 100, 100);
    let h_b = reserve(&mut g, &host, &ctx(1, 2), &sell_b).unwrap();
    g.rollback(h_b);

    // Repricing the resting spot sell on asset 1 MUST exclude OrderId(1) and succeed!
    let h_res = g
        .resize(
            &ctx(1, 1),
            OrderId(1),
            &OrderShape {
                side: Side::Sell,
                qty_lots: 10,
                limit_price_ticks: 100,
                reduce_only: false,
                trigger: false,
            },
            &OrderShape {
                side: Side::Sell,
                qty_lots: 10,
                limit_price_ticks: 101,
                reduce_only: false,
                trigger: false,
            },
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap();
    g.commit(h_res, OrderId(1));
    assert_eq!(g.account_reserved(AccountId(1)), (0, 10));
    g.release(OrderId(1));
    assert_eq!(g.account_reserved(AccountId(1)), (0, 0));
}

#[test]
fn issue_17_checked_arithmetic_rejects_overflow_without_panic_or_wrap() {
    // Probe b12 adapted with non-zero mark (per #11): two orders with 2^126 loss.
    let (mut g, _) = gate();
    let mut host = MockHost::default();
    host.collateral.insert(AccountId(1), i128::MAX);
    let big = perp(1, Side::Buy, 1, (1_u128 << 126) + 1, 1);
    let h = reserve(&mut g, &host, &ctx(1, 1), &big).unwrap();
    g.commit(h, OrderId(1));
    let err = reserve(&mut g, &host, &ctx(1, 1), &big).unwrap_err();
    assert_eq!(err, RejectReason::ArithmeticOverflow);
}

#[test]
fn issue_19_privileged_cap_bound_to_minting_gate() {
    // Probe b27: cap minted by throwaway gate MUST be rejected on prod gate!
    let (mut prod, prod_cap) = gate();
    prod.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Global,
            ScopeLimits {
                kill_switch: KillSwitchMode::Halted,
                restricted: true,
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    let (_throwaway, forged) = gate();
    let mut host = MockHost::default();
    host.collateral.insert(AccountId(1), 1_000);
    let o = perp(1, Side::Buy, 10, 100, 100);

    assert_eq!(
        prod.evaluate_privileged(
            &forged,
            PrivilegedOrigin::AdminIntervention,
            &ctx(1, 1),
            &o,
            &host,
            &ZeroFeeModel,
        )
        .unwrap_err(),
        RejectReason::InvalidState
    );

    let h = prod
        .evaluate_privileged(
            &prod_cap,
            PrivilegedOrigin::AdminIntervention,
            &ctx(1, 1),
            &o,
            &host,
            &ZeroFeeModel,
        )
        .unwrap();
    prod.rollback(h);
}

#[test]
fn issue_21_adr0014_partial_fills_preserve_fee_ceiling_and_scale_raw_loss() {
    let cfg = AdmissionGateConfig {
        fee_treatment: FeeTreatment::Adr0014,
        ..AdmissionGateConfig::default()
    };

    // B15a: 3 lots @ 100, 50 bps => max_fee_order = 2; after 1/3 filled, remaining reserve MUST be > 0!
    let (mut g, _) = gate_with(cfg);
    let mut host = MockHost::default();
    host.collateral.insert(AccountId(1), 10_000);
    let fee = ProportionalFeeModel {
        max_rate_bps: 50,
        flat_per_fill_quanta: 0,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    };
    let o = perp(1, Side::Buy, 3, 100, 100);
    let h = g
        .reserve(
            &ctx(1, 1),
            &o,
            &host,
            &host,
            &fee,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    assert_eq!(h.reserved_cash(), 2);
    g.commit(h, OrderId(1));

    g.on_fill(OrderId(1), 1, 100, 1);
    let s1 = g.order_booking_stats(OrderId(1)).unwrap();
    assert_eq!(s1.0, 2);
    assert_eq!(s1.1, 2); // ceil(2 * 2 / 3) = 2

    g.on_fill(OrderId(1), 1, 100, 1);
    let s2 = g.order_booking_stats(OrderId(1)).unwrap();
    assert_eq!(s2.0, 1);
    assert_eq!(s2.1, 1); // ceil(2 * 1 / 3) = 1

    g.on_fill(OrderId(1), 1, 100, 1);
    let s3 = g.order_booking_stats(OrderId(1)).unwrap();
    assert_eq!(s3.0, 0);
    assert_eq!(s3.1, 0);

    // B15b: Buy 10 @ 110 (mark 100, loss 100), fill 9 -> 1 lot rests (raw_loss = 10).
    let (mut g, _) = gate_with(cfg);
    let mut host = MockHost::default();
    host.collateral.insert(AccountId(1), 215);
    let h = reserve(&mut g, &host, &ctx(1, 1), &perp(1, Side::Buy, 10, 110, 100)).unwrap();
    g.commit(h, OrderId(1));
    g.on_fill(OrderId(1), 9, 990, 0);
    host.positions.insert(
        AccountId(1),
        vec![position(InstrumentKind::LinearFutureOrPerp, 1, 9, 100)],
    );
    // 1 lot rests (loss 10). Candidate Buy 1 @ 100: IM(11)=110 + 10 = 120 <= 215 -> approved!
    let h2 = reserve(&mut g, &host, &ctx(1, 1), &perp(1, Side::Buy, 1, 100, 100)).unwrap();
    g.rollback(h2);
}

#[test]
fn issue_22_resize_ownership_shape_validation_and_ctx_instrument_match() {
    let (mut g, _) = gate();
    let mut host = MockHost::default();
    host.collateral.insert(AccountId(1), 10_000);
    host.collateral.insert(AccountId(2), 10_000);

    // Mismatched ctx.instrument vs order.instrument_id rejected.
    assert_eq!(
        reserve(&mut g, &host, &ctx(1, 1), &perp(2, Side::Buy, 5, 100, 100)).unwrap_err(),
        RejectReason::InvalidState
    );

    let h = reserve(&mut g, &host, &ctx(1, 1), &perp(1, Side::Buy, 10, 110, 100)).unwrap();
    g.commit(h, OrderId(1));

    // Foreign account resize rejected!
    assert_eq!(
        g.resize(
            &ctx(2, 1),
            OrderId(1),
            &OrderShape {
                side: Side::Buy,
                qty_lots: 10,
                limit_price_ticks: 110,
                reduce_only: false,
                trigger: false,
            },
            &OrderShape {
                side: Side::Buy,
                qty_lots: 10,
                limit_price_ticks: 120,
                reduce_only: false,
                trigger: false,
            },
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap_err(),
        RejectReason::InvalidState
    );

    // Stale `old` qty_lots or limit_price_ticks rejected!
    assert_eq!(
        g.resize(
            &ctx(1, 1),
            OrderId(1),
            &OrderShape {
                side: Side::Buy,
                qty_lots: 9,
                limit_price_ticks: 110,
                reduce_only: false,
                trigger: false,
            },
            &OrderShape {
                side: Side::Buy,
                qty_lots: 5,
                limit_price_ticks: 110,
                reduce_only: false,
                trigger: false,
            },
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap_err(),
        RejectReason::InvalidState
    );
    assert_eq!(
        g.resize(
            &ctx(1, 1),
            OrderId(1),
            &OrderShape {
                side: Side::Buy,
                qty_lots: 10,
                limit_price_ticks: 105,
                reduce_only: false,
                trigger: false,
            },
            &OrderShape {
                side: Side::Buy,
                qty_lots: 5,
                limit_price_ticks: 105,
                reduce_only: false,
                trigger: false,
            },
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap_err(),
        RejectReason::InvalidState
    );
}

#[test]
fn issue_28_large_order_ids_sliding_window_and_capacity_growth() {
    let (mut g, _) = gate_with(AdmissionGateConfig {
        initial_order_capacity: 64,
        ..AdmissionGateConfig::default()
    });
    let mut host = MockHost::default();
    host.collateral.insert(AccountId(1), 1_000_000_000);

    // Sliding window over large OrderIds (>= 2_000_000) across capacity boundary.
    for k in 0..500_u64 {
        let oid = OrderId(2_000_000 + k);
        let h = reserve(&mut g, &host, &ctx(1, 1), &perp(1, Side::Buy, 1, 105, 100)).unwrap();
        g.commit(h, oid);
        if k >= 32 {
            g.release(OrderId(2_000_000 + k - 32));
        }
    }
    assert_eq!(g.account_reserved(AccountId(1)), (32 * 5, 0));
    for k in (500 - 32)..500_u64 {
        g.release(OrderId(2_000_000 + k));
    }
    assert_eq!(g.account_reserved(AccountId(1)), (0, 0));
}

#[cfg(feature = "serde")]
#[test]
fn issue_25_admission_config_and_core_types_serialize_cleanly() {
    use serde::Serialize;

    #[derive(Debug)]
    struct DummyErr;
    impl core::fmt::Display for DummyErr {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            f.write_str("err")
        }
    }
    impl std::error::Error for DummyErr {}
    impl serde::ser::Error for DummyErr {
        fn custom<T: core::fmt::Display>(_: T) -> Self {
            Self
        }
    }

    struct CheckSer;
    struct Sink;
    impl serde::Serializer for CheckSer {
        type Ok = ();
        type Error = DummyErr;
        type SerializeSeq = Sink;
        type SerializeTuple = Sink;
        type SerializeTupleStruct = Sink;
        type SerializeTupleVariant = Sink;
        type SerializeMap = Sink;
        type SerializeStruct = Sink;
        type SerializeStructVariant = Sink;

        fn serialize_bool(self, _: bool) -> Result<(), DummyErr> {
            Ok(())
        }
        fn serialize_i8(self, _: i8) -> Result<(), DummyErr> {
            Ok(())
        }
        fn serialize_i16(self, _: i16) -> Result<(), DummyErr> {
            Ok(())
        }
        fn serialize_i32(self, _: i32) -> Result<(), DummyErr> {
            Ok(())
        }
        fn serialize_i64(self, _: i64) -> Result<(), DummyErr> {
            Ok(())
        }
        fn serialize_i128(self, _: i128) -> Result<(), DummyErr> {
            Ok(())
        }
        fn serialize_u8(self, _: u8) -> Result<(), DummyErr> {
            Ok(())
        }
        fn serialize_u16(self, _: u16) -> Result<(), DummyErr> {
            Ok(())
        }
        fn serialize_u32(self, _: u32) -> Result<(), DummyErr> {
            Ok(())
        }
        fn serialize_u64(self, _: u64) -> Result<(), DummyErr> {
            Ok(())
        }
        fn serialize_u128(self, _: u128) -> Result<(), DummyErr> {
            Ok(())
        }
        fn serialize_f32(self, _: f32) -> Result<(), DummyErr> {
            Ok(())
        }
        fn serialize_f64(self, _: f64) -> Result<(), DummyErr> {
            Ok(())
        }
        fn serialize_char(self, _: char) -> Result<(), DummyErr> {
            Ok(())
        }
        fn serialize_str(self, _: &str) -> Result<(), DummyErr> {
            Ok(())
        }
        fn serialize_bytes(self, _: &[u8]) -> Result<(), DummyErr> {
            Ok(())
        }
        fn serialize_none(self) -> Result<(), DummyErr> {
            Ok(())
        }
        fn serialize_some<T: ?Sized + Serialize>(self, v: &T) -> Result<(), DummyErr> {
            v.serialize(Self)
        }
        fn serialize_unit(self) -> Result<(), DummyErr> {
            Ok(())
        }
        fn serialize_unit_struct(self, _: &'static str) -> Result<(), DummyErr> {
            Ok(())
        }
        fn serialize_unit_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
        ) -> Result<(), DummyErr> {
            Ok(())
        }
        fn serialize_newtype_struct<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            v: &T,
        ) -> Result<(), DummyErr> {
            v.serialize(Self)
        }
        fn serialize_newtype_variant<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            v: &T,
        ) -> Result<(), DummyErr> {
            v.serialize(Self)
        }
        fn serialize_seq(self, _: Option<usize>) -> Result<Sink, DummyErr> {
            Ok(Sink)
        }
        fn serialize_tuple(self, _: usize) -> Result<Sink, DummyErr> {
            Ok(Sink)
        }
        fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<Sink, DummyErr> {
            Ok(Sink)
        }
        fn serialize_tuple_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Sink, DummyErr> {
            Ok(Sink)
        }
        fn serialize_map(self, _: Option<usize>) -> Result<Sink, DummyErr> {
            Ok(Sink)
        }
        fn serialize_struct(self, _: &'static str, _: usize) -> Result<Sink, DummyErr> {
            Ok(Sink)
        }
        fn serialize_struct_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Sink, DummyErr> {
            Ok(Sink)
        }
    }
    impl serde::ser::SerializeSeq for Sink {
        type Ok = ();
        type Error = DummyErr;
        fn serialize_element<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), DummyErr> {
            v.serialize(CheckSer)
        }
        fn end(self) -> Result<(), DummyErr> {
            Ok(())
        }
    }
    impl serde::ser::SerializeTuple for Sink {
        type Ok = ();
        type Error = DummyErr;
        fn serialize_element<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), DummyErr> {
            v.serialize(CheckSer)
        }
        fn end(self) -> Result<(), DummyErr> {
            Ok(())
        }
    }
    impl serde::ser::SerializeTupleStruct for Sink {
        type Ok = ();
        type Error = DummyErr;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), DummyErr> {
            v.serialize(CheckSer)
        }
        fn end(self) -> Result<(), DummyErr> {
            Ok(())
        }
    }
    impl serde::ser::SerializeTupleVariant for Sink {
        type Ok = ();
        type Error = DummyErr;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), DummyErr> {
            v.serialize(CheckSer)
        }
        fn end(self) -> Result<(), DummyErr> {
            Ok(())
        }
    }
    impl serde::ser::SerializeMap for Sink {
        type Ok = ();
        type Error = DummyErr;
        fn serialize_key<T: ?Sized + Serialize>(&mut self, k: &T) -> Result<(), DummyErr> {
            k.serialize(CheckSer)
        }
        fn serialize_value<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), DummyErr> {
            v.serialize(CheckSer)
        }
        fn end(self) -> Result<(), DummyErr> {
            Ok(())
        }
    }
    impl serde::ser::SerializeStruct for Sink {
        type Ok = ();
        type Error = DummyErr;
        fn serialize_field<T: ?Sized + Serialize>(
            &mut self,
            _: &'static str,
            v: &T,
        ) -> Result<(), DummyErr> {
            v.serialize(CheckSer)
        }
        fn end(self) -> Result<(), DummyErr> {
            Ok(())
        }
    }
    impl serde::ser::SerializeStructVariant for Sink {
        type Ok = ();
        type Error = DummyErr;
        fn serialize_field<T: ?Sized + Serialize>(
            &mut self,
            _: &'static str,
            v: &T,
        ) -> Result<(), DummyErr> {
            v.serialize(CheckSer)
        }
        fn end(self) -> Result<(), DummyErr> {
            Ok(())
        }
    }

    let cfg = AdmissionGateConfig {
        fill_subset_semantics: FillSubsetSemantics::AllOrdersFilled,
        fee_treatment: FeeTreatment::Adr0014,
        option_buyback_policy: OptionBuybackPolicy::CollateralDelta,
        cash_quantum: 10,
        enable_privileged_cap: true,
        initial_order_capacity: 512,
        logical_gate_id: None,
    };
    cfg.serialize(CheckSer).unwrap();

    let ord = perp(42, Side::Sell, 7, 123, 120);
    ord.serialize(CheckSer).unwrap();
}
