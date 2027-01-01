//! Full-repricing historical / filtered historical VaR and ES, FHS warm-up, and the
//! Ledoit-Wolf constant-correlation intensity (`feature = "analytics"`).

#![cfg(feature = "analytics")]
#![allow(clippy::float_arithmetic)]

use risk_rs::analytics::{
    AggregateRevalPricer, AnalyticsError, CovarianceMatrix, FullRevalPricer, PositionRevalPricer,
    RevalPortfolio, RevalPosition, filtered_historical_full_reval_var_es,
    filtered_historical_returns, filtered_historical_var_es,
    filtered_historical_var_es_with_warmup, historical_full_reval_var_es, historical_var_es,
    ledoit_wolf_constant_correlation, monte_carlo_var_es,
};

const SPOT: f64 = 100.0;

fn option(quantity: f64, current_value: f64) -> RevalPosition {
    RevalPosition {
        quantity,
        multiplier: 1.0,
        current_value,
        value_floor: Some(0.0),
    }
}

fn assert_close(actual: f64, expected: f64, tol: f64) {
    assert!(
        (actual - expected).abs() <= tol,
        "expected {expected}, got {actual}"
    );
}

#[test]
fn long_option_loss_is_capped_by_its_value() {
    // Call struck at 100 worth 5 today, repriced at intrinsic value.
    let book = RevalPortfolio::new(vec![option(10.0, 5.0)], |_, r: &[f64]| {
        Ok((SPOT * (1.0 + r[0]) - 100.0).max(0.0))
    })
    .unwrap();
    let returns = [
        -0.50, 0.02, -0.30, 0.10, 0.01, -0.20, 0.03, 0.00, 0.04, 0.06,
    ];
    let report = historical_full_reval_var_es(&returns, 10, 1, &book, 0.80).unwrap();
    assert_close(report.var, 50.0, 1e-12);
    assert_close(report.expected_shortfall, 50.0, 1e-12);
    // All premium-losing rows tie at 50: the earliest rows win.
    assert_eq!(report.tail_rows, vec![0, 2]);

    // The delta approximation (delta = 0.5) reports several times the premium.
    let linear = historical_var_es(&returns, 10, 1, &[10.0 * 0.5 * SPOT], 0.80, 1e-5).unwrap();
    assert!(linear.expected_shortfall > 150.0);
}

#[test]
fn value_floor_caps_pricers_that_return_impossible_values() {
    let book = RevalPortfolio::new(vec![option(2.0, 3.0), option(-2.0, 3.0)], |i, _: &[f64]| {
        Ok(if i == 0 { -4.0 } else { 7.0 })
    })
    .unwrap();
    let mut losses = [0.0; 2];
    book.position_losses(&[0.0], &mut losses).unwrap();
    assert_eq!(losses, [6.0, 8.0]);
}

#[test]
fn component_es_adds_up_and_shows_hedges() {
    // Short put struck at 95 hedged by a long put struck at 85.
    let strikes = [95.0, 85.0];
    let book = RevalPortfolio::new(vec![option(-1.0, 2.0), option(1.0, 0.5)], |i, r: &[f64]| {
        Ok((strikes[i] - SPOT * (1.0 + r[0])).max(0.0))
    })
    .unwrap();
    let returns = [
        0.01, -0.30, 0.02, -0.12, 0.00, 0.03, -0.02, 0.01, 0.02, -0.01,
    ];
    let report = historical_full_reval_var_es(&returns, 10, 1, &book, 0.80).unwrap();
    // Row 1: -(2 - 25) = 23 and 0.5 - 15 = -14.5. Row 3: 7 - 2 = 5 and 0.5.
    assert_eq!(report.tail_rows, vec![1, 3]);
    assert_close(report.var, 5.5, 1e-12);
    assert_close(report.expected_shortfall, 7.0, 1e-12);
    assert_close(report.component_es[0], 14.0, 1e-12);
    assert_close(report.component_es[1], -7.0, 1e-12);
    let sum: f64 = report.component_es.iter().sum();
    assert_close(sum, report.expected_shortfall, 1e-12);
}

#[test]
fn linear_book_matches_the_linear_estimator() {
    let returns = [
        -0.04, 0.01, -0.02, -0.03, 0.02, -0.01, -0.05, 0.00, 0.01, -0.02,
    ];
    let position = |quantity| RevalPosition {
        quantity,
        multiplier: 1.0,
        current_value: 1.0,
        value_floor: None,
    };
    let book = RevalPortfolio::new(vec![position(0.6), position(0.4)], |i, r: &[f64]| {
        Ok(1.0 + r[i])
    })
    .unwrap();
    let full = historical_full_reval_var_es(&returns, 5, 2, &book, 0.60).unwrap();
    let linear = historical_var_es(&returns, 5, 2, &[0.6, 0.4], 0.60, 1e-5).unwrap();
    assert_close(full.var, linear.var, 1e-14);
    assert_close(full.expected_shortfall, linear.expected_shortfall, 1e-14);
    for (a, b) in full.component_es.iter().zip(&linear.empirical_component_es) {
        assert_close(*a, *b, 1e-14);
    }

    // A portfolio-level pricer gives the same totals as one component.
    let aggregate =
        historical_full_reval_var_es(&returns, 5, 2, &AggregateRevalPricer(&book), 0.60).unwrap();
    assert_close(aggregate.expected_shortfall, full.expected_shortfall, 1e-14);
    assert_eq!(aggregate.component_es.len(), 1);
}

#[test]
fn filtered_full_reval_reprices_the_filtered_rows() {
    let returns: Vec<f64> = (0..60)
        .map(|i| {
            let size = 0.005 + f64::from(i % 7) * 0.003;
            if i % 2 == 0 { size } else { -size }
        })
        .collect();
    let book = RevalPortfolio::new(vec![option(1.0, 4.0)], |_, r: &[f64]| {
        Ok((SPOT * (1.0 + r[0]) - 96.0).max(0.0))
    })
    .unwrap();
    let report =
        filtered_historical_full_reval_var_es(&returns, 60, 1, &book, 0.90, 0.94, 15).unwrap();
    let filtered = filtered_historical_returns(&returns, 60, 1, 0.94, 15).unwrap();
    let direct = historical_full_reval_var_es(&filtered, 45, 1, &book, 0.90).unwrap();
    assert_eq!(report.var.to_bits(), direct.var.to_bits());
    assert_eq!(report.component_es, direct.component_es);
    for (a, b) in report.tail_rows.iter().zip(&direct.tail_rows) {
        assert_eq!(*a, b + 15);
    }
    assert!(report.expected_shortfall <= 4.0);
}

#[test]
fn full_reval_rejects_invalid_inputs() {
    let price = |_: usize, _: &[f64]| Ok(1.0);
    let empty = RevalPortfolio::new(Vec::new(), price).unwrap();
    assert!(matches!(
        historical_full_reval_var_es(&[0.1], 1, 1, &empty, 0.95),
        Err(AnalyticsError::InvalidInput(_))
    ));
    let book = RevalPortfolio::new(vec![option(1.0, 1.0)], price).unwrap();
    for (returns, t, n, alpha) in [
        (&[0.1, 0.2][..], 1, 1, 0.95),
        (&[][..], 0, 1, 0.95),
        (&[0.1][..], 1, 1, 1.0),
        (&[f64::NAN][..], 1, 1, 0.95),
    ] {
        assert!(matches!(
            historical_full_reval_var_es(returns, t, n, &book, alpha),
            Err(AnalyticsError::InvalidInput(_))
        ));
    }
    let nan_book =
        RevalPortfolio::new(vec![option(1.0, 1.0)], |_, _: &[f64]| Ok(f64::NAN)).unwrap();
    assert!(matches!(
        historical_full_reval_var_es(&[0.1], 1, 1, &nan_book, 0.95),
        Err(AnalyticsError::NonFiniteResult(_))
    ));
    let bad = RevalPosition {
        multiplier: 0.0,
        ..option(1.0, 1.0)
    };
    assert!(RevalPortfolio::new(vec![bad], price).is_err());
    assert!(RevalPortfolio::new(vec![option(1.0, -1.0)], price).is_err());
}

#[test]
fn reval_portfolio_also_drives_monte_carlo() {
    let book = RevalPortfolio::new(vec![option(1.0, 5.0)], |_, r: &[f64]| {
        Ok((SPOT * (1.0 + r[0]) - 100.0).max(0.0))
    })
    .unwrap();
    assert_close(book.scenario_loss(&[-0.9]).unwrap(), 5.0, 1e-12);
    let cov = CovarianceMatrix::from_flat(1, vec![0.04]).unwrap();
    let mc = monte_carlo_var_es(&[0.0], &cov, &[1.0], 1_000, 0.99, 7, Some(&book)).unwrap();
    assert_close(mc.expected_shortfall, 5.0, 1e-12);
}

/// A zero first return used to floor the first variance at `1e-12`, so the next 1% move was
/// standardized by `1e-6` and dominated ES.
#[test]
fn fhs_zero_first_return_does_not_inflate_the_tail() {
    let mut returns: Vec<f64> = (0..60)
        .map(|i| if i % 2 == 0 { 0.01 } else { -0.01 })
        .collect();
    returns[0] = 0.0;
    let report = filtered_historical_var_es(&returns, 60, 1, &[1.0], 0.95, 0.94, 1e-5).unwrap();
    assert_close(report.expected_shortfall, 0.01, 5e-4);

    // Same with the shortest warm-up, whose only row is the zero return.
    let short =
        filtered_historical_var_es_with_warmup(&returns, 60, 1, &[1.0], 0.95, 0.94, 1, 1e-5)
            .unwrap();
    assert_close(short.expected_shortfall, 0.01, 5e-4);
}

/// The current volatility used to stop one observation short of the latest return.
#[test]
fn fhs_current_volatility_includes_the_latest_return() {
    let mut returns: Vec<f64> = (0..40)
        .map(|i| if i % 2 == 0 { 0.01 } else { -0.01 })
        .collect();
    returns[39] = -0.05;
    let filtered = filtered_historical_returns(&returns, 40, 1, 0.94, 10).unwrap();
    assert_eq!(filtered.len(), 30);
    // Variance is 1e-4 up to the last row, then 0.94 * 1e-4 + 0.06 * 0.05^2.
    let current_vol = (0.94_f64 * 1.0e-4 + 0.06 * 0.0025).sqrt();
    assert_close(filtered[0], current_vol, 1e-12);
    assert_close(filtered[29], -5.0 * current_vol, 1e-12);
}

#[test]
fn fhs_warmup_must_leave_observations() {
    for warmup in [0, 4, 5] {
        assert!(matches!(
            filtered_historical_returns(&[0.01, -0.01, 0.02, -0.02], 4, 1, 0.94, warmup),
            Err(AnalyticsError::InvalidInput(_))
        ));
    }
    // A column that never moves stays at zero.
    let flat = filtered_historical_returns(&[0.0; 6], 6, 1, 0.94, 2).unwrap();
    assert_eq!(flat, vec![0.0; 4]);
}

/// Reference computed outside this crate with 60-digit decimal arithmetic directly from the
/// element-wise definitions of Ledoit & Wolf (2004). Omitting `rho` gives 0.6367 instead.
#[test]
fn ledoit_wolf_constant_correlation_matches_the_2004_intensity() {
    #[rustfmt::skip]
    let returns = [
        0.025, 0.036, 0.003, 0.012,
        -0.017, -0.027, -0.01, -0.006,
        -0.009, -0.005, -0.005, -0.004,
        -0.034, -0.052, -0.001, -0.004,
        -0.001, 0.005, 0.001, -0.016,
        0.014, 0.022, -0.007, 0.01,
        -0.017, -0.005, 0.004, -0.006,
        -0.01, -0.01, 0.012, -0.03,
        -0.005, 0.016, -0.017, 0.016,
        -0.008, -0.009, 0.0, 0.003,
        -0.03, -0.034, -0.008, -0.013,
        0.014, 0.012, 0.016, -0.015,
    ];
    #[rustfmt::skip]
    let expected = [
        2.845_833_333_333_333_6e-4, 2.990_102_033_352_718_5e-4, 4.097_658_033_047_638e-5, 6.684_254_109_192_388e-5,
        2.990_102_033_352_718_5e-4, 5.673_541_666_666_666e-4, 3.320_402_930_628_719e-5, 1.147_206_466_021_076_9e-4,
        4.097_658_033_047_638e-5, 3.320_402_930_628_719e-5, 7.85e-5, -4.087_799_372_039_998e-5,
        6.684_254_109_192_388e-5, 1.147_206_466_021_076_9e-4, -4.087_799_372_039_998e-5, 1.607_430_555_555_555_5e-4,
    ];
    let (cov, delta, target_pd) = ledoit_wolf_constant_correlation(&returns, 12, 4).unwrap();
    assert!(target_pd);
    assert_close(delta, 0.278_925_924_652_122_7, 1e-12);
    for i in 0..4 {
        for j in 0..4 {
            assert_close(cov.get(i, j), expected[i * 4 + j], 1e-16);
        }
    }

    // With two assets the target is the sample matrix itself.
    let pair = [0.01, 0.02, -0.02, -0.01, 0.015, 0.0, -0.01, 0.005];
    let (_, pair_delta, _) = ledoit_wolf_constant_correlation(&pair, 4, 2).unwrap();
    assert_eq!(pair_delta, 1.0);
}
