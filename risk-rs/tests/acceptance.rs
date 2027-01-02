//! Mandatory acceptance & regression test suite for `risk-rs v0.2.0`
//! covering ADR 0002, ADR 0003 (Rounds 1–5), and ADR 0004 invariants I1–I11.

use std::collections::BTreeMap;

use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig, AssetId,
    BorrowTracker, DenseScenarioCache, DenseScenarioConfig, FeeModel, FeeTreatment,
    FillSubsetSemantics, IncrementalAccountCache, InstrumentId, InstrumentKind,
    KillSwitchActionFilter, KillSwitchMode, LinearMarginTier, LinearTierTable, LuldBreaker,
    MarginOracle, MarginQuery, MarginResult, NewOrderInput, OptionBuybackPolicy, OrderId,
    OrderShape, PositionEntry, PrivilegedOrigin, ProportionalFeeModel, ReferenceQuote,
    RejectReason, RestingOrderExposure, RiskAction, RiskContext, RiskError, RiskMonitor,
    RiskMonitorConfig, ScaledTokenBucket, ScopeAggregateThresholds, ScopeExposureView, ScopeKey,
    ScopeLimits, SellFeeBound, Side, StrategyId, StrictCashDefaultPolicy, TimestampNs,
    UnderlyingCappedFeeModel, UnderlyingId, VenueId, ZeroFeeModel,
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

    fn basis_quanta(
        &self,
        account: AccountId,
        instrument: InstrumentId,
    ) -> Result<i128, RiskError> {
        Ok(self
            .positions
            .get(&account)
            .and_then(|v| v.iter().find(|p| p.instrument_id == instrument))
            .map_or(0, |p| p.basis_quanta))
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

fn sample_ctx(account: u64, strategy: u64, instrument: u64) -> RiskContext {
    RiskContext {
        venue: VenueId(1),
        account: AccountId(account),
        strategy: StrategyId(strategy),
        underlying: UnderlyingId(1),
        instrument: InstrumentId(instrument),
    }
}

fn perp_order(inst: u64, side: Side, qty: u64, limit: u128, mark: u128) -> NewOrderInput {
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

struct SimpleAdditiveOracle {
    semantics: FillSubsetSemantics,
    tiers: LinearTierTable,
}

impl MarginOracle for SimpleAdditiveOracle {
    fn fill_subset_semantics(&self) -> FillSubsetSemantics {
        self.semantics
    }

    fn evaluate_margin(&self, query: &MarginQuery<'_>) -> Result<MarginResult, RiskError> {
        type InstLine = (i64, u128, u128, u128, u128, u64, u64, i128);
        let mut by_inst: BTreeMap<InstrumentId, InstLine> = BTreeMap::new();
        for p in query.positions {
            by_inst.insert(
                p.instrument_id,
                (
                    p.position_lots,
                    p.mark_price_ticks,
                    p.lot_size,
                    p.contract_num,
                    p.contract_den,
                    0,
                    0,
                    0,
                ),
            );
        }
        for r in query.resting_orders {
            if r.res_excluded && r.kind == InstrumentKind::Spot && r.side == Side::Buy {
                continue;
            }
            let e = by_inst.entry(r.instrument_id).or_insert((
                0,
                r.mark_price_ticks,
                r.lot_size,
                r.contract_num,
                r.contract_den,
                0,
                0,
                0,
            ));
            match r.side {
                Side::Buy => e.5 += r.qty_lots,
                Side::Sell => e.6 += r.qty_lots,
            }
            let add_loss = match query.fee_treatment {
                FeeTreatment::RestingFeesIncluded => r.frag_loss_quanta,
                FeeTreatment::Adr0014 => r.raw_loss_quanta.max(0),
            };
            e.7 += add_loss;
        }
        let mut req_total = 0_i128;
        let mut im_pos = 0_i128;
        let mut mm_pos = 0_i128;
        for (_, (q, mark, l, num, den, b, s, loss)) in by_inst {
            let qi = i128::from(q);
            let (iq, mq) = self.tiers.margin_for_lots(qi, mark, l, num, den)?;
            im_pos += iq;
            mm_pos += mq;
            let (ib, _) = self
                .tiers
                .margin_for_lots(qi + i128::from(b), mark, l, num, den)?;
            let (is, _) = self
                .tiers
                .margin_for_lots(qi - i128::from(s), mark, l, num, den)?;
            req_total += iq.max(ib).max(is) + loss;
        }
        Ok(MarginResult {
            initial_margin_positions_only: im_pos,
            maintenance_margin: mm_pos,
            required_with_orders: req_total,
        })
    }
}

#[test]
fn opposite_resting_orders_worst_case_fill_subset_and_different_worst_im_vs_collateral() {
    // Convexity violation MUST be rejected at tier config load.
    let non_convex = LinearTierTable::new(
        vec![
            LinearMarginTier {
                floor_notional: 0,
                im_bps: 1_000,
                mm_bps: 500,
            },
            LinearMarginTier {
                floor_notional: 500,
                im_bps: 800,
                mm_bps: 400,
            },
        ],
        1,
    );
    assert!(matches!(non_convex, Err(RiskError::InvalidConfig(_))));

    // Pos = 0, mark = 100, 10% IM -> 10 lots requires 100 IM.
    // Resting Buy 10 at 105 (d_lot = 5) and Sell 10 at 95 (d_lot = 5):
    // - Worst IM occurs if only one fills: max(im(10), im(-10)) = 100.
    // - Worst collateral loss occurs if BOTH fill: frag_loss_buy(50) + frag_loss_sell(50) = 100!
    // Total required = 100 + 100 = 200. Collateral 199 must fail on both Gate and Cache.
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let cfg = AdmissionGateConfig {
        fill_subset_semantics: FillSubsetSemantics::WorstCaseFillSubset,
        fee_treatment: FeeTreatment::RestingFeesIncluded,
        ..AdmissionGateConfig::default()
    };
    let (mut gate, _cap) = AdmissionGate::new(cfg, tiers.clone()).unwrap();
    let mut host = MockHost::default();
    host.collateral.insert(AccountId(1), 199);
    host.cash.insert(AccountId(1), 199);
    let ctx = sample_ctx(1, 1, 1);

    let buy10 = perp_order(1, Side::Buy, 10, 105, 100);
    let hold_buy = gate
        .reserve(
            &ctx,
            &buy10,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    gate.commit(hold_buy, OrderId(1));

    // Zero collateral would pass naive Buy10+Sell10 cancellation, but WorstCaseFillSubset rejects Sell 10!
    let sell10 = perp_order(1, Side::Sell, 10, 95, 100);
    assert_eq!(
        gate.reserve(
            &ctx,
            &sell10,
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

    // Check IncrementalAccountCache matches MarginOracle identically at boundary 199 vs 200.
    let oracle = SimpleAdditiveOracle {
        semantics: FillSubsetSemantics::WorstCaseFillSubset,
        tiers: tiers.clone(),
    };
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
    let (ok_199, _, req_199) = cache
        .evaluate_candidate(199, &[], &resting, &sell10, &ZeroFeeModel, Some(&oracle))
        .unwrap();
    assert!(!ok_199);
    assert_eq!(req_199, 200);

    let (ok_200, _, req_200) = cache
        .evaluate_candidate(200, &[], &resting, &sell10, &ZeroFeeModel, Some(&oracle))
        .unwrap();
    assert!(ok_200);
    assert_eq!(req_200, 200);
    assert_eq!(cache.stats().answered, 2);
}

#[test]
fn fragmented_execution_fee_rounding_04_quanta_per_lot_two_fills() {
    // 0.4 quanta/lot rounded up per execution -> max_fee_per_lot = 1, 2-lot whole fill = ceil(0.8) = 1.
    // Price = 40, rate = 100 bps (1%) => 40 * 1% = 0.4 per lot!
    let fee_model = ProportionalFeeModel {
        max_rate_bps: 100,
        flat_per_fill_quanta: 0,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    };
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap(); // 10% of 2*40 = 8 IM
    let (mut gate, _) = AdmissionGate::new(
        AdmissionGateConfig {
            fill_subset_semantics: FillSubsetSemantics::WorstCaseFillSubset,
            fee_treatment: FeeTreatment::RestingFeesIncluded,
            ..AdmissionGateConfig::default()
        },
        tiers,
    )
    .unwrap();
    let mut host = MockHost::default();
    // Single 2-lot fill would need 8 (IM) + 1 (fee) = 9.
    // Under fragmentation safety, 2 * 1 = 2 must be reserved for fees -> need 8 + 2 = 10!
    host.collateral.insert(AccountId(1), 9);
    host.cash.insert(AccountId(1), 9);
    let ctx = sample_ctx(1, 1, 1);
    let buy2 = perp_order(1, Side::Buy, 2, 40, 40);
    assert_eq!(
        gate.reserve(
            &ctx,
            &buy2,
            &host,
            &host,
            &fee_model,
            None,
            None,
            TimestampNs(1)
        )
        .unwrap_err(),
        RejectReason::InsufficientCollateral
    );

    host.collateral.insert(AccountId(1), 10);
    host.cash.insert(AccountId(1), 10);
    let hold = gate
        .reserve(
            &ctx,
            &buy2,
            &host,
            &host,
            &fee_model,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap();
    assert_eq!(hold.reserved_cash(), 2);
    gate.commit(hold, OrderId(10));

    // Sequential 1-lot partial fills paying 1 quantum each: reserve remains >= 1 after fill #1!
    gate.on_fill(OrderId(10), 1, 0, 1);
    let (rem, res_cash, booked, init_res) = gate.order_booking_stats(OrderId(10)).unwrap();
    assert_eq!(rem, 1);
    assert_eq!(res_cash, 1);
    assert_eq!(booked, 1);
    assert_eq!(init_res, 2);

    gate.on_fill(OrderId(10), 1, 0, 1);
    gate.release(OrderId(10));
    assert_eq!(gate.account_reserved(AccountId(1)), (0, 0));
}

#[test]
fn sell_price_improvement_subquantum_and_stepped_tariff_r5() {
    // 1) BoundedByNotionalDelta: sell limit 100, mark 100, 1% -> frag_loss includes +c_q (1+1=2).
    // Fill at 110: d_fill = -10, fee = 2 -> -8 <= 2.
    let prop_fee = ProportionalFeeModel {
        max_rate_bps: 100,
        flat_per_fill_quanta: 0,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    };
    let (frag, _, _, _, per_lot) = risk_rs::compute_order_risk_terms(
        InstrumentId(1),
        InstrumentKind::LinearFutureOrPerp,
        Side::Sell,
        1,
        100,
        100,
        100,
        1,
        1,
        1,
        1,
        FeeTreatment::RestingFeesIncluded,
        &prop_fee,
    )
    .unwrap();
    assert_eq!(per_lot, 2);
    assert_eq!(frag, 2);

    // 2) Sub-quantum tick case: l*M = 0.5 (contract_num=1, contract_den=2), c_q=1, 2% fee:
    // limit=100, fill=101 -> fee(101) = ceil(101 * 0.5 * 0.02) = 2 while d_fill = 0.
    // +c_q slack gives bound 1 + 1 = 2 >= 2!
    let subq_fee = ProportionalFeeModel {
        max_rate_bps: 200,
        flat_per_fill_quanta: 0,
        lot_size: 1,
        contract_num: 1,
        contract_den: 2,
        cash_quantum: 1,
        truncate_whole_order: false,
    };
    let (frag_subq, _, _, _, _) = risk_rs::compute_order_risk_terms(
        InstrumentId(1),
        InstrumentKind::LinearFutureOrPerp,
        Side::Sell,
        1,
        100,
        100,
        100,
        1,
        1,
        2,
        1,
        FeeTreatment::RestingFeesIncluded,
        &subq_fee,
    )
    .unwrap();
    assert_eq!(frag_subq, 2);

    // 3) Codex R5 stepped tariff: fee=1 at p=100, fee=20 at p=110 (actual combined = -10 + 20 = 10 > 2).
    // RequiresCertifiedIntervalBound MUST NOT use +c_q; rejects when None, enforces 10 when certified!
    struct SteppedTariff(Option<i128>);
    impl FeeModel for SteppedTariff {
        fn max_fee_order(
            &self,
            _: InstrumentId,
            _: Side,
            p: u128,
            q: u64,
            _: u128,
        ) -> Result<i128, RiskError> {
            let f = if p >= 110 { 20 } else { 1 };
            Ok(f * i128::from(q))
        }
        fn max_fee_per_lot_index_independent(
            &self,
            _: InstrumentId,
            _: Side,
            p: u128,
        ) -> Result<i128, RiskError> {
            Ok(if p >= 110 { 20 } else { 1 })
        }
        fn max_fee_per_lot_at_index(
            &self,
            _: InstrumentId,
            _: Side,
            p: u128,
            _: u128,
        ) -> Result<i128, RiskError> {
            Ok(if p >= 110 { 20 } else { 1 })
        }
        fn sell_fee_bound(&self, _: InstrumentId) -> SellFeeBound {
            SellFeeBound::RequiresCertifiedIntervalBound
        }
        fn certified_max_loss_plus_fee_per_lot(
            &self,
            _: InstrumentId,
            _: Side,
            _: u128,
            _: u128,
            _: u128,
        ) -> Result<Option<i128>, RiskError> {
            Ok(self.0)
        }
    }

    assert_eq!(
        risk_rs::compute_order_risk_terms(
            InstrumentId(1),
            InstrumentKind::LinearFutureOrPerp,
            Side::Sell,
            1,
            100,
            100,
            100,
            1,
            1,
            1,
            1,
            FeeTreatment::RestingFeesIncluded,
            &SteppedTariff(None),
        )
        .unwrap_err(),
        RejectReason::FeeUncertified
    );
    let (cert_frag, _, _, _, _) = risk_rs::compute_order_risk_terms(
        InstrumentId(1),
        InstrumentKind::LinearFutureOrPerp,
        Side::Sell,
        1,
        100,
        100,
        100,
        1,
        1,
        1,
        1,
        FeeTreatment::RestingFeesIncluded,
        &SteppedTariff(Some(10)),
    )
    .unwrap();
    assert_eq!(cert_frag, 10);
}

#[test]
fn index_drift_underlying_capped_and_cash_spot_flat_fee_res() {
    // UnderlyingCapped: cap 12.5% (1250 bps) of premium = 100 -> 13 quanta ceil per lot index-independently,
    // even if admitted at low index I_0 = 100 (where rate_bps=300 gives only 3).
    let opt_fee = UnderlyingCappedFeeModel {
        rate_bps: 300,
        cap_bps: 1_250,
        flat_per_fill_quanta: 0,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    };
    let ind = opt_fee
        .max_fee_per_lot_index_independent(InstrumentId(1), Side::Buy, 100)
        .unwrap();
    assert_eq!(ind, 13);
    let at_low = opt_fee
        .max_fee_per_lot_at_index(InstrumentId(1), Side::Buy, 100, 100)
        .unwrap();
    assert_eq!(at_low, 3);
    let at_high = opt_fee
        .max_fee_per_lot_at_index(InstrumentId(1), Side::Buy, 100, 10_000)
        .unwrap();
    assert_eq!(at_high, 13);

    // Cash-funded Spot buy with f_flat = 1, r_max = 0, qty = 2, price = 50 -> principal 100, RES = 102!
    let flat_fee = ProportionalFeeModel {
        max_rate_bps: 0,
        flat_per_fill_quanta: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    };
    let (mut gate, _) = AdmissionGate::new(
        AdmissionGateConfig::default(),
        LinearTierTable::flat(1_000, 500, 1).unwrap(),
    )
    .unwrap();
    let mut host = MockHost::default();
    host.cash.insert(AccountId(1), 101);
    host.collateral.insert(AccountId(1), 101);
    let ctx = sample_ctx(1, 1, 9);
    let spot_buy = NewOrderInput {
        kind: InstrumentKind::Spot,
        ..perp_order(9, Side::Buy, 2, 50, 50)
    };
    assert_eq!(
        gate.reserve(
            &ctx,
            &spot_buy,
            &host,
            &host,
            &flat_fee,
            None,
            None,
            TimestampNs(1)
        )
        .unwrap_err(),
        RejectReason::InsufficientCash
    );
    host.cash.insert(AccountId(1), 102);
    host.collateral.insert(AccountId(1), 102);
    let hold = gate
        .reserve(
            &ctx,
            &spot_buy,
            &host,
            &host,
            &flat_fee,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap();
    assert_eq!(hold.reserved_cash(), 102);
    gate.commit(hold, OrderId(5));
    gate.on_fill(OrderId(5), 1, 50, 1);
    assert_eq!(gate.order_booking_stats(OrderId(5)).unwrap().1, 51);
    gate.on_fill(OrderId(5), 1, 50, 1);
    gate.release(OrderId(5));
    assert_eq!(gate.account_reserved(AccountId(1)), (0, 0));
}

#[test]
fn adr0014_parity_config_guard_and_abs_126_fallback() {
    // 1) (AllOrdersFilled, RestingFeesIncluded) MUST be rejected with InvalidConfig (Claude R5-3).
    let invalid_cfg = AdmissionGateConfig {
        fill_subset_semantics: FillSubsetSemantics::AllOrdersFilled,
        fee_treatment: FeeTreatment::RestingFeesIncluded,
        ..AdmissionGateConfig::default()
    };
    assert!(matches!(
        AdmissionGate::new(invalid_cfg, LinearTierTable::flat(1_000, 500, 1).unwrap()),
        Err(RiskError::InvalidConfig(_))
    ));

    // 2) Adr0014 truncating vs ceiling whole-order max_fee_order on 2 lots @ 40 (0.4/lot -> 0.8 total).
    let fee_trunc = ProportionalFeeModel {
        max_rate_bps: 100,
        flat_per_fill_quanta: 0,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: true,
    };
    assert_eq!(
        fee_trunc
            .max_fee_order(InstrumentId(1), Side::Buy, 40, 2, 40)
            .unwrap(),
        0
    );
    let fee_ceil = ProportionalFeeModel {
        truncate_whole_order: false,
        ..fee_trunc
    };
    assert_eq!(
        fee_ceil
            .max_fee_order(InstrumentId(1), Side::Buy, 40, 2, 40)
            .unwrap(),
        1
    );

    // 3) ABS >= 2^126 falls back cleanly to MarginOracle instead of answering from fast cache.
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let oracle = SimpleAdditiveOracle {
        semantics: FillSubsetSemantics::WorstCaseFillSubset,
        tiers: tiers.clone(),
    };
    let mut cache = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::Adr0014,
        tiers,
    )
    .unwrap();
    cache.rebuild(&[], &[], 0);
    let huge_coll = (1_i128 << 126) + 100;
    let ord = perp_order(1, Side::Buy, 1, 100, 100);
    let (ok, _, _) = cache
        .evaluate_candidate(huge_coll, &[], &[], &ord, &ZeroFeeModel, Some(&oracle))
        .unwrap();
    assert!(ok);
    assert_eq!(cache.stats().fallbacks, 1);
    assert_eq!(cache.stats().answered, 0);
}

#[test]
fn scenario_pm_leg_out_strict_cash_vs_collateral_delta() {
    // 1) DenseScenarioCache & XM3-13b risk-reducing leg-out test.
    let mut slab = DenseScenarioCache::new(DenseScenarioConfig {
        cash_dp: 2,
        product_scale_k: 6,
        num_scenarios: 2,
        short_option_floor_bps: 500,
        linear_floor_bps: 200,
        fee_treatment: FeeTreatment::RestingFeesIncluded,
        grid_moves_bps: vec![-1_000, 1_000],
    })
    .unwrap();
    let b_before = slab
        .evaluate_portfolio_b(&[100, -100, -100, 100], &[], &[], 0, 40)
        .unwrap();
    let b_after_unhedged = slab
        .evaluate_portfolio_b(&[100, -100], &[], &[], 0, 20)
        .unwrap();
    assert_eq!(b_before, 40);
    assert_eq!(b_after_unhedged, 120);
    // Closing one leg increases B(P', O) from 40 -> 120 so XM3-13b rejects leg-out!
    assert!(!DenseScenarioCache::check_xm3_13b_reducing(
        0,
        b_before,
        b_after_unhedged
    ));

    // 2) Short-option buyback with negative cash passes under default CollateralDelta.
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let mut host = MockHost::default();
    host.cash.insert(AccountId(1), -500);
    host.collateral.insert(AccountId(1), 5_000);
    host.positions.insert(
        AccountId(1),
        vec![PositionEntry {
            instrument_id: InstrumentId(2),
            kind: InstrumentKind::Option,
            position_lots: -10,
            basis_quanta: -1_000,
            mark_price_ticks: 50,
            index_price_ticks: 1_000,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
        }],
    );
    let buyback = NewOrderInput {
        instrument_id: InstrumentId(2),
        kind: InstrumentKind::Option,
        side: Side::Buy,
        qty_lots: 5,
        limit_price_ticks: 50,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks: 50,
        index_price_ticks: 1_000,
        tick_size: 1,
        is_cancel: false,
        reduce_only: false,
        trigger: false,
    };
    let ctx = sample_ctx(1, 1, 2);

    let (mut gate_cd, _) =
        AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
    let hold_cd = gate_cd
        .reserve(
            &ctx,
            &buyback,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    gate_cd.rollback(hold_cd);

    // 3) Under StrictCash + ScenarioPm oracle whose margin release exceeds premium (XM3-13b passes!),
    // normal reserve STILL fails with InsufficientCash; PrivilegedOrigin bypasses under AllowPrivilegedOnly.
    struct ReleasingOracle;
    impl MarginOracle for ReleasingOracle {
        fn fill_subset_semantics(&self) -> FillSubsetSemantics {
            FillSubsetSemantics::WorstCaseFillSubset
        }
        fn evaluate_margin(&self, q: &MarginQuery<'_>) -> Result<MarginResult, RiskError> {
            let req = if q.candidate.is_some() { 1_000 } else { 2_000 };
            Ok(MarginResult {
                initial_margin_positions_only: 2_000,
                maintenance_margin: 1_000,
                required_with_orders: req,
            })
        }
    }

    let strict_cfg = AdmissionGateConfig {
        option_buyback_policy: OptionBuybackPolicy::StrictCash(
            StrictCashDefaultPolicy::AllowPrivilegedOnly,
        ),
        ..AdmissionGateConfig::default()
    };
    let (mut gate_sc, cap) = AdmissionGate::new(strict_cfg, tiers).unwrap();
    let cap = cap.unwrap();
    assert_eq!(
        gate_sc
            .reserve(
                &ctx,
                &buyback,
                &host,
                &host,
                &ZeroFeeModel,
                Some(&ReleasingOracle),
                None,
                TimestampNs(1),
            )
            .unwrap_err(),
        RejectReason::InsufficientCash
    );
    let priv_hold = gate_sc
        .evaluate_privileged(
            &cap,
            PrivilegedOrigin::LiquidationCloseout,
            &ctx,
            &buyback,
            &host,
            &ZeroFeeModel,
        )
        .unwrap();
    gate_sc.rollback(priv_hold);
}

#[test]
fn pending_cancel_and_hierarchical_scope_open_orders_and_reconcile() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let (mut gate, _) = AdmissionGate::new(AdmissionGateConfig::default(), tiers).unwrap();
    // Account max_open_orders = 10; Strategy 1 & 2 each allow 8.
    gate.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Account(AccountId(1)),
            ScopeLimits {
                aggregates: ScopeAggregateThresholds {
                    max_open_orders: Some(10),
                    ..ScopeAggregateThresholds::default()
                },
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    for s in [1_u64, 2] {
        gate.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Strategy(StrategyId(s)),
                ScopeLimits {
                    aggregates: ScopeAggregateThresholds {
                        max_open_orders: Some(8),
                        ..ScopeAggregateThresholds::default()
                    },
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
    }

    let mut host = MockHost::default();
    host.cash.insert(AccountId(1), 100_000);
    host.collateral.insert(AccountId(1), 100_000);
    host.positions.insert(
        AccountId(1),
        vec![PositionEntry {
            instrument_id: InstrumentId(1),
            kind: InstrumentKind::LinearFutureOrPerp,
            position_lots: 10,
            basis_quanta: 1_000,
            mark_price_ticks: 100,
            index_price_ticks: 100,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
        }],
    );

    // Commit 6 reducing Sell-1 lots on Strategy 1, then mark order 1 as PendingCancel!
    let mut oid = 1_u64;
    for s in [1_u64, 2] {
        let count = if s == 1 { 6 } else { 4 };
        for _ in 0..count {
            let ctx = sample_ctx(1, s, 1);
            let ord = perp_order(1, Side::Sell, 1, 100, 100);
            let hold = gate
                .reserve(
                    &ctx,
                    &ord,
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(1),
                )
                .unwrap();
            gate.commit(hold, OrderId(oid));
            oid += 1;
        }
    }
    // 10 open orders reached -> 11th on Strategy 2 MUST reject against Account(10) even though Strategy 2 has 4 < 8!
    let ctx2 = sample_ctx(1, 2, 1);
    let extra = perp_order(1, Side::Buy, 1, 100, 100);
    assert_eq!(
        gate.reserve(
            &ctx2,
            &extra,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2)
        )
        .unwrap_err(),
        RejectReason::MaxOpenOrdersExceeded
    );

    // Mark order 1 PendingCancel and set Account ReduceOnly -> trying to sell another 1 lot MUST be rejected
    // because 10 reducing lots remain committed in resting state until release(OrderId(1))!
    gate.mark_pending_cancel(OrderId(1)).unwrap();
    gate.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Account(AccountId(1)),
            ScopeLimits {
                kill_switch: KillSwitchMode::ReduceOnly,
                aggregates: ScopeAggregateThresholds {
                    max_open_orders: None,
                    ..ScopeAggregateThresholds::default()
                },
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    let sign_flip = perp_order(1, Side::Sell, 1, 100, 100);
    assert_eq!(
        gate.reserve(
            &sample_ctx(1, 1, 1),
            &sign_flip,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(3)
        )
        .unwrap_err(),
        RejectReason::ReduceOnlyRequired
    );
    gate.reconcile_scope_orders(&[
        (ScopeKey::Account(AccountId(1)), 10),
        (ScopeKey::Strategy(StrategyId(1)), 6),
        (ScopeKey::Strategy(StrategyId(2)), 4),
    ])
    .unwrap();

    // Releasing PendingCancel order frees its reducing room; resize rollback preserves old hold.
    gate.release(OrderId(1));
    let hold_after_rel = gate
        .reserve(
            &sample_ctx(1, 1, 1),
            &sign_flip,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(4),
        )
        .unwrap();
    gate.commit(hold_after_rel, OrderId(99));

    let resize_hold = gate
        .resize(
            &sample_ctx(1, 1, 1),
            OrderId(2),
            &OrderShape {
                side: Side::Sell,
                qty_lots: 1,
                limit_price_ticks: 100,
                reduce_only: false,
                trigger: false,
            },
            &OrderShape {
                side: Side::Sell,
                qty_lots: 1,
                limit_price_ticks: 105,
                reduce_only: false,
                trigger: false,
            },
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(5),
        )
        .unwrap();
    gate.rollback(resize_hold);
}

#[test]
fn token_bucket_path_independence_luld_borrow_and_risk_monitor() {
    // Path independence: 1_000 x 1ns refill == 1 x 1_000ns refill + backward timestamp safety.
    let mut tb_steps = ScaledTokenBucket::new(10, 5_000, TimestampNs(1_000), true).unwrap();
    let mut tb_jump = tb_steps;
    assert!(tb_steps.try_consume(TimestampNs(1_000), 10, false).unwrap());
    assert!(tb_jump.try_consume(TimestampNs(1_000), 10, false).unwrap());

    for t in 1..=1_000 {
        tb_steps.refill(TimestampNs(1_000 + t)).unwrap();
    }
    tb_jump.refill(TimestampNs(2_000)).unwrap();
    assert_eq!(tb_steps.scaled_tokens(), tb_jump.scaled_tokens());
    // Backward timestamp must not change tokens.
    let before_back = tb_jump.scaled_tokens();
    tb_jump.refill(TimestampNs(500)).unwrap();
    assert_eq!(tb_jump.scaled_tokens(), before_back);

    // LULD zero-div circuit breaker.
    let mut luld = LuldBreaker::new(500, 10_000, 5_000, 10_000, TimestampNs(1_000)).unwrap();
    assert!(luld.observe_price(10_400, TimestampNs(2_000)).is_ok());
    assert_eq!(
        luld.observe_price(10_600, TimestampNs(3_000)).unwrap_err(),
        RejectReason::CircuitBreakerTripped
    );

    // Borrow locate.
    let mut borrow = BorrowTracker::new();
    borrow.set_allocated_borrow(AccountId(1), AssetId(1), 10);
    assert!(
        borrow
            .check_short_locate(AccountId(1), AssetId(1), 5, 3, 12)
            .is_ok()
    );
    assert_eq!(
        borrow
            .check_short_locate(AccountId(1), AssetId(1), 5, 3, 13)
            .unwrap_err(),
        RejectReason::ShortLocateInsufficient
    );

    // Look-ahead MD rejected by price band helper.
    let quote = ReferenceQuote {
        index_ticks: 100,
        mark_ticks: Some(100),
        best_bid_ticks: Some(99),
        best_ask_ticks: Some(101),
        timestamp: TimestampNs(200),
        ..ReferenceQuote::default()
    };
    assert_eq!(
        risk_rs::check_price_band_and_freshness(
            Side::Buy,
            100,
            &quote,
            TimestampNs(150),
            Some(50),
            Some(500)
        )
        .unwrap_err(),
        RejectReason::LookAheadMarketData
    );

    // RiskMonitor daily loss emits SetKillSwitch + CancelAllResting(RiskIncreasingOnly).
    let mut monitor = RiskMonitor::new(
        RiskMonitorConfig {
            scope: ScopeKey::Account(AccountId(1)),
            max_intraday_drawdown_quanta: Some(500),
            cancel_increasing_on_loss_trip: true,
            ..RiskMonitorConfig::default()
        },
        10_000,
        TimestampNs(0),
    );
    let actions = monitor.on_equity_update(9_400);
    assert!(actions.contains(&RiskAction::SetKillSwitch {
        scope: ScopeKey::Account(AccountId(1)),
        mode: KillSwitchMode::ReduceOnly,
    }));
    assert!(actions.contains(&RiskAction::CancelAllResting {
        scope: ScopeKey::Account(AccountId(1)),
        filter: KillSwitchActionFilter::RiskIncreasingOnly,
    }));
}

#[cfg(feature = "margin")]
#[test]
fn differential_margin_rs_oracle_matches_incremental_cache() {
    let tiers = vec![LinearMarginTier {
        floor_notional: 0,
        im_bps: 1_000,
        mm_bps: 500,
    }];
    let table = LinearTierTable::new(tiers.clone(), 100).unwrap(); // dp = 2 -> quantum = 100? Wait: scale=2 uses cash_quantum=1 at dp=2 in margin-rs.
    let table_dp2 = LinearTierTable::new(
        vec![LinearMarginTier {
            floor_notional: 0,
            im_bps: 1_000,
            mm_bps: 500,
        }],
        1,
    )
    .unwrap();
    let _ = table;
    let oracle =
        risk_rs::MarginRsOracle::new(&tiers, 0, FillSubsetSemantics::WorstCaseFillSubset).unwrap();
    let mut cache = IncrementalAccountCache::new(
        AccountId(42),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        table_dp2,
    )
    .unwrap();
    let pos = [PositionEntry {
        instrument_id: InstrumentId(7),
        kind: InstrumentKind::LinearFutureOrPerp,
        position_lots: 10,
        basis_quanta: 1_000,
        mark_price_ticks: 100,
        index_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
    }];
    cache.rebuild(&pos, &[], 0);
    let cand = perp_order(7, Side::Buy, 5, 102, 100);
    let (ok_cache, avail_cache, req_cache) = cache
        .evaluate_candidate(500, &pos, &[], &cand, &ZeroFeeModel, Some(&oracle))
        .unwrap();
    let res_oracle = oracle
        .evaluate_margin(&MarginQuery {
            account: AccountId(42),
            collateral_quanta: 500,
            fee_treatment: FeeTreatment::RestingFeesIncluded,
            positions: &pos,
            resting_orders: &[RestingOrderExposure {
                instrument_id: InstrumentId(7),
                kind: InstrumentKind::LinearFutureOrPerp,
                side: Side::Buy,
                qty_lots: 5,
                limit_price_ticks: 102,
                mark_price_ticks: 100,
                index_price_ticks: 100,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                tick_size: 1,
                frag_loss_quanta: 10,
                raw_loss_quanta: 10,
                res_excluded: false,
                res_quanta: 0,
            }],
            candidate: Some(&cand),
            ..MarginQuery::default()
        })
        .unwrap();
    assert_eq!(req_cache, res_oracle.required_with_orders);
    assert_eq!(ok_cache, avail_cache >= req_cache);
}
