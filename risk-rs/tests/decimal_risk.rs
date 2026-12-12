//! Unit-typed portfolio Greeks, concentration checks, and deterministic stress
//! grid integration tests (`feature = "decimal"`).

#![cfg(feature = "decimal")]

use std::collections::BTreeMap;

use risk_rs::{
    Decimal, Delta, ExpiryBucket, Gamma, GreeksLimits, GreeksPosition, InstrumentId,
    PortfolioGreeks, RejectReason, RhoPerRatePoint, Side, StressEngine, StressPosition,
    StressScenario, ThetaPerDay, UnderlyingId, UnderlyingShock, UnitGreeks, Vanna, VegaPerVolPoint,
    VenueExposure, VenueExposureLimits, VenueId, Volga, check_days_to_liquidate,
    check_oi_concentration, check_venue_exposure,
};

#[test]
fn portfolio_greeks_aggregation_limits_and_reducing_exemption() {
    let ug = UnitGreeks {
        delta: Delta(Decimal::new(5, 1)),          // 0.50
        gamma: Gamma(Decimal::new(2, 2)),          // 0.02
        vega: VegaPerVolPoint(Decimal::new(4, 1)), // 0.40 per vol pt
        theta: ThetaPerDay(Decimal::new(-1, 1)),
        rho: RhoPerRatePoint(Decimal::new(1, 1)),
        vanna: Vanna(Decimal::ZERO),
        volga: Volga(Decimal::ZERO),
    };
    let pos = [GreeksPosition {
        instrument_id: InstrumentId(1),
        underlying_id: UnderlyingId(10),
        bucket: ExpiryBucket::ZeroToOneDay,
        contracts: Decimal::from(200),
        multiplier: Decimal::ONE,
        underlying_price: Decimal::from(100),
        beta: Decimal::ONE,
        unit_greeks: ug,
    }];
    let agg = PortfolioGreeks::from_positions(&pos).unwrap();
    assert_eq!(agg.totals.net_delta, Decimal::from(100));
    assert_eq!(agg.totals.dollar_delta, Decimal::from(10_000));
    // 1% dollar gamma = 0.5 * (200 * 0.02) * (1.0)^2 = 2.0
    assert_eq!(agg.totals.one_pct_dollar_gamma, Decimal::from(2));
    assert_eq!(agg.totals.vega, Decimal::from(80));

    // Current net_delta = 100, limit = 80 (already breached).
    let mut bucket_limits = BTreeMap::new();
    bucket_limits.insert(ExpiryBucket::ZeroToOneDay, (Some(Decimal::from(10)), None));
    let limits = GreeksLimits {
        max_abs_delta: Some(Decimal::from(80)),
        bucket_limits,
        ..GreeksLimits::default()
    };

    // Increasing buy must fail.
    assert_eq!(
        agg.evaluate_with_greeks(
            &limits,
            UnderlyingId(10),
            ExpiryBucket::ZeroToOneDay,
            Side::Buy,
            Decimal::from(10),
            Decimal::ONE,
            Decimal::from(100),
            Decimal::ONE,
            &ug,
        )
        .unwrap_err(),
        RejectReason::GreeksLimitExceeded
    );

    // Strictly delta+gamma reducing sell is permitted even when portfolio currently breaches 80!
    agg.evaluate_with_greeks(
        &limits,
        UnderlyingId(10),
        ExpiryBucket::ZeroToOneDay,
        Side::Sell,
        Decimal::from(10),
        Decimal::ONE,
        Decimal::from(100),
        Decimal::ONE,
        &ug,
    )
    .unwrap();
}

#[test]
fn concentration_dtl_venue_and_stress_full_reval_plus_taylor() {
    check_oi_concentration(
        Decimal::from(200),
        Decimal::from(1_000),
        Decimal::new(25, 2),
    )
    .unwrap();
    assert_eq!(
        check_oi_concentration(
            Decimal::from(251),
            Decimal::from(1_000),
            Decimal::new(25, 2)
        )
        .unwrap_err(),
        RejectReason::ConcentrationLimitExceeded
    );

    check_days_to_liquidate(
        Decimal::from(100),
        Decimal::from(1_000),
        Decimal::new(10, 2),
        Decimal::from(1),
    )
    .unwrap();
    assert_eq!(
        check_days_to_liquidate(
            Decimal::from(101),
            Decimal::from(1_000),
            Decimal::new(10, 2),
            Decimal::from(1),
        )
        .unwrap_err(),
        RejectReason::ConcentrationLimitExceeded
    );

    let v_ok = VenueExposure {
        venue: VenueId(1),
        net_equity: Decimal::from(5_000),
        margin_posted: Decimal::from(2_000),
        gross_notional: Decimal::from(20_000),
    };
    check_venue_exposure(
        &v_ok,
        &VenueExposureLimits {
            max_net_equity: Some(Decimal::from(5_000)),
            max_margin_posted: Some(Decimal::from(3_000)),
            max_gross_notional: Some(Decimal::from(25_000)),
        },
    )
    .unwrap();

    // Stress scenario combining exact full repricing on option (inst 2) and 2nd-order Taylor on perp (inst 1).
    let mut shocks = BTreeMap::new();
    shocks.insert(
        UnderlyingId(1),
        UnderlyingShock {
            spot_return: Decimal::new(-10, 2), // -10%
            vol_point_shift: Decimal::from(5), // +5 vol pts
        },
    );
    let mut repriced = BTreeMap::new();
    repriced.insert(InstrumentId(2), Decimal::from(12)); // Long call gains from 5 -> 12 under vol jump

    let engine = StressEngine::new(vec![StressScenario {
        scenario_id: 1,
        underlying_shocks: shocks,
        full_repriced_values: repriced,
    }]);

    let positions = [
        StressPosition {
            instrument_id: InstrumentId(1),
            underlying_id: UnderlyingId(1),
            contracts: Decimal::from(10),
            multiplier: Decimal::ONE,
            current_value: Decimal::from(100),
            spot_price: Decimal::from(100),
            unit_greeks: UnitGreeks {
                delta: Delta(Decimal::ONE),
                ..UnitGreeks::default()
            },
        }, // -10 * 10 = -100 PnL
        StressPosition {
            instrument_id: InstrumentId(2),
            underlying_id: UnderlyingId(1),
            contracts: Decimal::from(5),
            multiplier: Decimal::ONE,
            current_value: Decimal::from(5),
            spot_price: Decimal::from(100),
            unit_greeks: UnitGreeks::default(),
        }, // +5 * (12 - 5) = +35 PnL -> net scenario PnL = -65 (loss = 65)
    ];

    let report = engine.evaluate(&positions).unwrap();
    assert_eq!(report.worst_scenario_id, Some(1));
    assert_eq!(report.worst_case_loss, Decimal::from(65));
    assert_eq!(
        engine
            .check_stress_budget(&positions, Decimal::from(60))
            .unwrap_err(),
        RejectReason::StressBudgetExceeded
    );
}
