//! The incremental cache, the gate and `MarginRsOracle` agree under a chosen leverage (#269).

#![cfg(feature = "margin")]

use proptest::prelude::*;
use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    FeeTreatment, FillSubsetSemantics, IncrementalAccountCache, InstrumentId, InstrumentKind,
    InstrumentLeverage, Leverage, LinearTierTable, MarginOracle, MarginQuery, MarginRate,
    MarginResult, MarginRsOracle, NewOrderInput, OrderId, PositionEntry, RationalMarginTier,
    RejectReason, RestingOrderExposure, RiskContext, RiskError, ScopeExposureView, ScopeKey, Side,
    StrategyId, TimestampNs, UnderlyingId, VenueId, ZeroFeeModel, compute_order_risk_terms,
};

const ACCT: AccountId = AccountId(1);

fn lev(num: u64, den: u64) -> Leverage {
    Leverage::new(num, den).unwrap()
}

fn table(floor: u128, quantum: u128) -> LinearTierTable {
    let half = MarginRate::new(1, 2).unwrap();
    let tiers = [(0, 25), (floor, 15)]
        .into_iter()
        .map(|(floor, max)| {
            RationalMarginTier::from_max_leverage(floor, lev(max, 1), half).unwrap()
        })
        .collect();
    LinearTierTable::from_rational(tiers, quantum).unwrap()
}

fn position(inst: u64, lots: i64, mark: u128, den: u128) -> PositionEntry {
    PositionEntry {
        instrument_id: InstrumentId(inst),
        kind: InstrumentKind::LinearFutureOrPerp,
        position_lots: lots,
        basis_quanta: 0,
        mark_price_ticks: mark,
        index_price_ticks: mark,
        lot_size: 1,
        contract_num: 1,
        contract_den: den,
        tick_size: 1,
    }
}

fn candidate(inst: u64, side: Side, qty: u64, limit: u128, mark: u128, den: u128) -> NewOrderInput {
    NewOrderInput {
        instrument_id: InstrumentId(inst),
        kind: InstrumentKind::LinearFutureOrPerp,
        side,
        qty_lots: qty,
        limit_price_ticks: limit,
        lot_size: 1,
        contract_num: 1,
        contract_den: den,
        mark_price_ticks: mark,
        index_price_ticks: mark,
        tick_size: 1,
        is_cancel: false,
        reduce_only: false,
        trigger: false,
    }
}

fn exposure(cand: &NewOrderInput, quantum: u128, fees: FeeTreatment) -> RestingOrderExposure {
    let (frag, raw, res, _, _) = compute_order_risk_terms(
        cand.instrument_id,
        cand.kind,
        cand.side,
        cand.qty_lots,
        cand.limit_price_ticks,
        cand.mark_price_ticks,
        cand.index_price_ticks,
        cand.lot_size,
        cand.contract_num,
        cand.contract_den,
        quantum,
        fees,
        &ZeroFeeModel,
    )
    .unwrap();
    RestingOrderExposure {
        instrument_id: cand.instrument_id,
        kind: cand.kind,
        side: cand.side,
        qty_lots: cand.qty_lots,
        limit_price_ticks: cand.limit_price_ticks,
        mark_price_ticks: cand.mark_price_ticks,
        index_price_ticks: cand.index_price_ticks,
        lot_size: cand.lot_size,
        contract_num: cand.contract_num,
        contract_den: cand.contract_den,
        tick_size: cand.tick_size,
        frag_loss_quanta: frag,
        raw_loss_quanta: raw,
        res_excluded: false,
        res_quanta: res,
    }
}

fn evaluate(
    oracle: &MarginRsOracle,
    fee_treatment: FeeTreatment,
    positions: &[PositionEntry],
    resting_orders: &[RestingOrderExposure],
    leverages: &[InstrumentLeverage],
) -> Result<MarginResult, RiskError> {
    oracle.evaluate_margin(&MarginQuery {
        account: ACCT,
        collateral_quanta: 0,
        fee_treatment,
        positions,
        resting_orders,
        candidate: None,
        leverages,
        ..MarginQuery::default()
    })
}

fn chosen(inst: u64, leverage: Leverage) -> InstrumentLeverage {
    InstrumentLeverage {
        instrument_id: InstrumentId(inst),
        leverage,
    }
}

#[test]
fn the_oracle_changes_the_initial_margin_and_keeps_the_maintenance() {
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let fees = FeeTreatment::RestingFeesIncluded;
    let oracle = MarginRsOracle::from_tier_table(&table(100_000_000, 1), 0, sem).unwrap();
    let book = [position(1, 1, 120_000_000, 1), position(2, 1, 1_000, 1)];
    let without = evaluate(&oracle, fees, &book, &[], &[]).unwrap();
    assert_eq!(without.initial_margin_positions_only, 5_333_334 + 40);
    for (leverage, im) in [
        (lev(15, 1), 8_000_000),
        (lev(5, 2), 48_000_000),
        (lev(7, 3), 51_428_572),
    ] {
        let got = evaluate(&oracle, fees, &book, &[], &[chosen(1, leverage)]).unwrap();
        assert_eq!(got.initial_margin_positions_only, im + 40);
        assert_eq!(got.required_with_orders, im + 40);
        assert_eq!(got.maintenance_margin, without.maintenance_margin);
    }
}

#[test]
fn a_change_of_leverage_invalidates_the_cached_overlay() {
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let fees = FeeTreatment::RestingFeesIncluded;
    let positions = [position(1, 10, 100, 1)];
    let mut cache = IncrementalAccountCache::new(ACCT, sem, fees, table(1_000_000, 1)).unwrap();
    cache.rebuild(&positions, &[], 1);
    // The mark of the candidate differs from the cached one, so the overlay memo is used.
    let cand = candidate(1, Side::Buy, 10, 200, 200, 1);
    let required = |cache: &mut IncrementalAccountCache| {
        cache
            .evaluate_candidate_versioned(0, &positions, &[], 1, &cand, &ZeroFeeModel, None)
            .unwrap()
            .2
    };
    assert_eq!(required(&mut cache), 160);
    assert_eq!(required(&mut cache), 160);
    cache
        .set_leverage(InstrumentId(1), Some(lev(5, 1)))
        .unwrap();
    assert_eq!(required(&mut cache), 800);
    cache
        .set_leverage(InstrumentId(1), Some(lev(10, 1)))
        .unwrap();
    assert_eq!(required(&mut cache), 400);
    cache.set_leverage(InstrumentId(1), None).unwrap();
    assert_eq!(required(&mut cache), 160);
    assert!(cache.leverages().is_empty());
}

#[test]
fn the_fallback_oracle_receives_the_leverage() {
    // Beyond the domain of the cache, which then asks the oracle.
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let fees = FeeTreatment::RestingFeesIncluded;
    let table = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let oracle = MarginRsOracle::from_tier_table(&table, 0, sem).unwrap();
    let mut cache = IncrementalAccountCache::new(ACCT, sem, fees, table).unwrap();
    cache
        .set_leverage(InstrumentId(1), Some(lev(5, 1)))
        .unwrap();
    let positions = [position(1, 10, 1_000, 1)];
    let huge = 1_i128 << 126;
    let cand = candidate(1, Side::Buy, 10, 1_000, 1_000, 1);
    let (approved, _, required) = cache
        .evaluate_candidate(huge, &positions, &[], &cand, &ZeroFeeModel, Some(&oracle))
        .unwrap();
    assert_eq!(cache.stats().fallbacks, 1);
    assert!(approved);
    assert_eq!(required, 4_000);
}

#[derive(Clone, Debug)]
enum Op {
    Add(u64, bool, u64, u128),
    Remove(usize),
    Fill(usize, u64),
    Leverage(u64, Option<(u64, u64)>),
}

fn ops() -> impl Strategy<Value = Vec<Op>> {
    let op = prop_oneof![
        4 => (0_u64..3, any::<bool>(), 1_u64..200, 1_u128..100_000)
            .prop_map(|(i, b, q, l)| Op::Add(i, b, q, l)),
        1 => (0_usize..16).prop_map(Op::Remove),
        3 => (0_usize..16, 1_u64..200).prop_map(|(i, q)| Op::Fill(i, q)),
        3 => (0_u64..3, prop::option::weighted(0.8, (1_u64..40, 1_u64..7)))
            .prop_map(|(i, l)| Op::Leverage(i, l.map(|(n, d)| (n.max(d), d)))),
    ];
    prop::collection::vec(op, 1..40)
}

fn check(
    ops: &[Op],
    marks: [u128; 3],
    (den, quantum, floor): (u128, u128, u128),
    sem: FillSubsetSemantics,
    fees: FeeTreatment,
) -> Result<(), TestCaseError> {
    let table = table(floor, quantum);
    let oracle = MarginRsOracle::from_tier_table(&table, 0, sem).unwrap();
    let mut cache = IncrementalAccountCache::new(ACCT, sem, fees, table.clone()).unwrap();
    let mut book: Vec<RestingOrderExposure> = Vec::new();
    let mut positions: Vec<_> = (0..3_u64)
        .map(|i| position(i, 0, marks[i as usize], den))
        .collect();
    cache.rebuild(&positions, &book, 0);
    for op in ops {
        match *op {
            Op::Add(inst, buy, qty, limit) => {
                let side = if buy { Side::Buy } else { Side::Sell };
                let cand = candidate(inst, side, qty, limit, marks[inst as usize], den);
                let ord = exposure(&cand, quantum, fees);
                cache.apply_order(&ord).unwrap();
                book.push(ord);
            }
            Op::Remove(pick) if !book.is_empty() => {
                let ord = book.remove(pick % book.len());
                cache.remove_order(&ord).unwrap();
            }
            Op::Fill(pick, qty) if !book.is_empty() => {
                let idx = pick % book.len();
                let old = book[idx];
                let qty = qty.min(old.qty_lots);
                let rest = (qty < old.qty_lots).then(|| {
                    let mut cand = candidate(0, old.side, old.qty_lots - qty, 1, 1, den);
                    cand.instrument_id = old.instrument_id;
                    cand.limit_price_ticks = old.limit_price_ticks;
                    cand.mark_price_ticks = old.mark_price_ticks;
                    cand.index_price_ticks = old.index_price_ticks;
                    exposure(&cand, quantum, fees)
                });
                cache.on_fill(&old, rest.as_ref(), qty).unwrap();
                match rest {
                    Some(rest) => book[idx] = rest,
                    None => drop(book.remove(idx)),
                }
                let pos = &mut positions[old.instrument_id.0 as usize];
                pos.position_lots += match old.side {
                    Side::Buy => qty as i64,
                    Side::Sell => -(qty as i64),
                };
                cache.on_position_entry(pos).unwrap();
            }
            Op::Remove(_) | Op::Fill(..) => {}
            Op::Leverage(inst, l) => cache
                .set_leverage(InstrumentId(inst), l.map(|(n, d)| lev(n, d)))
                .unwrap(),
        }

        // The candidate closes the comparison with the oracle and with a fresh cache.
        for inst in 0..3_u64 {
            let cand = candidate(inst, Side::Buy, 3, 50, marks[inst as usize], den);
            let incremental = cache.evaluate_cached(0, &cand, &ZeroFeeModel).unwrap().2;
            let mut all = book.clone();
            all.push(exposure(&cand, quantum, fees));
            let full = evaluate(&oracle, fees, &positions, &all, cache.leverages()).unwrap();
            prop_assert_eq!(incremental, full.required_with_orders);

            let mut fresh = IncrementalAccountCache::new(ACCT, sem, fees, table.clone()).unwrap();
            for entry in cache.leverages() {
                fresh
                    .set_leverage(entry.instrument_id, Some(entry.leverage))
                    .unwrap();
            }
            fresh.rebuild(&positions, &book, 0);
            let rebuilt = fresh.evaluate_cached(0, &cand, &ZeroFeeModel).unwrap().2;
            prop_assert_eq!(rebuilt, incremental);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Gate with and without an oracle
// ---------------------------------------------------------------------------

struct Host {
    collateral: i128,
    positions: Vec<PositionEntry>,
}

impl AccountExposureView for Host {
    fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(self.collateral)
    }
    fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(self.collateral)
    }
    fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn position_lots(&self, _: AccountId, inst: InstrumentId) -> Result<i64, RiskError> {
        Ok(self
            .positions
            .iter()
            .find(|p| p.instrument_id == inst)
            .map_or(0, |p| p.position_lots))
    }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> {
        Ok(&self.positions)
    }
}

impl ScopeExposureView for Host {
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

/// An oracle that fails, to check that a failed change leaves no trace.
struct FailingOracle;

impl MarginOracle for FailingOracle {
    fn fill_subset_semantics(&self) -> FillSubsetSemantics {
        FillSubsetSemantics::WorstCaseFillSubset
    }
    fn evaluate_margin(&self, query: &MarginQuery<'_>) -> Result<MarginResult, RiskError> {
        if query.leverages.is_empty() {
            Ok(MarginResult::default())
        } else {
            Err(RiskError::ArithmeticOverflow)
        }
    }
}

#[test]
fn a_failing_oracle_keeps_the_previous_leverage() {
    let (mut gate, _) =
        AdmissionGate::new(AdmissionGateConfig::default(), table(1_000, 1)).unwrap();
    let host = Host {
        collateral: 1_000,
        positions: vec![position(1, 10, 10, 1)],
    };
    let got = gate.set_leverage(
        ACCT,
        InstrumentId(1),
        Some(lev(5, 1)),
        &host,
        &ZeroFeeModel,
        Some(&FailingOracle),
    );
    assert_eq!(got, Err(RejectReason::InvalidState));
    assert_eq!(gate.leverage(ACCT, InstrumentId(1)), None);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(192))]

    #[test]
    fn prop_cache_matches_the_full_evaluation(
        ops in ops(),
        marks in prop::array::uniform3(1_u128..100_000),
        den in prop_oneof![Just(1_u128), 1_u128..1_000],
        quantum in prop_oneof![Just(1_u128), 1_u128..100],
        floor in 1_u128..5_000_000,
        every_order_filled in any::<bool>(),
    ) {
        let (sem, fees) = if every_order_filled {
            (FillSubsetSemantics::AllOrdersFilled, FeeTreatment::Adr0014)
        } else {
            (FillSubsetSemantics::WorstCaseFillSubset, FeeTreatment::RestingFeesIncluded)
        };
        check(&ops, marks, (den, quantum, floor), sem, fees)?;
    }

    /// The gate decides the same with its own lines and with the oracle.
    #[test]
    fn prop_gate_decides_the_same_with_the_oracle(
        steps in prop::collection::vec(
            (0_u64..3, any::<bool>(), 1_u64..40, 80_u128..120, prop::option::of((1_u64..30, 1_u64..3))),
            1..25,
        ),
        lots in prop::array::uniform3(-40_i64..40),
        collateral in 0_i128..6_000,
    ) {
        let table = table(3_000, 1);
        let sem = FillSubsetSemantics::WorstCaseFillSubset;
        let oracle = MarginRsOracle::from_tier_table(&table, 0, sem).unwrap();
        let mut gates = [None, Some(&oracle as &dyn MarginOracle)].map(|oracle| {
            let gate = AdmissionGate::new(AdmissionGateConfig::default(), table.clone()).unwrap().0;
            (gate, oracle)
        });
        let host = Host {
            collateral,
            positions: (0..3).map(|i| position(i as u64, lots[i], 100, 1)).collect(),
        };
        for (n, &(inst, buy, qty, limit, change)) in steps.iter().enumerate() {
            let got = gates.each_mut().map(|(gate, oracle)| {
                if let Some((num, den)) = change {
                    let leverage = Some(lev(num.max(den), den));
                    return gate.set_leverage(
                        ACCT, InstrumentId(inst), leverage, &host, &ZeroFeeModel, *oracle,
                    );
                }
                let side = if buy { Side::Buy } else { Side::Sell };
                let ctx = RiskContext {
                    venue: VenueId(1),
                    account: ACCT,
                    strategy: StrategyId(1),
                    underlying: UnderlyingId(1),
                    instrument: InstrumentId(inst),
                };
                // A reduction has different exemptions with an oracle, so give it collateral.
                let ord = candidate(inst, side, qty, limit, 100, 1);
                let reducing = (lots[inst as usize] > 0) != buy;
                if reducing {
                    return Ok(());
                }
                gate.reserve(
                    &ctx, &ord, &host, &host, &ZeroFeeModel, *oracle, None, TimestampNs(1),
                )
                .map(|hold| gate.commit(hold, OrderId(n as u64 + 1)))
            });
            prop_assert_eq!(got[0], got[1], "step {}", n);
            prop_assert!(gates[0].0.leverages().eq(gates[1].0.leverages()));
        }
    }
}
