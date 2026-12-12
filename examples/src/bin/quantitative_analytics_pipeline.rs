//! Example 6: Deterministic quantitative analytics pipeline (covariance shrinkage,
//! Cholesky, historical/Monte Carlo/EVT VaR & ES, drawdown, Kelly & risk parity sizing).

use risk_rs::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 12 observations x 2 assets (row-major)
    let returns = vec![
        0.012, 0.009, -0.008, -0.005, -0.015, -0.010, 0.010, 0.008, 0.004, 0.002, -0.006, -0.004,
        0.018, 0.014, -0.021, -0.016, 0.009, 0.007, 0.005, 0.003, -0.011, -0.009, 0.007, 0.005,
    ];
    let (cov, _delta) = ledoit_wolf_scaled_identity(&returns, 12, 2)?;
    let _chol = cholesky_lower(&cov)?;

    let weights = risk_parity_weights(&cov, 1_000, 1e-10)?;
    let sum_w: f64 = weights.iter().sum();
    assert!((sum_w - 1.0).abs() < 1e-6);

    let hist = historical_var_es(&returns, 12, 2, &weights, 0.90, 1e-4)?;
    assert!(hist.expected_shortfall >= hist.var);

    let dd = compute_drawdown_metrics(&[100.0, 105.0, 99.0, 102.0, 108.0], 252.0)?;
    assert!(dd.max_drawdown > 0.0);

    let mut prng = Xoshiro256PlusPlus::from_seed(42);
    let _r = prng.next_open_unit_f64();

    let mc = monte_carlo_var_es(&[0.0, 0.0], &cov, &weights, 256, 0.95, 777, None)?;
    assert!(mc.expected_shortfall >= mc.var);

    let losses = [
        0.005, 0.008, 0.012, 0.018, 0.025, 0.028, 0.032, 0.037, 0.045, 0.055, 0.070, 0.095,
    ];
    let gpd = fit_gpd_pot(&losses, 0.02)?;
    let (evt_var, evt_es) = evt_var_es(&gpd, 0.95)?;
    assert!(evt_es >= evt_var);

    println!(
        "quantitative_analytics_pipeline: ok (hist_var={:.4}, mc_es={:.4}, evt_es={:.4})",
        hist.var, mc.expected_shortfall, evt_es
    );
    Ok(())
}
