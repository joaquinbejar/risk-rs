//! `IncrementalAccountCache` and `MarginRsOracle` agree exactly on rational rates (#268).

#![cfg(feature = "margin")]

use proptest::prelude::*;
use risk_rs::{
    AccountId, FeeTreatment, FillSubsetSemantics, IncrementalAccountCache, InstrumentId,
    InstrumentKind, Leverage, LinearTierTable, MarginOracle, MarginQuery, MarginRate,
    MarginRsOracle, NewOrderInput, PositionEntry, RationalMarginTier, RestingOrderExposure,
    RiskError, Side, ZeroFeeModel, compute_order_risk_terms,
};

const SEM: FillSubsetSemantics = FillSubsetSemantics::WorstCaseFillSubset;
const FEES: FeeTreatment = FeeTreatment::RestingFeesIncluded;

fn table(floor: u128, cash_quantum: u128) -> LinearTierTable {
    let half = MarginRate::new(1, 2).unwrap();
    let tiers = [(0, 25), (floor, 15)]
        .into_iter()
        .map(|(floor, lev)| {
            RationalMarginTier::from_max_leverage(floor, Leverage::from_integer(lev).unwrap(), half)
                .unwrap()
        })
        .collect();
    LinearTierTable::from_rational(tiers, cash_quantum).unwrap()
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

#[derive(Clone, Copy)]
struct Terms {
    inst: u64,
    side: Side,
    qty: u64,
    limit: u128,
    mark: u128,
    den: u128,
    cash_quantum: u128,
}

fn resting(t: Terms) -> RestingOrderExposure {
    let (frag, raw, res, _, _) = compute_order_risk_terms(
        InstrumentId(t.inst),
        InstrumentKind::LinearFutureOrPerp,
        t.side,
        t.qty,
        t.limit,
        t.mark,
        t.mark,
        1,
        1,
        t.den,
        t.cash_quantum,
        FEES,
        &ZeroFeeModel,
    )
    .unwrap();
    RestingOrderExposure {
        instrument_id: InstrumentId(t.inst),
        kind: InstrumentKind::LinearFutureOrPerp,
        side: t.side,
        qty_lots: t.qty,
        limit_price_ticks: t.limit,
        mark_price_ticks: t.mark,
        index_price_ticks: t.mark,
        lot_size: 1,
        contract_num: 1,
        contract_den: t.den,
        tick_size: 1,
        frag_loss_quanta: frag,
        raw_loss_quanta: raw,
        res_excluded: false,
        res_quanta: res,
    }
}

fn evaluate(
    oracle: &MarginRsOracle,
    positions: &[PositionEntry],
    resting_orders: &[RestingOrderExposure],
) -> Result<(i128, i128, i128), RiskError> {
    oracle
        .evaluate_margin(&MarginQuery {
            account: AccountId(1),
            collateral_quanta: 0,
            fee_treatment: FEES,
            positions,
            resting_orders,
            candidate: None,
            ..MarginQuery::default()
        })
        .map(|r| {
            (
                r.initial_margin_positions_only,
                r.maintenance_margin,
                r.required_with_orders,
            )
        })
}

#[test]
fn oracle_is_exact_around_the_tier_boundary() {
    let floor = 100_000_000_000_000_u128;
    let table = table(floor, 1);
    let oracle = MarginRsOracle::from_tier_table(&table, 6, SEM).unwrap();
    for notional in [
        floor - 1,
        floor,
        floor + 1,
        floor + 15,
        floor + 30,
        floor + 31,
    ] {
        let (im, mm) = table.margin_for_lots(1, notional, 1, 1, 1).unwrap();
        let got = evaluate(&oracle, &[position(1, 1, notional, 1)], &[]).unwrap();
        assert_eq!(got, (im, mm, im));
    }
}

#[test]
fn basis_point_tables_build_the_same_oracle_as_before() {
    let table = LinearTierTable::flat(1_000, 500, 5).unwrap();
    let from_table = MarginRsOracle::from_tier_table(&table, 2, SEM).unwrap();
    let previous = MarginRsOracle::new_with_quantum(&table, 2, 5, SEM).unwrap();
    assert_eq!(from_table.cash_quantum(), 5);
    let book = [position(1, 7, 1_234_567, 3)];
    assert_eq!(
        evaluate(&from_table, &book, &[]).unwrap(),
        evaluate(&previous, &book, &[]).unwrap()
    );
}

#[test]
fn the_basis_point_constructor_refuses_an_exact_table() {
    let err = MarginRsOracle::new_with_quantum(table(1_000, 1), 2, 1, SEM).unwrap_err();
    assert!(matches!(err, RiskError::MarginOracle(_)));
    assert!(MarginRsOracle::from_tier_table(&table(1_000, 1), 29, SEM).is_err());
    assert!(MarginRsOracle::from_tier_table(&table(u128::MAX, 1), 6, SEM).is_err());
}

proptest! {
    #[test]
    fn prop_cache_and_oracle_agree(
        floor in 1_u128..50_000_000,
        cash_quantum in prop_oneof![Just(1_u128), 1_u128..500],
        den in prop_oneof![Just(1_u128), 1_u128..1_000],
        marks in prop::array::uniform3(1_u128..1_000_000),
        lots in prop::array::uniform3(-500_i64..500),
        orders in prop::collection::vec(
            (0_usize..3, any::<bool>(), 1_u64..200, 1_u128..1_000_000), 1..8
        ),
    ) {
        let table = table(floor, cash_quantum);
        let oracle = MarginRsOracle::from_tier_table(&table, 6, SEM).unwrap();
        let positions: Vec<_> = (0..3)
            .map(|i| position(i as u64, lots[i], marks[i], den))
            .collect();
        let all: Vec<_> = orders.iter().map(|&(i, buy, qty, limit)| resting(Terms {
            inst: i as u64,
            side: if buy { Side::Buy } else { Side::Sell },
            qty,
            limit,
            mark: marks[i],
            den,
            cash_quantum,
        })).collect();
        let (last, book) = all.split_last().unwrap();
        let candidate = NewOrderInput {
            instrument_id: last.instrument_id,
            kind: last.kind,
            side: last.side,
            qty_lots: last.qty_lots,
            limit_price_ticks: last.limit_price_ticks,
            lot_size: 1,
            contract_num: 1,
            contract_den: den,
            mark_price_ticks: last.mark_price_ticks,
            index_price_ticks: last.index_price_ticks,
            tick_size: 1,
            is_cancel: false,
            reduce_only: false,
            trigger: false,
        };
        let mut cache = IncrementalAccountCache::new(AccountId(1), SEM, FEES, table).unwrap();
        let (_, _, required) = cache
            .evaluate_candidate(0, &positions, book, &candidate, &ZeroFeeModel, None)
            .unwrap();
        let (_, _, expected) = evaluate(&oracle, &positions, &all).unwrap();
        prop_assert_eq!(required, expected);

        // The same candidate after applying the book one order at a time.
        let mut stepped = cache.clone();
        stepped.rebuild(&positions, &[], 0);
        for ord in book {
            stepped.apply_order(ord).unwrap();
        }
        let (_, _, incremental) = stepped.evaluate_cached(0, &candidate, &ZeroFeeModel).unwrap();
        prop_assert_eq!(incremental, expected);
    }

    #[test]
    fn prop_table_and_oracle_agree_on_wide_notionals(
        mark in 1_u128..(1 << 90),
        lots in 1_i64..1_000_000,
        den in prop_oneof![Just(1_u128), Just(1_000_000_000_000_000_000_u128)],
    ) {
        let table = table(1 << 60, 1);
        let oracle = MarginRsOracle::from_tier_table(&table, 6, SEM).unwrap();
        let direct = table.margin_for_lots(i128::from(lots), mark, 1, 1, den);
        // The oracle also refuses results beyond the `Decimal` range.
        if let Ok((im, mm, _)) = evaluate(&oracle, &[position(1, lots, mark, den)], &[]) {
            prop_assert_eq!(direct.unwrap(), (im, mm));
        }
    }
}
