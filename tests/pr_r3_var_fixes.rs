//! Regression tests for PR-R3 (`#58`) verifying that `historical_var_es`,
//! `filtered_historical_var_es`, and `monte_carlo_var_es` reject non-finite
//! intermediate and output values with `AnalyticsError::NonFiniteResult`
//! (and invalid non-finite inputs with `AnalyticsError::InvalidInput`) while
//! preserving exact finite results on normal inputs.

#![cfg(feature = "analytics")]
#![allow(clippy::float_arithmetic)]

use risk_rs::analytics::{
    AnalyticsError, CovarianceMatrix, FullRevalPricer, filtered_historical_var_es,
    historical_var_es, monte_carlo_var_es,
};

/// Exact issue #58 reproducer: finite inputs `[-1e308, -1e308]` with weight `2.0`
/// overflow `rp = weights[j] * r` to `-inf`, which must return
/// `Err(AnalyticsError::NonFiniteResult(_))` instead of propagating `inf`/`NaN`.
#[test]
fn issue58_historical_var_es_rejects_exact_repro_portfolio_loss_overflow() {
    let err = historical_var_es(&[-1.0e308, -1.0e308], 2, 1, &[2.0], 0.99, 0.01).unwrap_err();
    assert!(
        matches!(err, AnalyticsError::NonFiniteResult(_)),
        "expected NonFiniteResult, got {err:?}"
    );
}

/// Multi-asset portfolio return cancellation overflow (`+inf + (-inf) = NaN`)
/// must also be rejected with `Err(AnalyticsError::NonFiniteResult(_))`.
#[test]
fn issue58_historical_var_es_rejects_multi_asset_cancellation_nan() {
    let err = historical_var_es(
        &[1.0e308, -1.0e308, -0.01, -0.02],
        2,
        2,
        &[2.0, 2.0],
        0.99,
        0.01,
    )
    .unwrap_err();
    assert!(
        matches!(err, AnalyticsError::NonFiniteResult(_)),
        "expected NonFiniteResult, got {err:?}"
    );
}

/// When every individual portfolio loss is finite (`1e308`), summing `k_eff > 1`
/// tail losses in `tail_sum` overflows to `+inf`. Must return `NonFiniteResult`.
#[test]
fn issue58_historical_var_es_rejects_tail_aggregation_overflow() {
    let err = historical_var_es(&[-1.0e308; 4], 4, 1, &[1.0], 0.25, 0.01).unwrap_err();
    assert!(
        matches!(err, AnalyticsError::NonFiniteResult(_)),
        "expected NonFiniteResult on tail_sum overflow, got {err:?}"
    );
}

/// When `var`, `expected_shortfall`, and `empirical_component_es` are all finite,
/// a finite-difference perturbation that overflows `dst = base_loss + fd_eps * (-r_tj)`
/// must return `Err(AnalyticsError::NonFiniteResult(_))`.
#[test]
fn issue58_historical_var_es_rejects_fd_perturbed_loss_overflow() {
    let err = historical_var_es(&[-1.0e308, -1.0e308], 2, 1, &[1.0], 0.99, 1.0).unwrap_err();
    assert!(
        matches!(err, AnalyticsError::NonFiniteResult(_)),
        "expected NonFiniteResult on FD perturbed loss overflow, got {err:?}"
    );
}

/// When `var`, `expected_shortfall`, `empirical_component_es`, `dst`, and `var_pert`
/// are all finite, `(var_pert - var) / fd_eps` overflowing to `+inf` must return
/// `Err(AnalyticsError::NonFiniteResult(_))`.
#[test]
fn issue58_historical_var_es_rejects_fd_division_only_overflow() {
    // At 2^54, IEEE-754 ULP is 4.0, so 2^54 + 2.55 rounds to 2^54 + 4.0 while
    // every intermediate operand (base_loss, fd_eps * (-r_tj), dst, var_pert) stays finite.
    let two_pow_54 = 18_014_398_509_481_984.0_f64;
    let returns = [-1.7e308, -two_pow_54, -1.7e308, -two_pow_54];
    let err = historical_var_es(&returns, 2, 2, &[0.0, 1.0], 0.99, 1.5e-308).unwrap_err();
    assert!(
        matches!(err, AnalyticsError::NonFiniteResult(_)),
        "expected NonFiniteResult on FD division overflow, got {err:?}"
    );
}

/// `filtered_historical_var_es` rejects non-finite inputs with `InvalidInput`,
/// and rejects EWMA variance squaring overflow, rescaling overflow, and delegated
/// historical overflow with `NonFiniteResult`.
#[test]
fn issue58_filtered_historical_var_es_rejects_nonfinite_inputs_and_overflows() {
    // Non-finite inputs -> InvalidInput.
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(
            filtered_historical_var_es(&[bad, 0.0], 2, 1, &[1.0], 0.95, 0.94, 1e-5),
            Err(AnalyticsError::InvalidInput(_))
        ));
        assert!(matches!(
            filtered_historical_var_es(&[-0.01, -0.02], 2, 1, &[bad], 0.95, 0.94, 1e-5),
            Err(AnalyticsError::InvalidInput(_))
        ));
    }

    // EWMA initial variance squaring overflow (t = 0): 1e200 * 1e200 = inf.
    let err_t0 =
        filtered_historical_var_es(&[1.0e200, 0.0], 2, 1, &[1.0], 0.95, 0.94, 1e-5).unwrap_err();
    assert!(
        matches!(err_t0, AnalyticsError::NonFiniteResult(_)),
        "expected NonFiniteResult on initial EWMA squaring overflow, got {err_t0:?}"
    );

    // EWMA recursive variance squaring overflow (t >= 1): r_prev = 1e200.
    let err_t1 = filtered_historical_var_es(&[0.0, 1.0e200, 0.0], 3, 1, &[1.0], 0.95, 0.94, 1e-5)
        .unwrap_err();
    assert!(
        matches!(err_t1, AnalyticsError::NonFiniteResult(_)),
        "expected NonFiniteResult on EWMA step squaring overflow, got {err_t1:?}"
    );

    // Rescaled return overflow: vars_t and current_vol stay finite, but
    // (r / sig_t) * current_vol overflows to +inf.
    let err_rescale =
        filtered_historical_var_es(&[0.0, 1.0e154, 1.0e154], 3, 1, &[1.0], 0.95, 0.94, 1e-5)
            .unwrap_err();
    assert!(
        matches!(err_rescale, AnalyticsError::NonFiniteResult(_)),
        "expected NonFiniteResult on FHS rescaled return overflow, got {err_rescale:?}"
    );

    // Delegated historical_var_es overflow with finite EWMA/rescaled returns.
    let err_delegated =
        filtered_historical_var_es(&[-1.0, -2.0], 2, 1, &[1.0e308], 0.95, 0.94, 1e-5).unwrap_err();
    assert!(
        matches!(err_delegated, AnalyticsError::NonFiniteResult(_)),
        "expected NonFiniteResult on delegated historical overflow, got {err_delegated:?}"
    );
}

/// `monte_carlo_var_es` rejects tail-aggregation overflow even when every
/// scenario loss returned by a `FullRevalPricer` is finite.
#[test]
fn issue58_monte_carlo_var_es_rejects_tail_aggregation_and_linear_overflow() {
    struct MaxFinitePricer;
    impl FullRevalPricer for MaxFinitePricer {
        fn scenario_loss(&self, _returns: &[f64]) -> Result<f64, AnalyticsError> {
            Ok(1.0e308)
        }
    }

    let cov = CovarianceMatrix::from_flat(1, vec![0.04]).unwrap();
    // 20 paths, alpha = 0.80 -> k_eff = 4, tail_sum = 4 * 1e308 -> +inf.
    let err_tail =
        monte_carlo_var_es(&[0.0], &cov, &[1.0], 20, 0.80, 7, Some(&MaxFinitePricer)).unwrap_err();
    assert!(
        matches!(err_tail, AnalyticsError::NonFiniteResult(_)),
        "expected NonFiniteResult on MC tail_sum overflow, got {err_tail:?}"
    );

    // Linear path overflow via extreme weights and mean return.
    let err_lin = monte_carlo_var_es(&[-2.0], &cov, &[1.0e308], 20, 0.95, 7, None).unwrap_err();
    assert!(
        matches!(err_lin, AnalyticsError::NonFiniteResult(_)),
        "expected NonFiniteResult on MC linear path overflow, got {err_lin:?}"
    );
}

/// Ordinary finite `historical_var_es`, `filtered_historical_var_es`, and
/// `monte_carlo_var_es` produce identical finite outputs without regressions.
#[test]
fn issue58_ordinary_finite_var_es_outputs_unchanged() {
    let returns = [
        -0.04, 0.01, -0.02, -0.03, 0.02, -0.01, -0.05, 0.00, 0.01, -0.02,
    ];
    let weights = [0.6, 0.4];
    // Losses:
    // t=0: -(0.6*(-0.04) + 0.4*(0.01))  = 0.020
    // t=1: -(0.6*(-0.02) + 0.4*(-0.03)) = 0.024
    // t=2: -(0.6*(0.02)  + 0.4*(-0.01)) = -0.008
    // t=3: -(0.6*(-0.05) + 0.4*(0.00))  = 0.030
    // t=4: -(0.6*(0.01)  + 0.4*(-0.02)) = 0.002
    // Sorted losses desc: 0.030 (t=3), 0.024 (t=1), 0.020 (t=0), 0.002 (t=4), -0.008 (t=2)
    // alpha = 0.60, T = 5 -> k_eff = 2 -> VaR = 0.024, ES = (0.030 + 0.024) / 2 = 0.027.
    let hist = historical_var_es(&returns, 5, 2, &weights, 0.60, 1.0e-5).unwrap();
    assert!((hist.var - 0.024).abs() <= 1.0e-14);
    assert!((hist.expected_shortfall - 0.027).abs() <= 1.0e-14);
    // Component ES:
    // asset 0: (-0.6*(-0.05) + -0.6*(-0.02)) / 2 = (0.030 + 0.012) / 2 = 0.021
    // asset 1: (-0.4*(0.00)  + -0.4*(-0.03)) / 2 = (0.000 + 0.012) / 2 = 0.006
    assert!((hist.empirical_component_es[0] - 0.021).abs() <= 1.0e-14);
    assert!((hist.empirical_component_es[1] - 0.006).abs() <= 1.0e-14);
    assert!(hist.empirical_marginal_var_fd.iter().all(|x| x.is_finite()));

    let fhs = filtered_historical_var_es(&returns, 5, 2, &weights, 0.60, 0.94, 1.0e-5).unwrap();
    assert!(fhs.var.is_finite());
    assert!(fhs.expected_shortfall.is_finite() && fhs.expected_shortfall >= fhs.var);
    assert!(fhs.empirical_component_es.iter().all(|x| x.is_finite()));
    assert!(fhs.empirical_marginal_var_fd.iter().all(|x| x.is_finite()));
    let comp_sum: f64 = fhs.empirical_component_es.iter().sum();
    assert!((comp_sum - fhs.expected_shortfall).abs() <= 1.0e-12);

    let cov = CovarianceMatrix::from_flat(2, vec![0.04, 0.01, 0.01, 0.09]).unwrap();
    let mc = monte_carlo_var_es(&[0.0, 0.0], &cov, &weights, 500, 0.95, 42, None).unwrap();
    assert!(mc.var.is_finite());
    assert!(mc.expected_shortfall.is_finite() && mc.expected_shortfall >= mc.var);
    assert!(mc.empirical_component_es.iter().all(|x| x.is_finite()));
    assert!(mc.empirical_marginal_var_fd.is_empty());
}
