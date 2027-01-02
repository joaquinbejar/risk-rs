use super::oracle::MarginRsOracle;
use super::u768::{U768, fits_decimal};
use risk_core::{
    AccountId, FeeTreatment, FillSubsetSemantics, InstrumentId, InstrumentKind, LinearMarginTier,
    MarginOracle, MarginQuery, PositionEntry, RiskError,
};

#[test]
fn u768_mul_and_div_ceil_exact() {
    let a = U768::mul_u128(1_u128 << 100, 1_u128 << 100);
    let d = U768::mul_u128(1_u128 << 90, 1_u128 << 80);
    let q = a.div_ceil_to_u128(&d).unwrap();
    assert_eq!(q, 1_u128 << 30);

    let one = U768::from_u128(1);
    let a_plus = a.checked_add(&one).unwrap();
    assert_eq!(a_plus.div_ceil_to_u128(&d).unwrap(), (1_u128 << 30) + 1);
    assert!(fits_decimal(1_000, 2));
}

#[test]
fn margin_rs_oracle_flat_tier_smoke() {
    let tiers = [LinearMarginTier {
        floor_notional: 0,
        im_bps: 1_000,
        mm_bps: 500,
    }];
    let oracle = MarginRsOracle::new(&tiers, 0, FillSubsetSemantics::WorstCaseFillSubset).unwrap();
    let pos = [PositionEntry {
        instrument_id: InstrumentId(1),
        kind: InstrumentKind::LinearFutureOrPerp,
        position_lots: 10,
        basis_quanta: 10_000,
        mark_price_ticks: 1_000,
        index_price_ticks: 1_000,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
    }];
    let res = oracle
        .evaluate_margin(&MarginQuery {
            account: AccountId(1),
            collateral_quanta: 100_000,
            fee_treatment: FeeTreatment::RestingFeesIncluded,
            positions: &pos,
            resting_orders: &[],
            candidate: None,
            ..MarginQuery::default()
        })
        .unwrap();
    assert_eq!(res.initial_margin_positions_only, 1_000);
    assert_eq!(res.maintenance_margin, 500);
    assert_eq!(res.required_with_orders, 1_000);

    // Invalid (AllOrdersFilled, RestingFeesIncluded) rejected cleanly.
    let all_oracle = MarginRsOracle::new(&tiers, 0, FillSubsetSemantics::AllOrdersFilled).unwrap();
    let err = all_oracle
        .evaluate_margin(&MarginQuery {
            account: AccountId(1),
            collateral_quanta: 100_000,
            fee_treatment: FeeTreatment::RestingFeesIncluded,
            positions: &pos,
            resting_orders: &[],
            candidate: None,
            ..MarginQuery::default()
        })
        .unwrap_err();
    assert!(matches!(err, RiskError::InvalidConfig(_)));
}
