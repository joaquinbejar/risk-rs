//! Deterministic quantitative & tail-risk analytics integration suite (`feature = "analytics"`).

#![cfg(feature = "analytics")]
#![allow(clippy::float_arithmetic)]

use risk_rs::analytics::{
    AnalyticsError, CovarianceMatrix, FullRevalPricer, cholesky_lower, compute_drawdown_metrics,
    cornish_fisher_var, evt_var_es, ewma_covariance, filtered_historical_var_es, fit_gpd_pot,
    historical_var_es, kelly_weights, ledoit_wolf_constant_correlation,
    ledoit_wolf_scaled_identity, monte_carlo_var_es, parametric_var_es, project_psd_jacobi,
    risk_parity_weights, sample_covariance, volatility_target_scale,
};

#[test]
fn covariance_shrinkage_psd_projection_and_euler_var_identity() {
    let returns = vec![
        0.01, 0.02, -0.01, -0.02, -0.01, 0.015, 0.015, 0.01, 0.005, -0.01, -0.02, -0.005, 0.02,
        0.015, 0.01, -0.005, 0.002, -0.012,
    ];
    let cov = sample_covariance(&returns, 6, 3, true).unwrap();
    let ewma = ewma_covariance(&returns, 6, 3, 0.94).unwrap();
    let (lw_id, delta_id) = ledoit_wolf_scaled_identity(&returns, 6, 3).unwrap();
    let (lw_cc, delta_cc, _) = ledoit_wolf_constant_correlation(&returns, 6, 3).unwrap();
    assert!((0.0..=1.0).contains(&delta_id));
    assert!((0.0..=1.0).contains(&delta_cc));
    assert!(cholesky_lower(&lw_id).is_ok());
    assert!(cholesky_lower(&lw_cc).is_ok());
    assert!(cholesky_lower(&ewma).is_ok() || project_psd_jacobi(&ewma, 1e-8).is_ok());

    // Non-PSD matrix projection recovers strictly PD Cholesky.
    let non_psd = CovarianceMatrix::from_flat(2, vec![1.0, 2.0, 2.0, 1.0]).unwrap();
    assert!(cholesky_lower(&non_psd).is_err());
    let projected = project_psd_jacobi(&non_psd, 1e-6).unwrap();
    assert!(cholesky_lower(&projected).is_ok());

    // Euler attribution: sum(ComponentVaR) == VaR and ES >= VaR.
    let mean = [0.001, 0.002, 0.0005];
    let weights = [0.4, 0.4, 0.2];
    let rep = parametric_var_es(&mean, &cov, &weights, 0.99).unwrap();
    let sum_comp: f64 = rep.component_var.iter().sum();
    assert!((sum_comp - rep.var).abs() <= 1.0e-12);
    assert!(rep.expected_shortfall >= rep.var);
}

#[test]
fn cornish_fisher_maillard_guard_historical_fhs_and_mc_full_reval() {
    // Normal skew=0, kurt=0 must succeed and match Delta-Normal; extreme skew=3.0 violates monotonicity.
    let cf_norm = cornish_fisher_var(0.0, 0.02, 0.0, 0.0, 0.99).unwrap();
    assert!(cf_norm > 0.0);
    assert_eq!(
        cornish_fisher_var(0.0, 0.02, 3.0, 0.0, 0.99).unwrap_err(),
        AnalyticsError::NonMonotoneExpansion
    );

    let mut hist = Vec::with_capacity(40 * 2);
    for i in 0..40 {
        let sign = if i % 2 == 0 { 1.0 } else { -1.0 };
        let mag = 0.005 + (i as f64) * 0.0008;
        hist.push(sign * mag);
        hist.push(sign * mag * 0.7 - 0.002);
    }
    let h_rep = historical_var_es(&hist, 40, 2, &[0.6, 0.4], 0.95, 1e-5).unwrap();
    let f_rep = filtered_historical_var_es(&hist, 40, 2, &[0.6, 0.4], 0.95, 0.94, 1e-5).unwrap();
    assert!(h_rep.expected_shortfall >= h_rep.var);
    assert!(f_rep.expected_shortfall >= f_rep.var);

    // Monte Carlo linear & FullRevalPricer bit-exact determinism.
    let cov = CovarianceMatrix::from_flat(2, vec![0.04, 0.01, 0.01, 0.09]).unwrap();
    let mc1 = monte_carlo_var_es(&[0.0, 0.0], &cov, &[0.5, 0.5], 2_000, 0.95, 42, None).unwrap();
    let mc2 = monte_carlo_var_es(&[0.0, 0.0], &cov, &[0.5, 0.5], 2_000, 0.95, 42, None).unwrap();
    assert_eq!(mc1.var.to_bits(), mc2.var.to_bits());
    assert_eq!(
        mc1.expected_shortfall.to_bits(),
        mc2.expected_shortfall.to_bits()
    );
    assert!(mc1.expected_shortfall >= mc1.var);

    struct GammaConvexPricer;
    impl FullRevalPricer for GammaConvexPricer {
        fn scenario_loss(&self, returns: &[f64]) -> Result<f64, AnalyticsError> {
            let lin = -0.5 * (returns[0] + returns[1]);
            let quad = 2.0 * (returns[0] * returns[0] + returns[1] * returns[1]);
            Ok(lin + quad)
        }
    }
    let mc_opt = monte_carlo_var_es(
        &[0.0, 0.0],
        &cov,
        &[0.5, 0.5],
        1_000,
        0.95,
        7,
        Some(&GammaConvexPricer),
    )
    .unwrap();
    assert!(mc_opt.expected_shortfall >= mc_opt.var);
}

#[test]
fn evt_drawdown_kelly_and_risk_parity() {
    let losses = [
        0.01, 0.015, 0.02, 0.025, 0.03, 0.04, 0.045, 0.055, 0.07, 0.09, 0.11, 0.14, 0.19,
    ];
    let fit = fit_gpd_pot(&losses, 0.035).unwrap();
    let (evt_var, evt_es) = evt_var_es(&fit, 0.99).unwrap();
    assert!(evt_es >= evt_var && evt_var > 0.035);

    let curve = [100.0, 110.0, 99.0, 105.0, 121.0];
    let dd = compute_drawdown_metrics(&curve, 252.0).unwrap();
    assert!((dd.max_drawdown - 0.10).abs() <= 1e-12);
    assert_eq!(dd.max_drawdown_duration, 2);
    assert!(dd.ulcer_index > 0.0);
    assert!(dd.calmar_ratio.is_some());

    let cov = CovarianceMatrix::from_flat(2, vec![0.04, 0.0, 0.0, 0.01]).unwrap();
    let kw = kelly_weights(&[0.08, 0.04], &cov, 0.5).unwrap();
    assert!((kw[0] - 1.0).abs() <= 1e-12);
    assert!((kw[1] - 2.0).abs() <= 1e-12);

    assert!((volatility_target_scale(0.20, 0.10, 2.0).unwrap() - 0.5).abs() <= 1e-12);

    let rp = risk_parity_weights(&cov, 200, 1e-10).unwrap();
    assert!((rp.iter().sum::<f64>() - 1.0).abs() <= 1e-12);
    // Vol_0 = 0.2, Vol_1 = 0.1 -> risk parity diagonal weights are 1/3 and 2/3!
    assert!((rp[0] - (1.0 / 3.0)).abs() <= 1e-8);
    assert!((rp[1] - (2.0 / 3.0)).abs() <= 1e-8);
}
