//! Example 5: Unit-typed PortfolioGreeks, StressEngine, concentration checks, and MarginRsOracle.

use std::collections::BTreeMap;

use risk_rs::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let ug = UnitGreeks {
        delta: Delta(Decimal::new(5, 1)),
        gamma: Gamma(Decimal::new(2, 2)),
        vega: VegaPerVolPoint(Decimal::new(15, 2)),
        theta: ThetaPerDay(Decimal::new(-5, 2)),
        rho: RhoPerRatePoint(Decimal::new(1, 2)),
        vanna: Vanna(Decimal::ZERO),
        volga: Volga(Decimal::ZERO),
    };
    let pos = GreeksPosition {
        instrument_id: InstrumentId(1),
        underlying_id: UnderlyingId(10),
        bucket: ExpiryBucket::SevenToThirtyDays,
        contracts: Decimal::new(10, 0),
        multiplier: Decimal::ONE,
        underlying_price: Decimal::new(100, 0),
        beta: Decimal::ONE,
        unit_greeks: ug,
    };
    let pg = PortfolioGreeks::from_positions(&[pos])?;
    let limits = GreeksLimits {
        max_abs_delta: Some(Decimal::new(20, 0)),
        max_abs_dollar_delta: Some(Decimal::new(2_000, 0)),
        ..GreeksLimits::default()
    };
    pg.evaluate_with_greeks(
        &limits,
        UnderlyingId(10),
        ExpiryBucket::SevenToThirtyDays,
        Side::Buy,
        Decimal::new(5, 0),
        Decimal::ONE,
        Decimal::new(100, 0),
        Decimal::ONE,
        &ug,
    )
    .map_err(|r| format!("greeks check failed: {r:?}"))?;

    check_oi_concentration(
        Decimal::new(50, 0),
        Decimal::new(1_000, 0),
        Decimal::new(1, 1),
    )
    .map_err(|r| format!("OI concentration failed: {r:?}"))?;
    check_days_to_liquidate(
        Decimal::new(50, 0),
        Decimal::new(500, 0),
        Decimal::new(2, 1),
        Decimal::ONE,
    )
    .map_err(|r| format!("DTL failed: {r:?}"))?;

    // StressEngine evaluation
    let mut shocks = BTreeMap::new();
    shocks.insert(
        UnderlyingId(10),
        UnderlyingShock {
            spot_return: Decimal::new(-15, 2),
            vol_point_shift: Decimal::new(5, 0),
        },
    );
    let stress_engine = StressEngine::new(vec![StressScenario {
        scenario_id: 1,
        underlying_shocks: shocks,
        full_repriced_values: BTreeMap::new(),
    }]);
    let stress_pos = StressPosition {
        instrument_id: InstrumentId(1),
        underlying_id: UnderlyingId(10),
        contracts: Decimal::new(10, 0),
        multiplier: Decimal::ONE,
        current_value: Decimal::new(10, 0),
        spot_price: Decimal::new(100, 0),
        unit_greeks: ug,
    };
    let report = stress_engine
        .check_stress_budget(&[stress_pos], Decimal::new(500, 0))
        .map_err(|r| format!("stress check failed: {r:?}"))?;

    // MarginRsOracle differential margin evaluation
    let tiers = [LinearMarginTier {
        floor_notional: 0,
        im_bps: 1_000,
        mm_bps: 500,
    }];
    let oracle = MarginRsOracle::new(&tiers, 2, FillSubsetSemantics::WorstCaseFillSubset)?;
    let mr = oracle.evaluate_margin(&MarginQuery {
        account: AccountId(1),
        collateral_quanta: 100_000,
        fee_treatment: FeeTreatment::RestingFeesIncluded,
        positions: &[PositionEntry {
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
        }],
        resting_orders: &[],
        candidate: None,
        ..MarginQuery::default()
    })?;
    assert!(mr.initial_margin_positions_only > 0);

    println!(
        "portfolio_greeks_stress_and_margin: ok (worst_loss={}, oracle_im={})",
        report.worst_case_loss, mr.initial_margin_positions_only
    );
    Ok(())
}
