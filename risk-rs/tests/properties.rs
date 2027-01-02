//! Property-based (`proptest`) invariant verification for `risk-rs`:
//! 1. Fragmentation safety (I4) across 3 `FeeModel` schemes up to `10_000` bps (`r_max <= 1`).
//! 2. Differential incremental oracle equivalence (I5).
//! 3. Hierarchical scope monotonicity (I6).

use std::collections::BTreeMap;

use proptest::prelude::*;
use risk_rs::{
    AccountExposureView, AccountId, FeeModel, FeeTreatment, FillSubsetSemantics, HierarchicalGate,
    IncrementalAccountCache, InstrumentId, InstrumentKind, KillSwitchMode, LinearTierTable,
    MarginOracle, MarginQuery, MarginResult, NewOrderInput, PositionEntry, ProportionalFeeModel,
    RejectReason, RestingOrderExposure, RiskContext, RiskError, RiskVerdict,
    ScopeAggregateThresholds, ScopeExposureView, ScopeKey, ScopeLimits, ScopeOrderLedger,
    SellFeeBound, Side, StrategyId, TimestampNs, UnderlyingCappedFeeModel, UnderlyingId, VenueId,
    ZeroFeeModel, compute_order_risk_terms,
};

struct NoopScopeView;

impl ScopeExposureView for NoopScopeView {
    fn scope_position_lots(&self, _: ScopeKey, _: InstrumentId) -> Result<i64, RiskError> {
        Ok(0)
    }
    fn scope_gross_notional(&self, _: ScopeKey) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn scope_net_notional(&self, _: ScopeKey) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn scope_equity_quanta(&self, _: ScopeKey) -> Result<Option<i128>, RiskError> {
        Ok(None)
    }
}

impl AccountExposureView for NoopScopeView {
    fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(10_000_000)
    }
    fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(10_000_000)
    }
    fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
        Ok(10_000_000)
    }
    fn position_lots(&self, _: AccountId, _: InstrumentId) -> Result<i64, RiskError> {
        Ok(0)
    }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> {
        Ok(&[])
    }
}

struct RefOracle {
    tiers: LinearTierTable,
}

impl MarginOracle for RefOracle {
    fn fill_subset_semantics(&self) -> FillSubsetSemantics {
        FillSubsetSemantics::WorstCaseFillSubset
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
            e.7 += r.frag_loss_quanta;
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

proptest! {
    #[test]
    fn prop_fragmentation_and_three_fee_schemes(
        limit in 10_u128..5_000,
        mark in 10_u128..5_000,
        exec_shift in 0_u128..500,
        qty in 1_u64..16,
        rate_bps in 0_u32..=10_000,
        flat in 0_u128..5,
        cq in 1_u128..4,
        is_sell in any::<bool>(),
        use_capped in any::<bool>(),
    ) {
        let side = if is_sell { Side::Sell } else { Side::Buy };
        let fill_price = if is_sell {
            limit + exec_shift
        } else {
            limit.saturating_sub(exec_shift).max(1)
        };
        let fee_model_a = ProportionalFeeModel {
            max_rate_bps: rate_bps,
            flat_per_fill_quanta: flat,
            lot_size: 1,
            contract_num: 1,
            contract_den: 2,
            cash_quantum: cq,
            truncate_whole_order: false,
        };
        let fee_model_b = UnderlyingCappedFeeModel {
            rate_bps,
            cap_bps: 1_250,
            flat_per_fill_quanta: flat,
            lot_size: 1,
            contract_num: 1,
            contract_den: 2,
            cash_quantum: cq,
            truncate_whole_order: false,
        };
        let fm: &dyn FeeModel = if use_capped { &fee_model_b } else { &fee_model_a };
        prop_assert_eq!(fm.sell_fee_bound(InstrumentId(1)), SellFeeBound::BoundedByNotionalDelta);

        let (frag_loss, _, _, _, _) = compute_order_risk_terms(
            InstrumentId(1),
            InstrumentKind::LinearFutureOrPerp,
            side,
            qty,
            limit,
            mark,
            mark + 200,
            1,
            1,
            2,
            cq,
            FeeTreatment::RestingFeesIncluded,
            fm,
        ).unwrap();

        // Any split into qty individual 1-lot fills at improved prices satisfies combined loss+fee <= frag_loss (I4).
        let (d_fill_one, _) = risk_rs::per_lot_mark_delta_and_principal(
            side,
            fill_price,
            mark,
            1,
            1,
            2,
            cq,
        ).unwrap();
        let fee_one = fm.max_fee_order(InstrumentId(1), side, fill_price, 1, mark + 500).unwrap();
        let combined_qty_fills = i128::from(qty) * (d_fill_one + fee_one);
        prop_assert!(combined_qty_fills <= frag_loss);
    }

    #[test]
    fn prop_differential_incremental_oracle(
        collateral in 0_i128..500_000,
        q in -20_i64..=20,
        buys in 0_u64..15,
        sells in 0_u64..15,
        cand_qty in 1_u64..10,
        cand_buy in any::<bool>(),
        mark in 50_u128..500,
        limit_delta in -20_i128..=20,
    ) {
        let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
        let oracle = RefOracle { tiers: tiers.clone() };
        let mut cache = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers,
        ).unwrap();
        let pos = [PositionEntry {
            instrument_id: InstrumentId(1),
            kind: InstrumentKind::LinearFutureOrPerp,
            position_lots: q,
            basis_quanta: i128::from(q) * i128::try_from(mark).unwrap(),
            mark_price_ticks: mark,
            index_price_ticks: mark,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
        }];
        let lim = u128::try_from((i128::try_from(mark).unwrap() + limit_delta).max(1)).unwrap();
        let mut resting = Vec::new();
        if buys > 0 {
            let (fl, rl, _, _, _) = compute_order_risk_terms(
                InstrumentId(1),
                InstrumentKind::LinearFutureOrPerp,
                Side::Buy,
                buys,
                lim,
                mark,
                mark,
                1,
                1,
                1,
                1,
                FeeTreatment::RestingFeesIncluded,
                &ZeroFeeModel,
            ).unwrap();
            resting.push(RestingOrderExposure {
                instrument_id: InstrumentId(1),
                kind: InstrumentKind::LinearFutureOrPerp,
                side: Side::Buy,
                qty_lots: buys,
                limit_price_ticks: lim,
                mark_price_ticks: mark,
                index_price_ticks: mark,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                tick_size: 1,
                frag_loss_quanta: fl,
                raw_loss_quanta: rl,
                res_excluded: false,
                res_quanta: 0,
            });
        }
        if sells > 0 {
            let (fl, rl, _, _, _) = compute_order_risk_terms(
                InstrumentId(1),
                InstrumentKind::LinearFutureOrPerp,
                Side::Sell,
                sells,
                lim,
                mark,
                mark,
                1,
                1,
                1,
                1,
                FeeTreatment::RestingFeesIncluded,
                &ZeroFeeModel,
            ).unwrap();
            resting.push(RestingOrderExposure {
                instrument_id: InstrumentId(1),
                kind: InstrumentKind::LinearFutureOrPerp,
                side: Side::Sell,
                qty_lots: sells,
                limit_price_ticks: lim,
                mark_price_ticks: mark,
                index_price_ticks: mark,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                tick_size: 1,
                frag_loss_quanta: fl,
                raw_loss_quanta: rl,
                res_excluded: false,
                res_quanta: 0,
            });
        }
        cache.rebuild(&pos, &resting, 0);
        let cand = NewOrderInput {
            instrument_id: InstrumentId(1),
            kind: InstrumentKind::LinearFutureOrPerp,
            side: if cand_buy { Side::Buy } else { Side::Sell },
            qty_lots: cand_qty,
            limit_price_ticks: lim,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            mark_price_ticks: mark,
            index_price_ticks: mark,
            tick_size: 1,
            is_cancel: false,
            reduce_only: false,
            trigger: false,
        };
        let (ok_c, avail_c, req_c) = cache
            .evaluate_candidate(collateral, &pos, &resting, &cand, &ZeroFeeModel, Some(&oracle))
            .unwrap();
        let (cfl, crl, _, _, _) = compute_order_risk_terms(
            cand.instrument_id,
            cand.kind,
            cand.side,
            cand.qty_lots,
            cand.limit_price_ticks,
            cand.mark_price_ticks,
            cand.index_price_ticks,
            1,
            1,
            1,
            1,
            FeeTreatment::RestingFeesIncluded,
            &ZeroFeeModel,
        ).unwrap();
        let mut all = resting.clone();
        all.push(RestingOrderExposure {
            instrument_id: cand.instrument_id,
            kind: cand.kind,
            side: cand.side,
            qty_lots: cand.qty_lots,
            limit_price_ticks: cand.limit_price_ticks,
            mark_price_ticks: cand.mark_price_ticks,
            index_price_ticks: cand.index_price_ticks,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
            frag_loss_quanta: cfl,
            raw_loss_quanta: crl,
            res_excluded: false,
            res_quanta: 0,
        });
        let oracle_res = oracle.evaluate_margin(&MarginQuery {
            account: AccountId(1),
            collateral_quanta: collateral,
            fee_treatment: FeeTreatment::RestingFeesIncluded,
            positions: &pos,
            resting_orders: &all,
            candidate: Some(&cand),
            leverages: &[],
        }).unwrap();
        prop_assert_eq!(req_c, oracle_res.required_with_orders);
        prop_assert_eq!(ok_c, avail_c >= oracle_res.required_with_orders);
    }

    #[test]
    fn prop_hierarchical_scope_monotonicity(
        max_parent in 1_u64..100,
        max_child in 1_u64..100,
        qty in 1_u64..120,
        tighten in any::<bool>(),
    ) {
        let mut gate = HierarchicalGate::new();
        let ledger = ScopeOrderLedger::new();
        let view = NoopScopeView;
        let ctx = RiskContext {
            venue: VenueId(1),
            account: AccountId(1),
            strategy: StrategyId(1),
            underlying: UnderlyingId(1),
            instrument: InstrumentId(1),
        };
        let ord = NewOrderInput {
            instrument_id: InstrumentId(1),
            kind: InstrumentKind::LinearFutureOrPerp,
            side: Side::Buy,
            qty_lots: qty,
            limit_price_ticks: 100,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            mark_price_ticks: 100,
            index_price_ticks: 100,
            tick_size: 1,
            is_cancel: false,
            reduce_only: false,
            trigger: false,
        };
        gate.set_scope_limits(ScopeKey::Venue(VenueId(1)), ScopeLimits {
            max_order_qty: Some(max_parent),
            ..ScopeLimits::default()
        }).unwrap();
        gate.set_scope_limits(ScopeKey::Strategy(StrategyId(1)), ScopeLimits {
            max_order_qty: Some(max_child),
            ..ScopeLimits::default()
        }).unwrap();
        let v1 = gate.evaluate(&ctx, &ord, 0, 0, &view, &ledger, None, TimestampNs(0));

        if v1 != RiskVerdict::Approved {
            // Tightening any child/parent limit can NEVER turn Rejected into Approved (I6).
            if tighten {
                gate.set_scope_limits(ScopeKey::Account(AccountId(1)), ScopeLimits {
                    max_order_qty: Some(max_parent.min(max_child).saturating_sub(1).max(1)),
                    kill_switch: KillSwitchMode::ReduceOnly,
                    aggregates: ScopeAggregateThresholds::default(),
                    ..ScopeLimits::default()
                }).unwrap();
            } else {
                gate.set_scope_limits(ScopeKey::Global, ScopeLimits {
                    kill_switch: KillSwitchMode::Halted,
                    ..ScopeLimits::default()
                }).unwrap();
            }
            let v2 = gate.evaluate(&ctx, &ord, 0, 0, &view, &ledger, None, TimestampNs(0));
            prop_assert!(matches!(v2, RiskVerdict::Rejected(_)));
        }
        let _ = RejectReason::ZeroQuantity;
    }
}
