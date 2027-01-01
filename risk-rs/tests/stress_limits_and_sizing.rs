//! Strict stress mode, joint shock grids, per-underlying Greeks limits, the risk-reducing stress
//! budget exemption, and the quantity sizer (`feature = "decimal"`).

#![cfg(feature = "decimal")]

use std::cell::Cell;
use std::collections::BTreeMap;

use risk_rs::{
    Decimal, Delta, ExpiryBucket, Gamma, GreeksLimits, GreeksPosition, InstrumentId,
    MissingStressInput, PerUnderlyingGreeksLimits, PortfolioGreeks, QuantityGrid, RejectReason,
    RiskError, Side, SizingBinding, SizingBudget, StressEngine, StressMode, StressPosition,
    StressScenario, UnderlyingGreeksLimits, UnderlyingId, UnderlyingShock, UnitGreeks, Vanna,
    VegaPerVolPoint, largest_tradable_quantity,
};

fn d(v: i64) -> Decimal {
    Decimal::from(v)
}

fn scenario(id: u64, shocks: &[(u64, i64)], values: &[(u64, i64)]) -> StressScenario {
    StressScenario {
        scenario_id: id,
        underlying_shocks: shocks
            .iter()
            .map(|&(u, pct)| {
                (
                    UnderlyingId(u),
                    UnderlyingShock {
                        spot_return: Decimal::new(pct, 2),
                        vol_point_shift: Decimal::ZERO,
                    },
                )
            })
            .collect(),
        full_repriced_values: values
            .iter()
            .map(|&(i, v)| (InstrumentId(i), d(v)))
            .collect(),
    }
}

/// Delta-one position on a spot of 100, so a 10% move is worth 10 per contract.
fn linear(contracts: i64) -> StressPosition {
    StressPosition {
        instrument_id: InstrumentId(1),
        underlying_id: UnderlyingId(1),
        contracts: d(contracts),
        multiplier: Decimal::ONE,
        current_value: d(100),
        spot_price: d(100),
        unit_greeks: UnitGreeks {
            delta: Delta(Decimal::ONE),
            ..UnitGreeks::default()
        },
    }
}

#[test]
fn strict_mode_rejects_missing_inputs_and_default_is_unchanged() {
    let pos = [linear(1)];
    let no_input = vec![scenario(7, &[], &[])];
    let permissive = StressEngine::new(no_input.clone());
    assert_eq!(permissive.mode(), StressMode::Permissive);
    assert_eq!(
        permissive.evaluate(&pos).unwrap().worst_case_loss,
        Decimal::ZERO
    );
    assert!(permissive.missing_inputs(&pos).is_empty());

    let shock = MissingStressInput::Shock {
        scenario_id: 7,
        underlying_id: UnderlyingId(1),
    };
    let value = MissingStressInput::RepricedValue {
        scenario_id: 7,
        instrument_id: InstrumentId(1),
    };
    let only_shock = vec![scenario(7, &[(1, -10)], &[])];
    let only_value = vec![scenario(7, &[], &[(1, 80)])];
    let both = vec![scenario(7, &[(1, -10)], &[(1, 80)])];
    for (mode, scenarios, missing) in [
        (StressMode::RequireShocks, &no_input, vec![shock]),
        (StressMode::RequireShocks, &only_shock, vec![]),
        (StressMode::RequireShocks, &only_value, vec![]),
        (StressMode::Strict, &no_input, vec![shock, value]),
        (StressMode::Strict, &only_shock, vec![value]),
        (StressMode::Strict, &only_value, vec![shock]),
        (StressMode::Strict, &both, vec![]),
    ] {
        let engine = StressEngine::new(scenarios.clone()).with_mode(mode);
        // The same position twice is reported once.
        assert_eq!(engine.missing_inputs(&[pos[0], pos[0]]), missing);
        let result = engine.evaluate(&pos);
        if missing.is_empty() {
            assert_eq!(
                result,
                StressEngine::new(scenarios.clone()).evaluate(&pos),
                "{mode:?}"
            );
        } else {
            assert!(matches!(result, Err(RiskError::InvalidInput(_))));
            assert_eq!(
                engine.check_stress_budget(&pos, d(1_000)).unwrap_err(),
                RejectReason::InvalidState
            );
        }
    }
}

#[test]
fn joint_grid_shocks_spot_and_vol_together() {
    let grid = StressScenario::joint_spot_vol_grid(
        10,
        &[UnderlyingId(1), UnderlyingId(2)],
        &[Decimal::new(-10, 2), Decimal::new(10, 2)],
        &[d(0), d(5)],
    )
    .unwrap();
    let ids: Vec<u64> = grid.iter().map(|s| s.scenario_id).collect();
    assert_eq!(ids, [10, 11, 12, 13]);
    assert_eq!(grid[1].underlying_shocks.len(), 2);

    let mut pos = linear(1);
    pos.unit_greeks.vega = VegaPerVolPoint(d(-1));
    pos.unit_greeks.vanna = Vanna(Decimal::new(1, 1));
    let report = StressEngine::new(grid).evaluate(&[pos]).unwrap();
    // -10 (delta) - 5 (vega) + 0.1 * -10 * 5 (vanna) = -20.
    assert_eq!(report.worst_scenario_id, Some(11));
    assert_eq!(report.worst_case_loss, d(20));

    let u = [UnderlyingId(1)];
    let zero = [Decimal::ZERO];
    assert!(StressScenario::joint_spot_vol_grid(1, &[], &zero, &zero).is_err());
    assert!(StressScenario::joint_spot_vol_grid(1, &u, &[d(-2)], &zero).is_err());
    assert_eq!(
        StressScenario::joint_spot_vol_grid(u64::MAX, &u, &zero, &zero)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        StressScenario::joint_spot_vol_grid(u64::MAX, &u, &zero, &[d(0), d(1)]).unwrap_err(),
        RiskError::ArithmeticOverflow
    );
}

#[test]
fn stress_budget_exemption_needs_a_strictly_lower_worst_loss() {
    let engine = StressEngine::new(vec![
        scenario(1, &[(1, -10)], &[]),
        scenario(2, &[(1, 10)], &[]),
    ]);
    let check = |before: i64, after: i64| {
        engine.check_stress_budget_allowing_reduction(&[linear(before)], &[linear(after)], d(50))
    };
    // Within budget: no exemption used, even if risk grows.
    let within = check(1, 5).unwrap();
    assert_eq!(within.reduced_from, None);
    // 100 -> 80 stays over the budget of 50 but reduces risk.
    let reducing = check(10, 8).unwrap();
    assert_eq!(reducing.reduced_from, Some(d(100)));
    assert_eq!(reducing.report.worst_case_loss, d(80));
    // Equal risk (flip), higher risk, and the plain check are all rejected.
    for (before, after) in [(10, -10), (10, 11)] {
        assert_eq!(
            check(before, after).unwrap_err(),
            RejectReason::StressBudgetExceeded
        );
    }
    assert_eq!(
        engine.check_stress_budget(&[linear(8)], d(50)).unwrap_err(),
        RejectReason::StressBudgetExceeded
    );
    assert_eq!(
        StressEngine::default()
            .check_stress_budget_allowing_reduction(&[], &[], d(50))
            .unwrap_err(),
        RejectReason::InvalidState
    );
}

fn greeks(gamma: i64, vega: i64) -> UnitGreeks {
    UnitGreeks {
        gamma: Gamma(d(gamma)),
        vega: VegaPerVolPoint(d(vega)),
        ..UnitGreeks::default()
    }
}

fn position(underlying: u64, bucket: ExpiryBucket, contracts: i64) -> GreeksPosition {
    GreeksPosition {
        instrument_id: InstrumentId(underlying),
        underlying_id: UnderlyingId(underlying),
        bucket,
        contracts: d(contracts),
        multiplier: Decimal::ONE,
        underlying_price: d(100),
        beta: Decimal::ONE,
        unit_greeks: greeks(1, 2),
    }
}

#[test]
fn per_underlying_limits_cap_short_gamma_and_vega_separately() {
    // Underlying 1 is short 6 net across two expiries; underlying 2 is long 20.
    let book = PortfolioGreeks::from_positions(&[
        position(1, ExpiryBucket::ZeroToOneDay, -10),
        position(1, ExpiryBucket::OverNinetyDays, 4),
        position(2, ExpiryBucket::ZeroToOneDay, 20),
    ])
    .unwrap();
    assert_eq!(
        book.underlying_totals(UnderlyingId(1)).unwrap().net_gamma,
        d(-6)
    );
    assert_eq!(
        book.underlying_totals(UnderlyingId(3)).unwrap().net_gamma,
        Decimal::ZERO
    );

    let check = |limits: UnderlyingGreeksLimits, underlying: u64, side, qty: i64| {
        let per_underlying = PerUnderlyingGreeksLimits {
            default_limits: None,
            by_underlying: BTreeMap::from([(UnderlyingId(1), limits)]),
        };
        book.evaluate_with_underlying_limits(
            &GreeksLimits::default(),
            &per_underlying,
            UnderlyingId(underlying),
            ExpiryBucket::ZeroToOneDay,
            side,
            d(qty),
            Decimal::ONE,
            d(100),
            Decimal::ONE,
            &greeks(1, 2),
        )
    };
    let rejected = Err(RejectReason::GreeksLimitExceeded);

    let short_gamma = UnderlyingGreeksLimits {
        max_short_gamma: Some(d(8)),
        ..UnderlyingGreeksLimits::default()
    };
    assert_eq!(check(short_gamma, 1, Side::Sell, 2), Ok(()));
    assert_eq!(check(short_gamma, 1, Side::Sell, 3), rejected);
    // Long gamma is not limited by the short limit, nor is another underlying.
    assert_eq!(check(short_gamma, 1, Side::Buy, 500), Ok(()));
    assert_eq!(check(short_gamma, 2, Side::Sell, 500), Ok(()));

    let short_vega = UnderlyingGreeksLimits {
        max_short_vega: Some(d(13)),
        ..UnderlyingGreeksLimits::default()
    };
    assert_eq!(check(short_vega, 1, Side::Sell, 1), rejected);
    assert_eq!(check(short_vega, 1, Side::Buy, 500), Ok(()));

    // Already over the limit: only orders that shrink the short are accepted.
    let breached = UnderlyingGreeksLimits {
        max_short_gamma: Some(d(2)),
        ..UnderlyingGreeksLimits::default()
    };
    assert_eq!(check(breached, 1, Side::Buy, 1), Ok(()));
    assert_eq!(check(breached, 1, Side::Sell, 1), rejected);

    // The absolute limit also binds on the long side.
    let absolute = UnderlyingGreeksLimits {
        max_abs_gamma: Some(d(8)),
        ..UnderlyingGreeksLimits::default()
    };
    assert_eq!(check(absolute, 1, Side::Buy, 15), rejected);
}

#[test]
fn per_underlying_default_applies_and_portfolio_limits_still_hold() {
    let tight = UnderlyingGreeksLimits {
        max_short_gamma: Some(d(1)),
        ..UnderlyingGreeksLimits::default()
    };
    let per_underlying = PerUnderlyingGreeksLimits {
        default_limits: Some(tight),
        by_underlying: BTreeMap::from([(UnderlyingId(1), UnderlyingGreeksLimits::default())]),
    };
    let sell = |limits: &GreeksLimits, underlying: u64| {
        PortfolioGreeks::default().evaluate_with_underlying_limits(
            limits,
            &per_underlying,
            UnderlyingId(underlying),
            ExpiryBucket::ZeroToOneDay,
            Side::Sell,
            d(2),
            Decimal::ONE,
            d(100),
            Decimal::ONE,
            &greeks(1, 0),
        )
    };
    let none = GreeksLimits::default();
    assert_eq!(sell(&none, 1), Ok(()));
    assert_eq!(sell(&none, 9), Err(RejectReason::GreeksLimitExceeded));
    let portfolio = GreeksLimits {
        max_abs_gamma: Some(d(1)),
        ..GreeksLimits::default()
    };
    assert_eq!(sell(&portfolio, 1), Err(RejectReason::GreeksLimitExceeded));
}

#[test]
fn sizer_rounds_down_revalues_and_reports_the_binding_budget() {
    let engine = StressEngine::new(vec![scenario(1, &[(1, -10)], &[])]);
    let stress = |qty: Decimal| {
        let pos = StressPosition {
            contracts: qty,
            ..linear(0)
        };
        Ok(engine.evaluate(&[pos])?.worst_case_loss)
    };
    let premium = |qty: Decimal| Ok(qty * d(3));
    let budgets = [
        SizingBudget {
            name: "premium",
            limit: d(100),
            usage: &premium,
        },
        SizingBudget {
            name: "stress",
            limit: Decimal::new(478, 1), // 47.8
            usage: &stress,
        },
    ];
    let grid = QuantityGrid {
        min: Decimal::new(5, 1),
        step: Decimal::new(5, 1),
        max: Decimal::new(99, 1), // 9.9 -> 9.5
    };
    let sized = largest_tradable_quantity(&grid, &budgets, 100).unwrap();
    assert_eq!(sized.quantity, Decimal::new(45, 1));
    assert_eq!(sized.usages[0].usage, Decimal::new(135, 1));
    assert_eq!(sized.usages[1].usage, d(45));
    let SizingBinding::Budgets {
        at_quantity,
        exceeded,
    } = sized.binding
    else {
        panic!("expected a binding budget");
    };
    assert_eq!(at_quantity, d(5));
    assert_eq!(exceeded.len(), 1);
    assert_eq!(
        (exceeded[0].index, exceeded[0].name.as_str()),
        (1, "stress")
    );
    assert_eq!(exceeded[0].usage, d(50));

    let small = QuantityGrid {
        max: Decimal::new(19, 1),
        ..grid
    };
    let sized = largest_tradable_quantity(&small, &budgets, 100).unwrap();
    assert_eq!(sized.quantity, Decimal::new(15, 1));
    assert_eq!(sized.binding, SizingBinding::MaxQuantity);

    let below = QuantityGrid {
        max: Decimal::new(4, 1),
        ..grid
    };
    let sized = largest_tradable_quantity(&below, &budgets, 100).unwrap();
    assert_eq!(sized.quantity, Decimal::ZERO);
    assert_eq!(sized.binding, SizingBinding::BelowMinQuantity);
}

#[test]
fn sizer_does_not_assume_monotonic_risk() {
    // The order hedges 10 existing units: small sizes break the budget, sizes near 10 do not.
    let calls = Cell::new(0);
    let residual = |qty: Decimal| {
        calls.set(calls.get() + 1);
        Ok((d(10) - qty).abs())
    };
    let budget = |limit: i64| {
        [SizingBudget {
            name: "residual",
            limit: d(limit),
            usage: &residual,
        }]
    };
    let grid = QuantityGrid {
        min: d(1),
        step: d(1),
        max: d(20),
    };
    let sized = largest_tradable_quantity(&grid, &budget(2), 100).unwrap();
    assert_eq!(sized.quantity, d(12));
    assert!(matches!(
        sized.binding,
        SizingBinding::Budgets { at_quantity, .. } if at_quantity == d(13)
    ));

    // No quantity fits: zero, with the budget that fails at the minimum.
    let none = largest_tradable_quantity(&grid, &budget(-1), 20).unwrap();
    assert_eq!(none.quantity, Decimal::ZERO);
    assert!(none.usages.is_empty());
    assert!(matches!(
        none.binding,
        SizingBinding::Budgets { at_quantity, .. } if at_quantity == d(1)
    ));

    // The search is bounded and never returns a guess.
    calls.set(0);
    assert!(matches!(
        largest_tradable_quantity(&grid, &budget(-1), 19),
        Err(RiskError::InvalidInput(_))
    ));
    assert_eq!(calls.get(), 19);
}

#[test]
fn sizer_rejects_invalid_grids_and_propagates_budget_errors() {
    let failing = |_: Decimal| Err(RiskError::ArithmeticOverflow);
    let budgets = [SizingBudget {
        name: "failing",
        limit: d(1),
        usage: &failing,
    }];
    let grid = |min: i64, step: i64| QuantityGrid {
        min: d(min),
        step: d(step),
        max: d(5),
    };
    assert_eq!(
        largest_tradable_quantity(&grid(1, 1), &budgets, 10).unwrap_err(),
        RiskError::ArithmeticOverflow
    );
    for (bad, set) in [
        (grid(0, 1), &budgets[..]),
        (grid(1, 0), &budgets[..]),
        (grid(1, 1), &[][..]),
    ] {
        assert!(matches!(
            largest_tradable_quantity(&bad, set, 10),
            Err(RiskError::InvalidInput(_))
        ));
    }
}
