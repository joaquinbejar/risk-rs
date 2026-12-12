//! Regression and scaling tests for PR-R3 (`#24` and `#31`) covering analytics
//! statistical correctness (`var.rs`, `tail.rs`, `cov.rs`) and algorithmic complexity.

#![cfg(feature = "analytics")]
#![allow(clippy::float_arithmetic)]

use risk_rs::analytics::{
    AnalyticsError, CovarianceMatrix, FullRevalPricer, cholesky_lower, compute_drawdown_metrics,
    cornish_fisher_var, evt_var_es, filtered_historical_var_es, fit_gpd_pot, historical_var_es,
    kelly_weights, ledoit_wolf_constant_correlation, ledoit_wolf_scaled_identity,
    monte_carlo_var_es, norm_inv_cdf, parametric_var_es, project_psd_jacobi, risk_parity_weights,
};

fn lcg_f64(state: &mut u64) -> f64 {
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    ((*state >> 11) as f64) / ((1_u64 << 53) as f64) - 0.5
}

/// Issue #24 (L8): `k = floor((1 - alpha) * m + 1e-12)` avoids losing one tail observation at
/// `alpha = 0.90` and `alpha = 0.80` in `historical_var_es`, `filtered_historical_var_es`, and
/// `monte_carlo_var_es` (probe `b22_tail_count_off_by_one_at_alpha_090`).
#[test]
fn issue24_tail_count_exact_at_decimal_alphas() {
    for (alpha, m, expect_k) in [
        (0.90_f64, 20_usize, 2_usize),
        (0.90, 100, 10),
        (0.80, 10, 2),
        (0.95, 100, 5),
        (0.99, 100, 1),
    ] {
        // Returns -1..-m => losses 1..m; VaR with k tail obs is (m - k + 1), ES is mean of top k.
        let rets: Vec<f64> = (1..=m).map(|i| -(i as f64)).collect();
        let rep = historical_var_es(&rets, m, 1, &[1.0], alpha, 1e-6).unwrap();
        let expected_var = (m - expect_k + 1) as f64;
        let expected_es = (0..expect_k).map(|idx| (m - idx) as f64).sum::<f64>() / expect_k as f64;
        assert!(
            (rep.var - expected_var).abs() <= 1e-12,
            "alpha={alpha}, m={m}: expected var={expected_var}, got {}",
            rep.var
        );
        assert!(
            (rep.expected_shortfall - expected_es).abs() <= 1e-12,
            "alpha={alpha}, m={m}: expected es={expected_es}, got {}",
            rep.expected_shortfall
        );
        assert!(
            (rep.empirical_component_es[0] - expected_es).abs() <= 1e-12,
            "alpha={alpha}, m={m}: component ES must match exact k={expect_k}"
        );
    }

    // Also check monte_carlo_var_es uses k=2 at m=20, alpha=0.90.
    // Use deterministic FullRevalPricer that maps positive/negative paths to distinct losses
    // via a step counter? Instead, check with linear asset paths where ES > VaR when k=2:
    // with 20 paths (10 pairs) and 1 asset, top 2 losses are distinct, so ES strictly > VaR
    // (whereas k=1 forces ES == VaR!).
    let cov = CovarianceMatrix::from_flat(1, vec![0.04]).unwrap();
    let mc = monte_carlo_var_es(&[0.0], &cov, &[1.0], 20, 0.90, 7, None).unwrap();
    assert!(
        mc.expected_shortfall > mc.var,
        "at m=20, alpha=0.90 (k=2), ES ({}) must strictly exceed VaR ({})",
        mc.expected_shortfall,
        mc.var
    );
}

/// Issue #24 (L9): `cornish_fisher_var` uses return-distribution moments, so negative return skew
/// raises VaR and positive return skew lowers VaR (probe `b23_cornish_fisher_skew_sign`).
#[test]
fn issue24_cornish_fisher_return_skew_sign() {
    let neg = cornish_fisher_var(0.0, 1.0, -0.5, 1.0, 0.99).unwrap();
    let zero = cornish_fisher_var(0.0, 1.0, 0.0, 1.0, 0.99).unwrap();
    let pos = cornish_fisher_var(0.0, 1.0, 0.5, 1.0, 0.99).unwrap();
    assert!(
        neg > zero && zero > pos,
        "negative return skew must raise VaR and positive skew must lower it: neg={neg}, zero={zero}, pos={pos}"
    );

    // Exact algebraic check at alpha = 0.99, mean = 0.01, sd = 0.02, skew = -0.5, exkurt = 1.0.
    let z = norm_inv_cdf(0.99).unwrap();
    let a = -0.5_f64 / 6.0;
    let b = 1.0_f64 / 24.0;
    let c = (-0.5_f64 * -0.5_f64) / 36.0;
    let z_cf = z - a * (z * z - 1.0) + b * (z * z * z - 3.0 * z) - c * (2.0 * z * z * z - 5.0 * z);
    let expected = -0.01 + 0.02 * z_cf;
    let actual = cornish_fisher_var(0.01, 0.02, -0.5, 1.0, 0.99).unwrap();
    assert!((actual - expected).abs() <= 1e-14);

    // Maillard monotonicity guard remains active for both positive and negative extreme skew.
    assert_eq!(
        cornish_fisher_var(0.0, 0.02, -3.0, 0.0, 0.99).unwrap_err(),
        AnalyticsError::NonMonotoneExpansion
    );
    assert_eq!(
        cornish_fisher_var(0.0, 0.02, 3.0, 0.0, 0.99).unwrap_err(),
        AnalyticsError::NonMonotoneExpansion
    );
}

/// Issue #24 (L10): `fit_gpd_pot` uses Hosking & Wallis plotting position `(j - 0.35)/n`
/// (`(i + 0.65)/nu_f` for 0-based `i`) (probe `b24_gpd_pwm_plotting_position`).
#[test]
fn issue24_gpd_pwm_hosking_wallis_plotting_position() {
    for n in [20_usize, 50, 200] {
        let ex: Vec<f64> = (1..=n)
            .map(|j| -(1.0 - (j as f64 - 0.5) / n as f64).ln())
            .collect();
        let fit = fit_gpd_pot(&ex, 0.0).unwrap();

        let nf = n as f64;
        let a0 = ex.iter().sum::<f64>() / nf;
        let a1 = ex
            .iter()
            .enumerate()
            .map(|(i, x)| (1.0 - ((i as f64 + 1.0) - 0.35) / nf) * x)
            .sum::<f64>()
            / nf;
        let xi_ref = 2.0 - a0 / (a0 - 2.0 * a1);
        let beta_ref = 2.0 * a0 * a1 / (a0 - 2.0 * a1);

        assert!(
            (fit.xi - xi_ref).abs() <= 1e-12 && (fit.beta - beta_ref).abs() <= 1e-12,
            "n={n}: got xi={} beta={}, expected H&W xi={xi_ref} beta={beta_ref}",
            fit.xi,
            fit.beta
        );
        // For n=20 exponential midpoint quantiles, H&W yields xi > 0 (~0.0203) instead of thin-tail bias (-0.1047).
        if n == 20 {
            assert!(fit.xi > 0.0);
        }
    }
}

/// Issue #24 (L13b): `evt_var_es` enforces `alpha > 1.0 - exceedance_prob`, and `monte_carlo_var_es`
/// rejects non-finite means, weights, or pricer outputs.
#[test]
fn issue24_evt_precondition_and_mc_finite_validation() {
    let losses = [
        0.01, 0.015, 0.02, 0.025, 0.03, 0.04, 0.045, 0.055, 0.07, 0.09, 0.11, 0.14, 0.19,
    ];
    let fit = fit_gpd_pot(&losses, 0.035).unwrap();
    // exceedance_prob = 8 / 13 ~= 0.61538, so 1 - exceedance_prob = 5 / 13 ~= 0.384615.
    assert!(matches!(
        evt_var_es(&fit, 0.30),
        Err(AnalyticsError::InvalidInput(_))
    ));
    assert!(matches!(
        evt_var_es(&fit, 1.0 - fit.exceedance_prob),
        Err(AnalyticsError::InvalidInput(_))
    ));

    // Exact IEEE-754 boundary case: alpha = 0.70, exceedance_prob = 0.30.
    let boundary_fit = risk_rs::analytics::GpdFit {
        xi: 0.1,
        beta: 0.05,
        threshold: 0.1,
        exceedance_prob: 0.30,
    };
    assert!(matches!(
        evt_var_es(&boundary_fit, 0.70),
        Err(AnalyticsError::InvalidInput(_))
    ));
    let (v, es) = evt_var_es(&boundary_fit, 0.71).unwrap();
    assert!(v > boundary_fit.threshold && es >= v);

    // Invalid manually-constructed GpdFit fields rejected cleanly.
    let bad_fit = risk_rs::analytics::GpdFit {
        xi: f64::NAN,
        beta: 0.05,
        threshold: 0.1,
        exceedance_prob: 0.5,
    };
    assert!(matches!(
        evt_var_es(&bad_fit, 0.90),
        Err(AnalyticsError::InvalidInput(_))
    ));

    // Monte Carlo rejects non-finite means and weights.
    let cov = CovarianceMatrix::from_flat(2, vec![0.04, 0.01, 0.01, 0.09]).unwrap();
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(
            monte_carlo_var_es(&[bad, 0.0], &cov, &[0.5, 0.5], 100, 0.95, 1, None),
            Err(AnalyticsError::InvalidInput(_))
        ));
        assert!(matches!(
            monte_carlo_var_es(&[0.0, 0.0], &cov, &[0.5, bad], 100, 0.95, 1, None),
            Err(AnalyticsError::InvalidInput(_))
        ));
    }

    struct NanPricer;
    impl FullRevalPricer for NanPricer {
        fn scenario_loss(&self, _returns: &[f64]) -> Result<f64, AnalyticsError> {
            Ok(f64::NAN)
        }
    }
    assert!(matches!(
        monte_carlo_var_es(
            &[0.0, 0.0],
            &cov,
            &[0.5, 0.5],
            10,
            0.95,
            1,
            Some(&NanPricer)
        ),
        Err(AnalyticsError::NonFiniteResult(_))
    ));
}

/// Issue #24 (L13b): `CovarianceMatrix` with public inconsistent `dim`/`data` or out-of-bounds
/// indices must never panic.
#[test]
fn issue24_covariance_matrix_safe_accessors_no_panic() {
    let malformed = CovarianceMatrix {
        dim: 3,
        data: vec![1.0, 0.0],
    };
    assert!(malformed.get(0, 0).is_nan());
    assert!(malformed.get(2, 2).is_nan());
    assert!(malformed.get(100, 100).is_nan());
    assert_eq!(malformed.checked_get(0, 0), None);
    assert!(matches!(
        malformed.portfolio_variance(&[1.0, 1.0, 1.0]),
        Err(AnalyticsError::InvalidInput(_))
    ));
    assert!(matches!(
        malformed.mat_vec_mul(&[1.0, 1.0, 1.0]),
        Err(AnalyticsError::InvalidInput(_))
    ));
    assert!(matches!(
        project_psd_jacobi(&malformed, 1e-6),
        Err(AnalyticsError::InvalidInput(_))
    ));
    assert!(matches!(
        cholesky_lower(&malformed),
        Err(AnalyticsError::InvalidInput(_))
    ));
    assert!(matches!(
        parametric_var_es(&[0.0; 3], &malformed, &[1.0; 3], 0.99),
        Err(AnalyticsError::InvalidInput(_))
    ));
    assert!(matches!(
        monte_carlo_var_es(&[0.0; 3], &malformed, &[1.0; 3], 10, 0.99, 1, None),
        Err(AnalyticsError::InvalidInput(_))
    ));

    let zero_dim = CovarianceMatrix {
        dim: 0,
        data: vec![],
    };
    assert!(zero_dim.get(0, 0).is_nan());
    assert_eq!(zero_dim.checked_get(0, 0), None);

    let overflow_dim = CovarianceMatrix {
        dim: usize::MAX,
        data: vec![1.0],
    };
    assert!(overflow_dim.get(0, 0).is_nan());
    assert_eq!(overflow_dim.checked_get(0, 0), None);

    let valid = CovarianceMatrix::from_flat(2, vec![1.0, 0.5, 0.5, 2.0]).unwrap();
    assert_eq!(valid.get(0, 1), 0.5);
    assert_eq!(valid.checked_get(1, 1), Some(2.0));
    assert!(valid.get(2, 0).is_nan());
    assert_eq!(valid.checked_get(0, 2), None);
}

/// Issue #31 (F10, L12c): `historical_var_es` and `filtered_historical_var_es` avoid O(N*T^2)
/// linear scan and match exact naive sorting/FD reference.
#[test]
fn issue31_historical_var_matches_naive_and_scales_linearly() {
    let t_obs = 250_usize;
    let n_assets = 5_usize;
    let mut s = 123_u64;
    let mut returns = Vec::with_capacity(t_obs * n_assets);
    for _ in 0..(t_obs * n_assets) {
        returns.push(lcg_f64(&mut s) * 0.05);
    }
    let weights = [0.3, -0.1, 0.4, 0.25, 0.15];
    let alpha = 0.90;
    let fd_eps = 1e-5;

    let rep = historical_var_es(&returns, t_obs, n_assets, &weights, alpha, fd_eps).unwrap();

    // Independent naive reference implementation.
    let k_eff = (((1.0 - alpha) * t_obs as f64 + 1e-12).floor() as usize).clamp(1, t_obs);
    assert_eq!(k_eff, 25);
    let mut losses: Vec<(f64, usize)> = (0..t_obs)
        .map(|t| {
            let row = &returns[t * n_assets..(t + 1) * n_assets];
            let rp: f64 = row.iter().zip(weights.iter()).map(|(r, w)| r * w).sum();
            (-rp, t)
        })
        .collect();
    losses.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let ref_var = losses[k_eff - 1].0;
    let ref_es = (losses[..k_eff].iter().map(|x| x.0).sum::<f64>() / k_eff as f64).max(ref_var);
    assert!((rep.var - ref_var).abs() <= 1e-14);
    assert!((rep.expected_shortfall - ref_es).abs() <= 1e-14);

    for j in 0..n_assets {
        let comp_es: f64 = losses[..k_eff]
            .iter()
            .map(|&(_, t)| -weights[j] * returns[t * n_assets + j] / k_eff as f64)
            .sum();
        assert!((rep.empirical_component_es[j] - comp_es).abs() <= 1e-14);

        let mut pert: Vec<f64> = (0..t_obs)
            .map(|t| {
                let row = &returns[t * n_assets..(t + 1) * n_assets];
                let rp: f64 = row.iter().zip(weights.iter()).map(|(r, w)| r * w).sum();
                -rp + fd_eps * (-row[j])
            })
            .collect();
        pert.sort_by(|a, b| b.total_cmp(a));
        let ref_mvar = (pert[k_eff - 1] - ref_var) / fd_eps;
        assert!((rep.empirical_marginal_var_fd[j] - ref_mvar).abs() <= 1e-10);
    }

    // FHS also runs cleanly and satisfies ES >= VaR.
    let fhs = filtered_historical_var_es(&returns, t_obs, n_assets, &weights, alpha, 0.94, fd_eps)
        .unwrap();
    assert!(fhs.expected_shortfall >= fhs.var);

    // Scaling probe (`f_analytics_scaling` / `b25`): T=16_000, N=10 completes rapidly even in debug.
    let n_big = 10_usize;
    let t_big = 16_000_usize;
    let mut s2 = 42_u64;
    let big_rets: Vec<f64> = (0..t_big * n_big)
        .map(|_| lcg_f64(&mut s2) * 0.04)
        .collect();
    let big_w = vec![0.1_f64; n_big];
    let t0 = std::time::Instant::now();
    let big_rep = historical_var_es(&big_rets, t_big, n_big, &big_w, 0.99, 1e-4).unwrap();
    let elapsed = t0.elapsed();
    assert!(big_rep.expected_shortfall >= big_rep.var);
    assert!(
        elapsed.as_secs_f64() < 1.0,
        "historical_var_es(T=16000, N=10) took {:?} (expected O(N*T))",
        elapsed
    );
}

/// Issue #31 (F13): `parametric_var_es` rank-1 incremental VaR matches naive `O(n^3)` definition
/// and completes in O(n^2) total time.
#[test]
fn issue31_parametric_var_rank1_incremental_matches_naive() {
    // n = 1 edge case: removing the sole asset leaves zero variance and zero mean.
    let cov1 = CovarianceMatrix::from_flat(1, vec![0.04]).unwrap();
    let rep1 = parametric_var_es(&[0.01], &cov1, &[2.0], 0.99).unwrap();
    assert!((rep1.incremental_var[0] - rep1.var).abs() <= 1e-14);
    assert!((rep1.component_var[0] - rep1.var).abs() <= 1e-14);

    // n = 40 correlated non-diagonal covariance matrix with mixed positive/negative/zero weights.
    let n = 40_usize;
    let mut s = 77_u64;
    let mut data = vec![0.0_f64; n * n];
    for i in 0..n {
        for j in i..n {
            let v = if i == j {
                0.04 + (i as f64) * 0.001
            } else {
                0.004 + lcg_f64(&mut s) * 0.002
            };
            data[i * n + j] = v;
            data[j * n + i] = v;
        }
    }
    let cov = CovarianceMatrix::from_flat(n, data).unwrap();
    let mu: Vec<f64> = (0..n).map(|i| 0.001 * ((i % 5) as f64 - 1.5)).collect();
    let w: Vec<f64> = (0..n)
        .map(|i| {
            if i == 7 {
                0.0
            } else if i % 3 == 0 {
                -0.02
            } else {
                0.04
            }
        })
        .collect();

    let rep = parametric_var_es(&mu, &cov, &w, 0.99).unwrap();
    let z = norm_inv_cdf(0.99).unwrap();

    for i in 0..n {
        let mut w_minus = w.clone();
        w_minus[i] = 0.0;
        let sub_mean: f64 = w_minus.iter().zip(mu.iter()).map(|(wi, mi)| wi * mi).sum();
        let sub_var_q = cov.portfolio_variance(&w_minus).unwrap();
        let sub_var = -sub_mean + z * sub_var_q.sqrt();
        let naive_inc = rep.var - sub_var;
        assert!(
            (rep.incremental_var[i] - naive_inc).abs() <= 1e-12,
            "asset {i}: rank-1 incremental VaR {} != naive {}",
            rep.incremental_var[i],
            naive_inc
        );
    }

    // Large n = 400 scaling sanity check (`f_analytics_scaling`).
    let n_big = 400_usize;
    let mut data_big = vec![0.0_f64; n_big * n_big];
    for i in 0..n_big {
        for j in i..n_big {
            let v = if i == j { 0.04 } else { 0.004 };
            data_big[i * n_big + j] = v;
            data_big[j * n_big + i] = v;
        }
    }
    let cov_big = CovarianceMatrix::from_flat(n_big, data_big).unwrap();
    let mu_big = vec![0.0_f64; n_big];
    let w_big = vec![1.0 / n_big as f64; n_big];
    let t0 = std::time::Instant::now();
    let rep_big = parametric_var_es(&mu_big, &cov_big, &w_big, 0.99).unwrap();
    assert_eq!(rep_big.incremental_var.len(), n_big);
    assert!(
        t0.elapsed().as_secs_f64() < 1.0,
        "parametric_var_es(n=400) took {:?}",
        t0.elapsed()
    );
}

/// Issue #31 (F13 + patch): Cyclic Jacobi PSD projection is O(n^3), scale-invariant, and
/// Ledoit-Wolf upper-triangle shrinkage preserves exact symmetry & values.
#[test]
fn issue31_cyclic_jacobi_scale_invariance_and_ledoit_wolf_symmetry() {
    // 1. Scale invariance across 24 orders of magnitude.
    let base = CovarianceMatrix::from_flat(
        3,
        vec![
            1.0, 0.9, 0.9, //
            0.9, 1.0, -0.8, //
            0.9, -0.8, 1.0,
        ],
    )
    .unwrap();
    assert!(cholesky_lower(&base).is_err());

    let proj_unit = project_psd_jacobi(&base, 1.0e-6).unwrap();
    assert!(cholesky_lower(&proj_unit).is_ok());

    for scale in [1.0e-12_f64, 1.0e12_f64] {
        let scaled_data: Vec<f64> = base.data.iter().map(|&x| x * scale).collect();
        let scaled = CovarianceMatrix::from_flat(3, scaled_data).unwrap();
        let proj_scaled = project_psd_jacobi(&scaled, 1.0e-6 * scale).unwrap();
        assert!(cholesky_lower(&proj_scaled).is_ok());
        for (a, b) in proj_unit.data.iter().zip(proj_scaled.data.iter()) {
            let diff = (a * scale - b).abs();
            assert!(
                diff <= 1.0e-10 * scale,
                "scale {scale}: mismatch {diff} (unit*scale={}, scaled={b})",
                a * scale
            );
        }
    }

    // Zero matrix edge case.
    let zero = CovarianceMatrix::from_flat(3, vec![0.0; 9]).unwrap();
    let proj_zero = project_psd_jacobi(&zero, 1.0e-5).unwrap();
    for i in 0..3 {
        for j in 0..3 {
            let expected = if i == j { 1.0e-5 } else { 0.0 };
            assert!((proj_zero.get(i, j) - expected).abs() <= 1e-15);
        }
    }

    // 2. Indefinite n=64 matrix scaling (`f_analytics_scaling`).
    let n = 64_usize;
    let mut s = 11_u64;
    let b: Vec<f64> = (0..n * n).map(|_| lcg_f64(&mut s)).collect();
    let mut data = vec![0.0_f64; n * n];
    for i in 0..n {
        for j in i..n {
            let mut acc = 0.0;
            for k in 0..n {
                acc += b[i * n + k] * b[j * n + k];
            }
            let v = if i == j { acc } else { acc * 1.5 };
            data[i * n + j] = v;
            data[j * n + i] = v;
        }
    }
    let m = CovarianceMatrix::from_flat(n, data).unwrap();
    let t0 = std::time::Instant::now();
    let proj_64 = project_psd_jacobi(&m, 1.0e-8).unwrap();
    assert!(cholesky_lower(&proj_64).is_ok());
    assert!(
        t0.elapsed().as_secs_f64() < 1.0,
        "project_psd_jacobi(n=64) took {:?}",
        t0.elapsed()
    );

    // 3. Ledoit-Wolf estimators produce exact symmetric PD outputs matching full-matrix reference.
    let t_lw = 30_usize;
    let n_lw = 6_usize;
    let mut s_lw = 99_u64;
    let rets_lw: Vec<f64> = (0..t_lw * n_lw)
        .map(|_| lcg_f64(&mut s_lw) * 0.03)
        .collect();
    let (lw_id, d_id) = ledoit_wolf_scaled_identity(&rets_lw, t_lw, n_lw).unwrap();
    let (lw_cc, d_cc, _) = ledoit_wolf_constant_correlation(&rets_lw, t_lw, n_lw).unwrap();
    assert!((0.0..=1.0).contains(&d_id));
    assert!((0.0..=1.0).contains(&d_cc));
    assert!(cholesky_lower(&lw_id).is_ok());
    assert!(cholesky_lower(&lw_cc).is_ok());
    for i in 0..n_lw {
        for j in (i + 1)..n_lw {
            assert_eq!(lw_id.get(i, j).to_bits(), lw_id.get(j, i).to_bits());
            assert_eq!(lw_cc.get(i, j).to_bits(), lw_cc.get(j, i).to_bits());
        }
    }
}

/// Issue #190: `compute_drawdown_metrics` must return `Err(AnalyticsError::NonFiniteResult)`
/// instead of `Ok` with `inf` or silently masked `0.0` when annualization or ratios overflow.
#[test]
fn issue190_drawdown_nonfinite_annualization_and_ratios_return_error() {
    // Exact issue #190 reproduction: 2^(10000 / 2) overflows f64.
    let err_repro = compute_drawdown_metrics(&[1.0, 0.5, 2.0], 10_000.0).unwrap_err();
    assert!(
        matches!(err_repro, AnalyticsError::NonFiniteResult(_)),
        "expected NonFiniteResult on #190 reproduction, got {err_repro:?}"
    );

    // Extreme finite periods_per_year = f64::MAX must not underflow ann_years to 0.0 and mask CAGR as 0.0.
    let err_max_dd = compute_drawdown_metrics(&[1.0, 0.5, 2.0], f64::MAX).unwrap_err();
    assert!(
        matches!(err_max_dd, AnalyticsError::NonFiniteResult(_)),
        "expected NonFiniteResult with periods_per_year=f64::MAX and drawdown, got {err_max_dd:?}"
    );

    let err_max_mono = compute_drawdown_metrics(&[1.0, 2.0], f64::MAX).unwrap_err();
    assert!(
        matches!(err_max_mono, AnalyticsError::NonFiniteResult(_)),
        "expected NonFiniteResult with periods_per_year=f64::MAX on monotone growth, got {err_max_mono:?}"
    );

    // Extreme finite equity ratio overflow (1e200 / 1e-200 = +inf).
    let err_ratio = compute_drawdown_metrics(&[1.0e-200, 5.0e-201, 1.0e200], 1.0).unwrap_err();
    assert!(
        matches!(err_ratio, AnalyticsError::NonFiniteResult(_)),
        "expected NonFiniteResult on total_ratio overflow, got {err_ratio:?}"
    );

    // Finite CAGR with tiny max_drawdown overflowing calmar_ratio (cagr / max_dd == inf).
    let err_calmar = compute_drawdown_metrics(&[1.0, 1.0 - 1.0e-15, 1.0e300], 2.0).unwrap_err();
    assert!(
        matches!(err_calmar, AnalyticsError::NonFiniteResult(_)),
        "expected NonFiniteResult on Calmar ratio overflow, got {err_calmar:?}"
    );

    // Separate case where calmar_ratio is finite while sterling_ratio overflows (cagr / ulcer_index == inf).
    let dd_small = 1.0_f64 - (1.0_f64 - 1.0e-15_f64);
    let ulcer_small = (dd_small * dd_small / 4.0_f64).sqrt();
    let cagr_finite = 1.5e293_f64 - 1.0_f64;
    assert!((cagr_finite / dd_small).is_finite());
    assert!(!(cagr_finite / ulcer_small).is_finite());
    let err_sterling =
        compute_drawdown_metrics(&[1.0, 1.0 - 1.0e-15, 1.0, 1.5e293], 3.0).unwrap_err();
    assert!(
        matches!(err_sterling, AnalyticsError::NonFiniteResult(_)),
        "expected NonFiniteResult on Sterling ratio overflow, got {err_sterling:?}"
    );
}

/// Issue #190: verify ordinary finite drawdown metrics and flat/monotone zero-drawdown cases
/// remain unchanged.
#[test]
fn issue190_drawdown_ordinary_finite_cases_preserved() {
    // Positive return with drawdown.
    let pos = compute_drawdown_metrics(&[100.0, 110.0, 99.0, 105.0, 121.0], 252.0).unwrap();
    assert!((pos.max_drawdown - 0.10).abs() <= 1e-12);
    assert_eq!(pos.max_drawdown_duration, 2);
    assert!(pos.ulcer_index.is_finite() && pos.ulcer_index > 0.0);
    let calmar_pos = pos.calmar_ratio.expect("calmar_ratio should be Some");
    let sterling_pos = pos.sterling_ratio.expect("sterling_ratio should be Some");
    assert!(calmar_pos.is_finite() && calmar_pos > 0.0);
    assert!(sterling_pos.is_finite() && sterling_pos > 0.0);

    // Negative return with drawdown -> finite negative Calmar and Sterling ratios.
    let neg = compute_drawdown_metrics(&[100.0, 80.0, 90.0], 252.0).unwrap();
    assert!((neg.max_drawdown - 0.20).abs() <= 1e-12);
    assert_eq!(neg.max_drawdown_duration, 2);
    assert!(neg.ulcer_index.is_finite() && neg.ulcer_index > 0.0);
    let calmar_neg = neg.calmar_ratio.expect("calmar_ratio should be Some");
    let sterling_neg = neg.sterling_ratio.expect("sterling_ratio should be Some");
    assert!(calmar_neg.is_finite() && calmar_neg < 0.0);
    assert!(sterling_neg.is_finite() && sterling_neg < 0.0);

    // Zero drawdown monotone rising.
    let rising = compute_drawdown_metrics(&[100.0, 105.0, 110.0], 252.0).unwrap();
    assert_eq!(rising.max_drawdown, 0.0);
    assert_eq!(rising.max_drawdown_duration, 0);
    assert_eq!(rising.ulcer_index, 0.0);
    assert_eq!(rising.calmar_ratio, None);
    assert_eq!(rising.sterling_ratio, None);

    // Zero drawdown flat.
    let flat = compute_drawdown_metrics(&[100.0, 100.0, 100.0], 252.0).unwrap();
    assert_eq!(flat.max_drawdown, 0.0);
    assert_eq!(flat.max_drawdown_duration, 0);
    assert_eq!(flat.ulcer_index, 0.0);
    assert_eq!(flat.calmar_ratio, None);
    assert_eq!(flat.sterling_ratio, None);

    // Zero drawdown flat with extreme periods_per_year = f64::MAX (1.0^f64::MAX == 1.0 -> CAGR == 0.0).
    let flat_max = compute_drawdown_metrics(&[1.0, 1.0], f64::MAX).unwrap();
    assert_eq!(flat_max.max_drawdown, 0.0);
    assert_eq!(flat_max.max_drawdown_duration, 0);
    assert_eq!(flat_max.ulcer_index, 0.0);
    assert_eq!(flat_max.calmar_ratio, None);
    assert_eq!(flat_max.sterling_ratio, None);
}

/// Issue #196: `risk_parity_weights` must be invariant across extreme uniform covariance scales
/// `[1e-300, 1e+300]` without overflowing the coordinate discriminant or underflowing weights.
#[test]
fn issue196_risk_parity_scale_invariance_extreme_uniform_scales() {
    // Exact issue #196 reproduction: 1e200 * [[1.0, 0.5], [0.5, 1.0]] vs unit scale.
    let base_2x2 = CovarianceMatrix::from_flat(2, vec![1.0, 0.5, 0.5, 1.0]).unwrap();
    let w_base_2 = risk_parity_weights(&base_2x2, 200, 1e-10).unwrap();
    assert!((w_base_2[0] - 0.5).abs() <= 1e-9);
    assert!((w_base_2[1] - 0.5).abs() <= 1e-9);

    let scales = [
        1.0e-300_f64,
        1.0e-200,
        1.0e-100,
        1.0e-12,
        1.0,
        1.0e12,
        1.0e100,
        1.0e200,
        1.0e300,
    ];
    for &scale in &scales {
        let scaled_data: Vec<f64> = base_2x2.data.iter().map(|&x| x * scale).collect();
        let scaled = CovarianceMatrix::from_flat(2, scaled_data).unwrap();
        let w = risk_parity_weights(&scaled, 200, 1e-10)
            .unwrap_or_else(|e| panic!("scale {scale:e} failed: {e:?}"));
        assert_eq!(w.len(), 2);
        assert!(w.iter().all(|&wi| wi.is_finite() && wi > 0.0));
        assert!((w.iter().sum::<f64>() - 1.0).abs() <= 1e-12);
        assert!(
            (w[0] - 0.5).abs() <= 1e-9 && (w[1] - 0.5).abs() <= 1e-9,
            "scale {scale:e}: expected near [0.5, 0.5], got {w:?}"
        );
        assert!(
            (w[0] - w_base_2[0]).abs() <= 1e-12 && (w[1] - w_base_2[1]).abs() <= 1e-12,
            "scale {scale:e}: expected scale invariance vs {w_base_2:?}, got {w:?}"
        );
    }

    // Asymmetric-variance 3x3 correlated matrix scaled across [1e-300, 1e+300].
    let sigmas = [1.0_f64, 2.0, 3.0];
    let corr = [
        [1.0, 0.5, -0.2], //
        [0.5, 1.0, 0.3],  //
        [-0.2, 0.3, 1.0],
    ];
    let mut base_3x3_data = vec![0.0_f64; 9];
    for i in 0..3 {
        for j in 0..3 {
            base_3x3_data[i * 3 + j] = sigmas[i] * sigmas[j] * corr[i][j];
        }
    }
    let base_3x3 = CovarianceMatrix::from_flat(3, base_3x3_data).unwrap();
    let w_ref = risk_parity_weights(&base_3x3, 400, 1e-12).unwrap();
    assert!((w_ref.iter().sum::<f64>() - 1.0).abs() <= 1e-12);

    // Check true ERC on the reference matrix.
    let sw_ref = base_3x3.mat_vec_mul(&w_ref).unwrap();
    let port_var_ref = base_3x3.portfolio_variance(&w_ref).unwrap();
    for i in 0..3 {
        let rc_frac = (w_ref[i] * sw_ref[i]) / port_var_ref;
        assert!(
            (rc_frac - 1.0 / 3.0).abs() <= 1e-11,
            "asset {i} risk contribution fraction {rc_frac} != 1/3"
        );
    }

    for &scale in &scales {
        let scaled_data: Vec<f64> = base_3x3.data.iter().map(|&x| x * scale).collect();
        let scaled = CovarianceMatrix::from_flat(3, scaled_data).unwrap();
        let w = risk_parity_weights(&scaled, 400, 1e-12)
            .unwrap_or_else(|e| panic!("3x3 scale {scale:e} failed: {e:?}"));
        assert!(w.iter().all(|&wi| wi.is_finite() && wi > 0.0));
        assert!((w.iter().sum::<f64>() - 1.0).abs() <= 1e-12);
        for (i, (&wi, &wi_ref)) in w.iter().zip(w_ref.iter()).enumerate() {
            assert!(
                (wi - wi_ref).abs() <= 1e-12,
                "3x3 scale {scale:e} asset {i}: got {wi}, expected {wi_ref}"
            );
        }
    }
}

/// Issue #196: `risk_parity_weights` handles disparate diagonal scales spanning many orders of
/// magnitude without overflow/underflow and preserves equal risk contributions.
#[test]
fn issue196_risk_parity_disparate_diagonal_scales() {
    // 1. Moderately disparate variances [1e-8, 1.0, 1e4] (12 orders of magnitude).
    let sigmas = [1.0e-4_f64, 1.0, 1.0e2];
    let corr = [
        [1.0, 0.4, -0.25], //
        [0.4, 1.0, 0.5],   //
        [-0.25, 0.5, 1.0],
    ];
    let mut data = vec![0.0_f64; 9];
    for i in 0..3 {
        for j in 0..3 {
            data[i * 3 + j] = sigmas[i] * sigmas[j] * corr[i][j];
        }
    }
    let cov = CovarianceMatrix::from_flat(3, data).unwrap();
    let w = risk_parity_weights(&cov, 500, 1e-12).unwrap();
    assert!(w.iter().all(|&wi| wi.is_finite() && wi > 0.0));
    assert!((w.iter().sum::<f64>() - 1.0).abs() <= 1e-12);

    let sw = cov.mat_vec_mul(&w).unwrap();
    let port_var = cov.portfolio_variance(&w).unwrap();
    for i in 0..3 {
        let rc_frac = (w[i] * sw[i]) / port_var;
        assert!(
            (rc_frac - 1.0 / 3.0).abs() <= 1e-10,
            "disparate asset {i} risk contribution {rc_frac} != 1/3"
        );
    }

    // Uniform scaling of the disparate matrix preserves weights.
    for scale in [1.0e-200_f64, 1.0e-100, 1.0e100, 1.0e200] {
        let scaled =
            CovarianceMatrix::from_flat(3, cov.data.iter().map(|&x| x * scale).collect()).unwrap();
        let w_scaled = risk_parity_weights(&scaled, 500, 1e-12).unwrap();
        for i in 0..3 {
            assert!(
                (w_scaled[i] - w[i]).abs() <= 1e-12,
                "disparate scale {scale:e} asset {i}: {} != {}",
                w_scaled[i],
                w[i]
            );
        }
    }

    // 2. Extreme disparate variances [1e-200, 1.0, 1e200] (400 orders of magnitude).
    let extreme_sigmas = [1.0e-100_f64, 1.0, 1.0e100];
    let extreme_corr = [
        [1.0, 0.3, -0.2], //
        [0.3, 1.0, 0.4],  //
        [-0.2, 0.4, 1.0],
    ];
    let mut ext_data = vec![0.0_f64; 9];
    let mut corr_data = vec![0.0_f64; 9];
    for i in 0..3 {
        for j in 0..3 {
            corr_data[i * 3 + j] = extreme_corr[i][j];
            ext_data[i * 3 + j] = extreme_sigmas[i] * extreme_sigmas[j] * extreme_corr[i][j];
        }
    }
    let ext_cov = CovarianceMatrix::from_flat(3, ext_data).unwrap();
    let corr_cov = CovarianceMatrix::from_flat(3, corr_data).unwrap();
    let w_ext = risk_parity_weights(&ext_cov, 500, 1e-12).unwrap();
    let w_corr = risk_parity_weights(&corr_cov, 500, 1e-12).unwrap();

    assert!(w_ext.iter().all(|&wi| wi.is_finite() && wi > 0.0));
    assert!((w_ext.iter().sum::<f64>() - 1.0).abs() <= 1e-12);
    // Relative to asset 0, w_ext[i] / w_ext[0] must equal (w_corr[i] / s_i) / (w_corr[0] / s_0).
    for i in 0..3 {
        let expected_ratio = (w_corr[i] / w_corr[0]) * (extreme_sigmas[0] / extreme_sigmas[i]);
        let actual_ratio = w_ext[i] / w_ext[0];
        let rel_err = (actual_ratio - expected_ratio).abs() / expected_ratio;
        assert!(
            rel_err <= 1e-12,
            "extreme disparate ratio {i}: got {actual_ratio:e}, expected {expected_ratio:e}"
        );
    }

    // Re-scaling the 400-order-of-magnitude matrix by 1e-50 and 1e50 leaves weights unchanged.
    for scale in [1.0e-50_f64, 1.0e50] {
        let rescaled =
            CovarianceMatrix::from_flat(3, ext_cov.data.iter().map(|&x| x * scale).collect())
                .unwrap();
        let w_rescaled = risk_parity_weights(&rescaled, 500, 1e-12).unwrap();
        for i in 0..3 {
            let tol_i = 1e-12 * w_ext[i].max(1e-300);
            assert!(
                (w_rescaled[i] - w_ext[i]).abs() <= tol_i,
                "extreme disparate scale {scale:e} asset {i}: {} != {}",
                w_rescaled[i],
                w_ext[i]
            );
        }
    }
}

/// Issue #196: `risk_parity_weights` retains typed errors for zero/negative variances,
/// invalid solver parameters, genuine nonconvergence, and grossly non-PSD inputs.
#[test]
fn issue196_risk_parity_preserves_error_handling() {
    // Zero diagonal variance -> NotPositiveDefinite.
    let zero_diag = CovarianceMatrix::from_flat(2, vec![0.0, 0.0, 0.0, 1.0]).unwrap();
    assert!(matches!(
        risk_parity_weights(&zero_diag, 200, 1e-10),
        Err(AnalyticsError::NotPositiveDefinite(_))
    ));

    // Negative diagonal variance (constructed directly) -> NotPositiveDefinite.
    let neg_diag = CovarianceMatrix {
        dim: 2,
        data: vec![-1.0, 0.0, 0.0, 1.0],
    };
    assert!(matches!(
        risk_parity_weights(&neg_diag, 200, 1e-10),
        Err(AnalyticsError::NotPositiveDefinite(_))
    ));

    // Invalid parameters -> InvalidInput.
    let valid = CovarianceMatrix::from_flat(2, vec![1.0, 0.5, 0.5, 1.0]).unwrap();
    assert!(matches!(
        risk_parity_weights(&valid, 0, 1e-10),
        Err(AnalyticsError::InvalidInput(_))
    ));
    for bad_tol in [0.0, -1e-6, f64::NAN, f64::INFINITY] {
        assert!(matches!(
            risk_parity_weights(&valid, 200, bad_tol),
            Err(AnalyticsError::InvalidInput(_))
        ));
    }

    // Genuine nonconvergence -> ConvergenceFailed (3x3 asymmetric PD since 2x2 solves in closed form).
    let asym_3x3 = CovarianceMatrix::from_flat(
        3,
        vec![
            1.0, 0.8, 0.1, //
            0.8, 1.0, 0.5, //
            0.1, 0.5, 1.0,
        ],
    )
    .unwrap();
    assert!(matches!(
        risk_parity_weights(&asym_3x3, 1, 1e-12),
        Err(AnalyticsError::ConvergenceFailed(_))
    ));
    let neg_corr = CovarianceMatrix::from_flat(2, vec![1.0, -1.0, -1.0, 1.0]).unwrap();
    assert!(matches!(
        risk_parity_weights(&neg_corr, 200, 1e-10),
        Err(AnalyticsError::ConvergenceFailed(_))
    ));

    // Grossly non-PSD inputs causing correlation or discriminant overflow -> NotPositiveDefinite.
    let overflow_corr = CovarianceMatrix {
        dim: 2,
        data: vec![1.0e-300, -1.0e100, -1.0e100, 1.0e-300],
    };
    assert!(matches!(
        risk_parity_weights(&overflow_corr, 200, 1e-10),
        Err(AnalyticsError::NotPositiveDefinite(_))
    ));

    let overflow_disc = CovarianceMatrix {
        dim: 2,
        data: vec![1.0, -1.0e100, -1.0e100, 1.0],
    };
    assert!(matches!(
        risk_parity_weights(&overflow_disc, 200, 1e-10),
        Err(AnalyticsError::NotPositiveDefinite(_))
    ));
}

/// Issue #201: `risk_parity_weights` rejects impossible pairwise correlations (`|r_ij| > 1`)
/// and 3x3+ indefinite correlation matrices whose pairwise correlations all lie in `[-1, 1]`.
#[test]
fn issue201_risk_parity_rejects_impossible_correlations_and_indefinite_matrices() {
    // Exact issue #201 reproducer: [[1, 2], [2, 1]] (r = 2.0, eigenvalues 3 and -1).
    let repro = CovarianceMatrix::from_flat(2, vec![1.0, 2.0, 2.0, 1.0]).unwrap();
    assert!(matches!(
        risk_parity_weights(&repro, 200, 1e-10),
        Err(AnalyticsError::NotPositiveDefinite(_))
    ));

    // Scaled variants and negative impossible correlation [[1, -2], [-2, 1]].
    for scale in [1.0e-200_f64, 1.0, 1.0e200] {
        let pos_bad = CovarianceMatrix::from_flat(
            2,
            vec![1.0 * scale, 2.0 * scale, 2.0 * scale, 1.0 * scale],
        )
        .unwrap();
        assert!(
            matches!(
                risk_parity_weights(&pos_bad, 200, 1e-10),
                Err(AnalyticsError::NotPositiveDefinite(_))
            ),
            "scale {scale:e}: expected NotPositiveDefinite for [[1, 2], [2, 1]]"
        );

        let neg_bad = CovarianceMatrix::from_flat(
            2,
            vec![1.0 * scale, -2.0 * scale, -2.0 * scale, 1.0 * scale],
        )
        .unwrap();
        assert!(
            matches!(
                risk_parity_weights(&neg_bad, 200, 1e-10),
                Err(AnalyticsError::NotPositiveDefinite(_))
            ),
            "scale {scale:e}: expected NotPositiveDefinite for [[1, -2], [-2, 1]]"
        );
    }

    // Just outside CORR_BOUND_TOL = 1e-12 -> rejected as NotPositiveDefinite.
    let just_over =
        CovarianceMatrix::from_flat(2, vec![1.0, 1.0 + 1.0e-11, 1.0 + 1.0e-11, 1.0]).unwrap();
    assert!(matches!(
        risk_parity_weights(&just_over, 200, 1e-10),
        Err(AnalyticsError::NotPositiveDefinite(_))
    ));
    let just_under =
        CovarianceMatrix::from_flat(2, vec![1.0, -1.0 - 1.0e-11, -1.0 - 1.0e-11, 1.0]).unwrap();
    assert!(matches!(
        risk_parity_weights(&just_under, 200, 1e-10),
        Err(AnalyticsError::NotPositiveDefinite(_))
    ));

    // 3x3 impossible correlation matrix with all pairwise |r_ij| <= 1:
    // [[1, 0.9, 0.9], [0.9, 1, -0.9], [0.9, -0.9, 1]] (min eigenvalue = -0.8).
    let indef_3x3_base = [
        1.0, 0.9, 0.9, //
        0.9, 1.0, -0.9, //
        0.9, -0.9, 1.0,
    ];
    for scale in [1.0e-200_f64, 1.0, 1.0e200] {
        let data: Vec<f64> = indef_3x3_base.iter().map(|&v| v * scale).collect();
        let indef = CovarianceMatrix::from_flat(3, data).unwrap();
        assert!(
            matches!(
                risk_parity_weights(&indef, 200, 1e-10),
                Err(AnalyticsError::NotPositiveDefinite(_))
            ),
            "3x3 indef scale {scale:e}: expected NotPositiveDefinite"
        );
    }
}

/// Issue #201: `risk_parity_weights` accepts valid high-correlation PD/PSD inputs and
/// ULP-rounded boundary correlations within `1e-12`, returning finite normalized ERC weights.
#[test]
fn issue201_risk_parity_accepts_valid_high_correlation_and_boundary_psd() {
    // 1. High correlation r = 0.999999 for 2x2 and 3x3 (including asymmetric sigmas).
    let corr_2x2_hi = CovarianceMatrix::from_flat(2, vec![1.0, 0.999_999, 0.999_999, 1.0]).unwrap();
    let w2 = risk_parity_weights(&corr_2x2_hi, 400, 1e-12).unwrap();
    assert!(w2.iter().all(|&wi| wi.is_finite() && wi > 0.0));
    assert!((w2.iter().sum::<f64>() - 1.0).abs() <= 1e-12);
    assert!((w2[0] - 0.5).abs() <= 1e-10 && (w2[1] - 0.5).abs() <= 1e-10);

    let sigmas = [1.0_f64, 2.0, 4.0];
    let mut hi_3x3_data = vec![0.0_f64; 9];
    for i in 0..3 {
        for j in 0..3 {
            let r = if i == j { 1.0 } else { 0.999_999 };
            hi_3x3_data[i * 3 + j] = sigmas[i] * sigmas[j] * r;
        }
    }
    let hi_3x3 = CovarianceMatrix::from_flat(3, hi_3x3_data).unwrap();
    let w3 = risk_parity_weights(&hi_3x3, 400, 1e-12).unwrap();
    assert!(w3.iter().all(|&wi| wi.is_finite() && wi > 0.0));
    assert!((w3.iter().sum::<f64>() - 1.0).abs() <= 1e-12);
    let sw3 = hi_3x3.mat_vec_mul(&w3).unwrap();
    let pvar3 = hi_3x3.portfolio_variance(&w3).unwrap();
    for i in 0..3 {
        assert!(((w3[i] * sw3[i]) / pvar3 - 1.0 / 3.0).abs() <= 1e-10);
    }

    // 2. Valid rank-1 singular PSD matrices (r = 1.0) for 2x2 and 3x3.
    let rank1_2x2 = CovarianceMatrix::from_flat(2, vec![1.0; 4]).unwrap();
    let wr1_2 = risk_parity_weights(&rank1_2x2, 400, 1e-12).unwrap();
    assert!((wr1_2.iter().sum::<f64>() - 1.0).abs() <= 1e-12);
    assert!((wr1_2[0] - 0.5).abs() <= 1e-10 && (wr1_2[1] - 0.5).abs() <= 1e-10);

    let rank1_3x3 = CovarianceMatrix::from_flat(3, vec![1.0; 9]).unwrap();
    let wr1_3 = risk_parity_weights(&rank1_3x3, 400, 1e-12).unwrap();
    assert!((wr1_3.iter().sum::<f64>() - 1.0).abs() <= 1e-12);
    for &wi in &wr1_3 {
        assert!((wi - 1.0 / 3.0).abs() <= 1e-10);
    }

    // Valid rank-2 singular PSD 3x3 matrix: R = B * B^T where B = [[1,0],[0,1],[s,s]], s = sqrt(0.5).
    let s = std::f64::consts::FRAC_1_SQRT_2;
    let rank2_3x3 = CovarianceMatrix::from_flat(
        3,
        vec![
            1.0, 0.0, s, //
            0.0, 1.0, s, //
            s, s, 1.0,
        ],
    )
    .unwrap();
    let wr2_3 = risk_parity_weights(&rank2_3x3, 400, 1e-12).unwrap();
    assert!(wr2_3.iter().all(|&wi| wi.is_finite() && wi > 0.0));
    assert!((wr2_3.iter().sum::<f64>() - 1.0).abs() <= 1e-12);

    // 3. Near-boundary ULP-rounded 1.0 + 1e-14 scaled by 1e200 and 1e-200.
    let eps_corr = 1.0 + 1.0e-14;
    for scale in [1.0e-200_f64, 1.0, 1.0e200] {
        let boundary_2 =
            CovarianceMatrix::from_flat(2, vec![scale, eps_corr * scale, eps_corr * scale, scale])
                .unwrap();
        let wb2 = risk_parity_weights(&boundary_2, 400, 1e-12).unwrap();
        assert!(wb2.iter().all(|&wi| wi.is_finite() && wi > 0.0));
        assert!((wb2.iter().sum::<f64>() - 1.0).abs() <= 1e-12);
        assert!((wb2[0] - 0.5).abs() <= 1e-10 && (wb2[1] - 0.5).abs() <= 1e-10);

        let boundary_3 = CovarianceMatrix::from_flat(
            3,
            vec![
                scale,
                eps_corr * scale,
                eps_corr * scale,
                eps_corr * scale,
                scale,
                eps_corr * scale,
                eps_corr * scale,
                eps_corr * scale,
                scale,
            ],
        )
        .unwrap();
        let wb3 = risk_parity_weights(&boundary_3, 400, 1e-12).unwrap();
        assert!(wb3.iter().all(|&wi| wi.is_finite() && wi > 0.0));
        assert!((wb3.iter().sum::<f64>() - 1.0).abs() <= 1e-12);
        for &wi in &wb3 {
            assert!((wi - 1.0 / 3.0).abs() <= 1e-10);
        }
    }

    // Near-boundary -1.0 - 1e-14 is clamped to -1.0 (not rejected as NotPositiveDefinite) and
    // hits the same ConvergenceFailed path as [[1, -1], [-1, 1]].
    let boundary_neg =
        CovarianceMatrix::from_flat(2, vec![1.0, -1.0 - 1.0e-14, -1.0 - 1.0e-14, 1.0]).unwrap();
    assert!(matches!(
        risk_parity_weights(&boundary_neg, 200, 1e-10),
        Err(AnalyticsError::ConvergenceFailed(_))
    ));
}

/// Issue #201: Measure pairwise correlation bound-check cost vs shifted Cholesky PSD-check
/// cost and full `risk_parity_weights` solver cost for `n = 2, 10, 50` (run with
/// `cargo test --release --all-features --test pr_analytics_fixes -- --nocapture`).
#[test]
fn issue201_risk_parity_cholesky_vs_pairwise_timing() {
    let iters: usize = if cfg!(debug_assertions) { 200 } else { 20_000 };

    for n in [2_usize, 10, 50] {
        // Construct a well-conditioned PD equicorrelation matrix with varied diagonal scales.
        let mut data = vec![0.0_f64; n * n];
        let sigmas: Vec<f64> = (0..n).map(|i| 0.5 + 0.05 * (i as f64)).collect();
        for i in 0..n {
            for j in 0..n {
                let r = if i == j { 1.0 } else { 0.35 };
                data[i * n + j] = sigmas[i] * sigmas[j] * r;
            }
        }
        let cov = CovarianceMatrix::from_flat(n, data).unwrap();

        // 1. Pairwise correlation normalization + bound check only.
        let t_pair_start = std::time::Instant::now();
        for _ in 0..iters {
            let mut s = vec![0.0_f64; n];
            for (i, si) in s.iter_mut().enumerate() {
                *si = libm::sqrt(cov.get(i, i));
            }
            let mut corr = vec![0.0_f64; n * n];
            for i in 0..n {
                for j in 0..n {
                    let mut r_ij = if i == j {
                        1.0
                    } else {
                        (cov.get(i, j) / s[i]) / s[j]
                    };
                    if i != j {
                        assert!(r_ij.is_finite() && r_ij.abs() <= 1.0 + 1.0e-12);
                        if r_ij.abs() > 1.0 {
                            r_ij = r_ij.clamp(-1.0, 1.0);
                        }
                    }
                    corr[i * n + j] = r_ij;
                }
            }
            std::hint::black_box(corr);
        }
        let pair_ns = t_pair_start.elapsed().as_nanos() as f64 / iters as f64;

        // 2. Pairwise check + shifted Cholesky PSD check (for n >= 3).
        let t_chol_start = std::time::Instant::now();
        for _ in 0..iters {
            let mut s = vec![0.0_f64; n];
            for (i, si) in s.iter_mut().enumerate() {
                *si = libm::sqrt(cov.get(i, i));
            }
            let mut corr = vec![0.0_f64; n * n];
            for i in 0..n {
                for j in 0..n {
                    let mut r_ij = if i == j {
                        1.0
                    } else {
                        (cov.get(i, j) / s[i]) / s[j]
                    };
                    if i != j {
                        assert!(r_ij.is_finite() && r_ij.abs() <= 1.0 + 1.0e-12);
                        if r_ij.abs() > 1.0 {
                            r_ij = r_ij.clamp(-1.0, 1.0);
                        }
                    }
                    corr[i * n + j] = r_ij;
                }
            }
            if n >= 3 {
                let mut l = vec![0.0_f64; n * n];
                for i in 0..n {
                    let mut row_norm_sq = 0.0_f64;
                    for j in 0..i {
                        let mut sum = 0.0_f64;
                        for k in 0..j {
                            sum += l[i * n + k] * l[j * n + k];
                        }
                        let l_ij = (corr[i * n + j] - sum) / l[j * n + j];
                        l[i * n + j] = l_ij;
                        row_norm_sq += l_ij * l_ij;
                    }
                    let diag = (1.0 + 1.0e-12) - row_norm_sq;
                    assert!(diag.is_finite() && diag > 0.0);
                    l[i * n + i] = libm::sqrt(diag);
                }
                std::hint::black_box(l);
            }
            std::hint::black_box(corr);
        }
        let pair_plus_chol_ns = t_chol_start.elapsed().as_nanos() as f64 / iters as f64;

        // 3. Full risk_parity_weights call.
        let t_full_start = std::time::Instant::now();
        for _ in 0..iters {
            let w = risk_parity_weights(std::hint::black_box(&cov), 200, 1e-10).unwrap();
            std::hint::black_box(w);
        }
        let full_ns = t_full_start.elapsed().as_nanos() as f64 / iters as f64;
        let chol_overhead_ns = (pair_plus_chol_ns - pair_ns).max(0.0);

        println!(
            "[issue201 timing n={n:2} iters={iters}] pairwise={pair_ns:.1} ns, pairwise+cholesky={pair_plus_chol_ns:.1} ns, cholesky_overhead={chol_overhead_ns:.1} ns, full_risk_parity={full_ns:.1} ns"
        );
    }
}

/// Issue #209 (R23-10): `CovarianceMatrix::from_flat` symmetry check must be scale-invariant
/// so sub-unit matrices (`1e-11`, `1e-100`) cannot bypass validation via a `1.0 + ...` floor.
#[test]
fn issue209_covariance_from_flat_rejects_small_scale_asymmetry() {
    assert!(matches!(
        CovarianceMatrix::from_flat(2, vec![1.0e-11, 0.9e-11, -0.9e-11, 1.0e-11]),
        Err(AnalyticsError::InvalidInput(_))
    ));
    assert!(matches!(
        CovarianceMatrix::from_flat(2, vec![1.0e-100, 0.9e-100, -0.9e-100, 1.0e-100]),
        Err(AnalyticsError::InvalidInput(_))
    ));
    assert!(matches!(
        CovarianceMatrix::from_flat(2, vec![1.0e-200, 0.9e-200, -0.9e-200, 1.0e-200]),
        Err(AnalyticsError::InvalidInput(_))
    ));

    // Exact symmetric small-scale matrices remain accepted.
    assert!(CovarianceMatrix::from_flat(2, vec![1.0e-11, 0.9e-11, 0.9e-11, 1.0e-11]).is_ok());
    assert!(CovarianceMatrix::from_flat(2, vec![1.0e-100, 0.9e-100, 0.9e-100, 1.0e-100]).is_ok());
}

/// Issue #209 (R23-10): Asymmetric `CovarianceMatrix` struct literals (valid PSD lower triangle,
/// non-PSD upper triangle) and their transposes are both rejected with `InvalidInput` across
/// all analytics consumers.
#[test]
fn issue209_asymmetric_struct_literal_and_transpose_rejected_by_all_consumers() {
    // Lower triangle is strictly diagonally dominant (valid PD); upper triangle is non-PSD.
    let asym_data = [
        1.0, 0.95, 0.95, //
        0.2, 1.0, -0.95, //
        0.1, 0.3, 1.0,
    ];
    let mut asym_t_data = [0.0_f64; 9];
    for i in 0..3 {
        for j in 0..3 {
            asym_t_data[j * 3 + i] = asym_data[i * 3 + j];
        }
    }

    for scale in [1.0_f64, 1.0e-100_f64] {
        for raw in [asym_data, asym_t_data] {
            let cov = CovarianceMatrix {
                dim: 3,
                data: raw.iter().map(|&v| v * scale).collect(),
            };
            assert!(matches!(
                risk_parity_weights(&cov, 200, 1e-10),
                Err(AnalyticsError::InvalidInput(_))
            ));
            assert!(matches!(
                kelly_weights(&[0.05, 0.05, 0.05], &cov, 0.5),
                Err(AnalyticsError::InvalidInput(_))
            ));
            assert!(matches!(
                cholesky_lower(&cov),
                Err(AnalyticsError::InvalidInput(_))
            ));
            assert!(matches!(
                project_psd_jacobi(&cov, 1e-6),
                Err(AnalyticsError::InvalidInput(_))
            ));
            assert!(matches!(
                cov.portfolio_variance(&[0.4, 0.3, 0.3]),
                Err(AnalyticsError::InvalidInput(_))
            ));
            assert!(matches!(
                cov.mat_vec_mul(&[0.4, 0.3, 0.3]),
                Err(AnalyticsError::InvalidInput(_))
            ));
            assert!(matches!(
                parametric_var_es(&[0.01, 0.01, 0.01], &cov, &[0.4, 0.3, 0.3], 0.99),
                Err(AnalyticsError::InvalidInput(_))
            ));
            assert!(matches!(
                monte_carlo_var_es(
                    &[0.01, 0.01, 0.01],
                    &cov,
                    &[0.4, 0.3, 0.3],
                    100,
                    0.99,
                    7,
                    None
                ),
                Err(AnalyticsError::InvalidInput(_))
            ));
        }
    }
}

/// Issue #209 / #219: `risk_parity_weights` shares `CovarianceMatrix::validate_matrix` (`1e-10`
/// relative symmetry tolerance) rather than a stricter `1e-12` correlation symmetry threshold,
/// accepting small asymmetries (`1e-13`, `1e-11`) while rejecting `2e-10` with `InvalidInput`,
/// and returning bit-identical weights for `A` and `A^T`.
#[test]
fn issue209_risk_parity_correlation_symmetry_threshold_and_transpose_invariance() {
    let sigmas = [1.0_f64, 2.0, 4.0];
    let base_corr = [
        [1.0, 0.4, -0.2], //
        [0.4, 1.0, 0.3],  //
        [-0.2, 0.3, 1.0],
    ];

    let build_pair = |eps_corr: f64, scale: f64| -> (CovarianceMatrix, CovarianceMatrix) {
        let mut a = vec![0.0_f64; 9];
        let mut a_t = vec![0.0_f64; 9];
        for i in 0..3 {
            for j in 0..3 {
                a[i * 3 + j] = sigmas[i] * sigmas[j] * base_corr[i][j] * scale;
            }
        }
        a[1] = sigmas[0] * sigmas[1] * (base_corr[0][1] + eps_corr) * scale;
        for i in 0..3 {
            for j in 0..3 {
                a_t[j * 3 + i] = a[i * 3 + j];
            }
        }
        (
            CovarianceMatrix { dim: 3, data: a },
            CovarianceMatrix { dim: 3, data: a_t },
        )
    };

    for scale in [1.0_f64, 1.0e-100_f64] {
        // 2e-10 correlation asymmetry exceeds validate_matrix's 1e-10 relative bound and is
        // rejected consistently by from_flat and risk_parity_weights as InvalidInput.
        let (a_bad, at_bad) = build_pair(2.0e-10, scale);
        assert!(matches!(
            CovarianceMatrix::from_flat(3, a_bad.data.clone()),
            Err(AnalyticsError::InvalidInput(_))
        ));
        assert!(matches!(
            risk_parity_weights(&a_bad, 400, 1e-12),
            Err(AnalyticsError::InvalidInput(_))
        ));
        assert!(matches!(
            risk_parity_weights(&at_bad, 400, 1e-12),
            Err(AnalyticsError::InvalidInput(_))
        ));

        // Relative asymmetries within 1e-10 (1e-11 and 1e-13) succeed consistently across
        // from_flat and risk_parity_weights with bit-identical weights for A and A^T.
        for eps in [1.0e-11_f64, 1.0e-13] {
            let (a_ok, at_ok) = build_pair(eps, scale);
            assert!(CovarianceMatrix::from_flat(3, a_ok.data.clone()).is_ok());
            assert!(CovarianceMatrix::from_flat(3, at_ok.data.clone()).is_ok());
            let w_a = risk_parity_weights(&a_ok, 400, 1e-12).unwrap();
            let w_at = risk_parity_weights(&at_ok, 400, 1e-12).unwrap();
            assert_eq!(w_a.len(), 3);
            assert!((w_a.iter().sum::<f64>() - 1.0).abs() <= 1e-12);
            for i in 0..3 {
                assert_eq!(
                    w_a[i].to_bits(),
                    w_at[i].to_bits(),
                    "scale {scale:e} eps {eps:e} asset {i}: A and A^T weights must be bit-identical"
                );
            }
        }
    }
}

/// Issue #212 (R23-N06): Damped Spinu (2013) log-barrier Newton solver converges within
/// `max_iters = 64` at `tol = 1e-9` on ill-conditioned positive definite equicorrelation
/// and heterogeneous-variance books.
#[test]
fn issue212_risk_parity_spinu_newton_ill_conditioned_pd() {
    let assert_erc = |cov: &CovarianceMatrix, label: &str| {
        let w = risk_parity_weights(cov, 64, 1.0e-9)
            .unwrap_or_else(|e| panic!("{label}: expected convergence within 64 iters, got {e:?}"));
        let n = cov.dim;
        let target = 1.0 / (n as f64);
        assert_eq!(w.len(), n);
        assert!(
            w.iter().all(|&wi| wi.is_finite() && wi > 0.0),
            "{label}: weights must be strictly positive finite: {w:?}"
        );
        assert!(
            (w.iter().sum::<f64>() - 1.0).abs() <= 1.0e-12,
            "{label}: weights must sum to 1"
        );
        let sw = cov.mat_vec_mul(&w).unwrap();
        let port_var = cov.portfolio_variance(&w).unwrap();
        assert!(
            port_var.is_finite() && port_var > 0.0,
            "{label}: port_var={port_var}"
        );
        for i in 0..n {
            let rc_frac = (w[i] * sw[i]) / port_var;
            assert!(
                (rc_frac - target).abs() <= 1.0e-8,
                "{label}: asset {i} risk contribution {rc_frac} != {target}"
            );
        }
        w
    };

    // 1. 2-asset near-singular PD matrices: rho in {-0.999, -0.9999, -0.99999}.
    for rho in [-0.999_f64, -0.9999, -0.99999] {
        let cov = CovarianceMatrix::from_flat(2, vec![1.0, rho, rho, 1.0]).unwrap();
        let w = assert_erc(&cov, &format!("2x2 rho={rho}"));
        assert!((w[0] - 0.5).abs() <= 1.0e-9 && (w[1] - 0.5).abs() <= 1.0e-9);

        // Heterogeneous variances spanning 6 orders of magnitude.
        let sigmas = [1.0e-3_f64, 1.0e3];
        let het = CovarianceMatrix::from_flat(
            2,
            vec![
                sigmas[0] * sigmas[0],
                sigmas[0] * sigmas[1] * rho,
                sigmas[0] * sigmas[1] * rho,
                sigmas[1] * sigmas[1],
            ],
        )
        .unwrap();
        assert_erc(&het, &format!("2x2 het rho={rho}"));
    }

    // 2. 3-asset equicorrelation near -1/2 boundary: rho = -0.5 + 1e-5 and -0.5 + 1e-6.
    for eps in [1.0e-5_f64, 1.0e-6] {
        let rho = -0.5 + eps;
        let mut unit_data = vec![0.0_f64; 9];
        let mut het_data = vec![0.0_f64; 9];
        let sigmas = [1.0e-2_f64, 1.0, 1.0e2];
        for i in 0..3 {
            for j in 0..3 {
                let r = if i == j { 1.0 } else { rho };
                unit_data[i * 3 + j] = r;
                het_data[i * 3 + j] = sigmas[i] * sigmas[j] * r;
            }
        }
        let unit_cov = CovarianceMatrix::from_flat(3, unit_data).unwrap();
        let w_u = assert_erc(&unit_cov, &format!("3x3 equicorr eps={eps:e}"));
        for &wi in &w_u {
            assert!((wi - 1.0 / 3.0).abs() <= 1.0e-9);
        }

        let het_cov = CovarianceMatrix::from_flat(3, het_data).unwrap();
        assert_erc(&het_cov, &format!("3x3 het equicorr eps={eps:e}"));
    }

    // 3. 10-asset equicorrelation near -1/9 boundary: rho = -1/9 + 1e-5.
    {
        let n = 10_usize;
        let rho = -1.0 / 9.0 + 1.0e-5;
        let mut unit_data = vec![0.0_f64; n * n];
        let mut het_data = vec![0.0_f64; n * n];
        let sigmas: Vec<f64> = (0..n).map(|i| 10.0_f64.powi((i as i32) - 4)).collect();
        for i in 0..n {
            for j in 0..n {
                let r = if i == j { 1.0 } else { rho };
                unit_data[i * n + j] = r;
                het_data[i * n + j] = sigmas[i] * sigmas[j] * r;
            }
        }
        let unit_cov = CovarianceMatrix::from_flat(n, unit_data).unwrap();
        let w_u = assert_erc(&unit_cov, "10x10 equicorr");
        for &wi in &w_u {
            assert!((wi - 0.1).abs() <= 1.0e-9);
        }

        let het_cov = CovarianceMatrix::from_flat(n, het_data).unwrap();
        assert_erc(&het_cov, "10x10 het equicorr");
    }

    // 4. Valid PD 3x3 matrix where initial iterate z_0 = 1/sqrt(3) has negative (R z_0)_0.
    {
        let neg_rc_init = CovarianceMatrix::from_flat(
            3,
            vec![
                1.0, -0.7, -0.7, //
                -0.7, 1.0, 0.1, //
                -0.7, 0.1, 1.0,
            ],
        )
        .unwrap();
        assert_erc(&neg_rc_init, "3x3 neg initial rc_0");
    }
}

/// Issue #212 (R23-N06): Degenerate PSD inputs admitting no strictly positive equal-risk
/// solution exit early with `ConvergenceFailed` even when `max_iters = 1_000_000`.
#[test]
fn issue212_risk_parity_degenerate_psd_early_exit() {
    let huge_iters = 1_000_000_usize;
    let t_start = std::time::Instant::now();

    // 2x2 fully anti-correlated rank-1 PSD: [[1, -1], [-1, 1]].
    let deg_2x2 = CovarianceMatrix::from_flat(2, vec![1.0, -1.0, -1.0, 1.0]).unwrap();
    assert!(matches!(
        risk_parity_weights(&deg_2x2, huge_iters, 1.0e-10),
        Err(AnalyticsError::ConvergenceFailed(_))
    ));

    // Scaled / heterogeneous-variance 2x2 anti-correlated PSD.
    let deg_2x2_het = CovarianceMatrix::from_flat(2, vec![1.0, -100.0, -100.0, 10_000.0]).unwrap();
    assert!(matches!(
        risk_parity_weights(&deg_2x2_het, huge_iters, 1.0e-10),
        Err(AnalyticsError::ConvergenceFailed(_))
    ));

    // 3x3 block degenerate PSD: [[1, -1, 0], [-1, 1, 0], [0, 0, 1]].
    let deg_3x3_block = CovarianceMatrix::from_flat(
        3,
        vec![
            1.0, -1.0, 0.0, //
            -1.0, 1.0, 0.0, //
            0.0, 0.0, 1.0,
        ],
    )
    .unwrap();
    assert!(matches!(
        risk_parity_weights(&deg_3x3_block, huge_iters, 1.0e-10),
        Err(AnalyticsError::ConvergenceFailed(_))
    ));

    // 3x3 rank-1 PSD with non-uniform positive null vector [1, 2, 1]: [1, -1, 1]^T * [1, -1, 1].
    let deg_3x3_nonuniform = CovarianceMatrix::from_flat(
        3,
        vec![
            1.0, -1.0, 1.0, //
            -1.0, 1.0, -1.0, //
            1.0, -1.0, 1.0,
        ],
    )
    .unwrap();
    assert!(matches!(
        risk_parity_weights(&deg_3x3_nonuniform, huge_iters, 1.0e-10),
        Err(AnalyticsError::ConvergenceFailed(_))
    ));

    let elapsed = t_start.elapsed();
    assert!(
        elapsed.as_secs_f64() < 1.0,
        "degenerate PSD early exit took too long: {elapsed:?}"
    );
}

/// Issue #219: `CovarianceMatrix::from_flat`, `portfolio_variance`, `parametric_var_es`,
/// and `risk_parity_weights` agree on symmetry acceptance across relative asymmetries
/// `5e-12, 2e-11, 5e-11, 9e-11` at scales `1e-4, 1.0, 1e4` (plus `[[1, 0.5], [0.5*(1+1e-11), 1]]`),
/// and reject `2e-10` consistently, including across 64x64 cache-blocked tiles on large matrices.
#[test]
fn issue219_symmetry_consistency_across_analytics_apis() {
    let check_all_ok = |dim: usize, raw: Vec<f64>, label: &str| {
        let cov = CovarianceMatrix::from_flat(dim, raw)
            .unwrap_or_else(|e| panic!("{label}: from_flat failed: {e:?}"));
        let w = vec![1.0 / (dim as f64); dim];
        let mu = vec![0.001_f64; dim];
        let var = cov
            .portfolio_variance(&w)
            .unwrap_or_else(|e| panic!("{label}: portfolio_variance failed: {e:?}"));
        assert!(var > 0.0 && var.is_finite());
        let report = parametric_var_es(&mu, &cov, &w, 0.99)
            .unwrap_or_else(|e| panic!("{label}: parametric_var_es failed: {e:?}"));
        assert!(report.var.is_finite() && report.expected_shortfall >= report.var);
        let rp = risk_parity_weights(&cov, 200, 1e-10)
            .unwrap_or_else(|e| panic!("{label}: risk_parity_weights failed: {e:?}"));
        assert_eq!(rp.len(), dim);
        assert!((rp.iter().sum::<f64>() - 1.0).abs() <= 1e-12);
    };

    for scale in [1.0e-4_f64, 1.0, 1.0e4] {
        // Explicit #219 scenario: [[1, 0.5], [0.5 * (1 + 1e-11), 1]] scaled.
        check_all_ok(
            2,
            vec![
                1.0 * scale,
                0.5 * scale,
                0.5 * (1.0 + 1.0e-11) * scale,
                1.0 * scale,
            ],
            &format!("explicit 2x2 scale={scale:e}"),
        );

        for rel_asym in [5.0e-12_f64, 2.0e-11, 5.0e-11, 9.0e-11] {
            check_all_ok(
                2,
                vec![
                    1.0 * scale,
                    0.5 * scale,
                    (0.5 + rel_asym) * scale,
                    1.0 * scale,
                ],
                &format!("rel_asym={rel_asym:e} scale={scale:e}"),
            );
        }

        // Above 1e-10 relative threshold -> all consumers reject with InvalidInput.
        let bad_data = vec![
            1.0 * scale,
            0.5 * scale,
            (0.5 + 2.0e-10) * scale,
            1.0 * scale,
        ];
        assert!(matches!(
            CovarianceMatrix::from_flat(2, bad_data.clone()),
            Err(AnalyticsError::InvalidInput(_))
        ));
        let bad_cov = CovarianceMatrix {
            dim: 2,
            data: bad_data,
        };
        assert!(matches!(
            bad_cov.portfolio_variance(&[0.5, 0.5]),
            Err(AnalyticsError::InvalidInput(_))
        ));
        assert!(matches!(
            parametric_var_es(&[0.0, 0.0], &bad_cov, &[0.5, 0.5], 0.99),
            Err(AnalyticsError::InvalidInput(_))
        ));
        assert!(matches!(
            risk_parity_weights(&bad_cov, 200, 1e-10),
            Err(AnalyticsError::InvalidInput(_))
        ));
    }

    // Verify 64x64 blocked symmetry check detects off-diagonal block asymmetry on n = 200.
    let n = 200_usize;
    let mut big = vec![0.0_f64; n * n];
    for i in 0..n {
        for j in 0..n {
            big[i * n + j] = if i == j { 1.0 } else { 0.1 };
        }
    }
    let big_ok = CovarianceMatrix::from_flat(n, big.clone()).unwrap();
    let w_big = vec![1.0 / (n as f64); n];
    let mu_big = vec![0.0; n];
    let rep_big = parametric_var_es(&mu_big, &big_ok, &w_big, 0.95).unwrap();
    assert!(
        (rep_big.portfolio_vol * rep_big.portfolio_vol
            - big_ok.portfolio_variance(&w_big).unwrap())
        .abs()
            <= 1e-12
    );

    // Inject > 1e-10 asymmetry into an off-diagonal 64x64 tile (row 10, col 130).
    big[10 * n + 130] += 1.0e-9;
    assert!(matches!(
        CovarianceMatrix::from_flat(n, big.clone()),
        Err(AnalyticsError::InvalidInput(_))
    ));
    let big_bad = CovarianceMatrix { dim: n, data: big };
    assert!(matches!(
        big_bad.portfolio_variance(&w_big),
        Err(AnalyticsError::InvalidInput(_))
    ));
    assert!(matches!(
        big_bad.mat_vec_mul(&w_big),
        Err(AnalyticsError::InvalidInput(_))
    ));
    assert!(matches!(
        parametric_var_es(&mu_big, &big_bad, &w_big, 0.95),
        Err(AnalyticsError::InvalidInput(_))
    ));
}

/// Issue #219: Edge cases for fused zero-allocation symmetry validation (`dim == 1`, symmetric
/// non-finite `+inf`, asymmetric `NaN`/`+inf`, and exact quadratic-form / `Sigma * w` values under
/// tolerated `1e-11` asymmetry).
#[test]
fn issue219_fused_symmetry_edge_cases_and_tolerated_asymmetry_values() {
    // 1. dim == 1 non-finite diagonal rejected across all entry points.
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(
            CovarianceMatrix::from_flat(1, vec![bad]),
            Err(AnalyticsError::InvalidInput(_))
        ));
        let bad_1 = CovarianceMatrix {
            dim: 1,
            data: vec![bad],
        };
        assert!(matches!(
            bad_1.portfolio_variance(&[1.0]),
            Err(AnalyticsError::InvalidInput(_))
        ));
        assert!(matches!(
            bad_1.mat_vec_mul(&[1.0]),
            Err(AnalyticsError::InvalidInput(_))
        ));
        assert!(matches!(
            parametric_var_es(&[0.0], &bad_1, &[1.0], 0.99),
            Err(AnalyticsError::InvalidInput(_))
        ));
    }

    // 2. Symmetric non-finite (+inf == +inf) off-diagonal and asymmetric (NaN, inf) rejected.
    for (a, b) in [
        (f64::INFINITY, f64::INFINITY),
        (f64::NEG_INFINITY, f64::NEG_INFINITY),
        (f64::NAN, f64::NAN),
        (f64::INFINITY, 0.1),
        (0.1, f64::NAN),
    ] {
        assert!(matches!(
            CovarianceMatrix::from_flat(2, vec![1.0, a, b, 1.0]),
            Err(AnalyticsError::InvalidInput(_))
        ));
        let cov = CovarianceMatrix {
            dim: 2,
            data: vec![1.0, a, b, 1.0],
        };
        assert!(matches!(
            cov.portfolio_variance(&[0.5, 0.5]),
            Err(AnalyticsError::InvalidInput(_))
        ));
        assert!(matches!(
            cov.mat_vec_mul(&[0.5, 0.5]),
            Err(AnalyticsError::InvalidInput(_))
        ));
        assert!(matches!(
            parametric_var_es(&[0.0, 0.0], &cov, &[0.5, 0.5], 0.99),
            Err(AnalyticsError::InvalidInput(_))
        ));
    }

    // 3. Tolerated asymmetry (1e-11) computes exact w^T Sigma w and Sigma * w.
    let a01 = 0.5_f64;
    let a10 = 0.5_f64 * (1.0 + 1.0e-11);
    let cov = CovarianceMatrix::from_flat(2, vec![1.0, a01, a10, 2.0]).unwrap();
    let w = [0.3_f64, 0.7];
    let mu = [0.01_f64, 0.02];

    let expected_sw0 = 1.0 * w[0] + a01 * w[1];
    let expected_sw1 = a10 * w[0] + 2.0 * w[1];
    let expected_var = w[0] * expected_sw0 + w[1] * expected_sw1;

    let pv = cov.portfolio_variance(&w).unwrap();
    assert!((pv - expected_var).abs() <= 1.0e-15);

    let sw = cov.mat_vec_mul(&w).unwrap();
    assert!((sw[0] - expected_sw0).abs() <= 1.0e-15);
    assert!((sw[1] - expected_sw1).abs() <= 1.0e-15);

    let rep = parametric_var_es(&mu, &cov, &w, 0.99).unwrap();
    assert!((rep.portfolio_vol * rep.portfolio_vol - expected_var).abs() <= 1.0e-15);
    assert!((rep.component_var.iter().sum::<f64>() - rep.var).abs() <= 1.0e-14);
}

/// Issue #219: Release performance regression guard for fused `portfolio_variance` and
/// `parametric_var_es` at `n = 100, 400` against an unvalidated `w^T Sigma w` baseline.
#[test]
fn issue219_fused_portfolio_variance_and_parametric_var_release_perf() {
    #[inline(never)]
    fn naive_unvalidated_quad(data: &[f64], weights: &[f64], n: usize) -> f64 {
        let mut total = 0.0_f64;
        for i in 0..n {
            let row = &data[i * n..(i + 1) * n];
            let mut row_dot = 0.0_f64;
            for j in 0..n {
                row_dot += row[j] * weights[j];
            }
            total += weights[i] * row_dot;
        }
        total
    }

    for (n, iters) in [(100_usize, 10_000_usize), (400_usize, 500_usize)] {
        let effective_iters = if cfg!(debug_assertions) {
            (iters / 200).max(5)
        } else {
            iters
        };
        let rounds = if cfg!(debug_assertions) {
            1_usize
        } else {
            11_usize
        };

        let mut data = vec![0.0_f64; n * n];
        for i in 0..n {
            for j in i..n {
                let v = if i == j {
                    0.04 + 0.001 * ((i % 13) as f64)
                } else {
                    0.002 + 0.0001 * (((i + j) % 7) as f64)
                };
                data[i * n + j] = v;
                data[j * n + i] = v;
            }
        }
        let cov = CovarianceMatrix::from_flat(n, data.clone()).unwrap();
        // Issue #243: 100% 1-ulp perturbed (rounded) covariance storage accepted within 1e-10 tol.
        let mut data_ulp = data;
        for i in 0..n {
            for j in (i + 1)..n {
                let v = data_ulp[j * n + i];
                data_ulp[j * n + i] = f64::from_bits(v.to_bits() + 1);
            }
        }
        let cov_ulp = CovarianceMatrix::from_flat(n, data_ulp).unwrap();
        let w: Vec<f64> = (0..n)
            .map(|i| 1.0 / (n as f64) + 1e-4 * (i as f64))
            .collect();
        let mu = vec![0.001_f64; n];

        // Warmup.
        std::hint::black_box(naive_unvalidated_quad(&cov.data, &w, n));
        std::hint::black_box(cov.portfolio_variance(&w).unwrap());
        std::hint::black_box(cov_ulp.portfolio_variance(&w).unwrap());
        std::hint::black_box(parametric_var_es(&mu, &cov, &w, 0.99).unwrap());
        std::hint::black_box(parametric_var_es(&mu, &cov_ulp, &w, 0.99).unwrap());

        let mut base_samples = Vec::with_capacity(rounds);
        let mut pv_samples = Vec::with_capacity(rounds);
        let mut pv_ulp_samples = Vec::with_capacity(rounds);
        let mut pvar_samples = Vec::with_capacity(rounds);
        let mut pvar_ulp_samples = Vec::with_capacity(rounds);
        let mut pv_ratios = Vec::with_capacity(rounds);
        let mut pv_ulp_ratios = Vec::with_capacity(rounds);
        let mut pvar_ratios = Vec::with_capacity(rounds);
        let mut pvar_ulp_ratios = Vec::with_capacity(rounds);

        for iter in 0..rounds {
            let (base_ns, pv_ns, pv_ulp_ns, pvar_ns, pvar_ulp_ns) = if (iter & 1) == 0 {
                let t_base = std::time::Instant::now();
                for _ in 0..effective_iters {
                    let q = naive_unvalidated_quad(
                        std::hint::black_box(&cov.data),
                        std::hint::black_box(&w),
                        n,
                    );
                    std::hint::black_box(q);
                }
                let b_ns = (t_base.elapsed().as_nanos() as f64 / effective_iters as f64).max(1.0);

                let t_pv = std::time::Instant::now();
                for _ in 0..effective_iters {
                    let q = std::hint::black_box(&cov)
                        .portfolio_variance(std::hint::black_box(&w))
                        .unwrap();
                    std::hint::black_box(q);
                }
                let p_ns = t_pv.elapsed().as_nanos() as f64 / effective_iters as f64;

                let t_pv_ulp = std::time::Instant::now();
                for _ in 0..effective_iters {
                    let q = std::hint::black_box(&cov_ulp)
                        .portfolio_variance(std::hint::black_box(&w))
                        .unwrap();
                    std::hint::black_box(q);
                }
                let p_ulp_ns = t_pv_ulp.elapsed().as_nanos() as f64 / effective_iters as f64;

                let t_pvar = std::time::Instant::now();
                for _ in 0..effective_iters {
                    let rep = parametric_var_es(
                        std::hint::black_box(&mu),
                        std::hint::black_box(&cov),
                        std::hint::black_box(&w),
                        0.99,
                    )
                    .unwrap();
                    std::hint::black_box(rep);
                }
                let pv_es_ns = t_pvar.elapsed().as_nanos() as f64 / effective_iters as f64;

                let t_pvar_ulp = std::time::Instant::now();
                for _ in 0..effective_iters {
                    let rep = parametric_var_es(
                        std::hint::black_box(&mu),
                        std::hint::black_box(&cov_ulp),
                        std::hint::black_box(&w),
                        0.99,
                    )
                    .unwrap();
                    std::hint::black_box(rep);
                }
                let pv_es_ulp_ns = t_pvar_ulp.elapsed().as_nanos() as f64 / effective_iters as f64;
                (b_ns, p_ns, p_ulp_ns, pv_es_ns, pv_es_ulp_ns)
            } else {
                let t_pvar_ulp = std::time::Instant::now();
                for _ in 0..effective_iters {
                    let rep = parametric_var_es(
                        std::hint::black_box(&mu),
                        std::hint::black_box(&cov_ulp),
                        std::hint::black_box(&w),
                        0.99,
                    )
                    .unwrap();
                    std::hint::black_box(rep);
                }
                let pv_es_ulp_ns = t_pvar_ulp.elapsed().as_nanos() as f64 / effective_iters as f64;

                let t_pvar = std::time::Instant::now();
                for _ in 0..effective_iters {
                    let rep = parametric_var_es(
                        std::hint::black_box(&mu),
                        std::hint::black_box(&cov),
                        std::hint::black_box(&w),
                        0.99,
                    )
                    .unwrap();
                    std::hint::black_box(rep);
                }
                let pv_es_ns = t_pvar.elapsed().as_nanos() as f64 / effective_iters as f64;

                let t_pv_ulp = std::time::Instant::now();
                for _ in 0..effective_iters {
                    let q = std::hint::black_box(&cov_ulp)
                        .portfolio_variance(std::hint::black_box(&w))
                        .unwrap();
                    std::hint::black_box(q);
                }
                let p_ulp_ns = t_pv_ulp.elapsed().as_nanos() as f64 / effective_iters as f64;

                let t_pv = std::time::Instant::now();
                for _ in 0..effective_iters {
                    let q = std::hint::black_box(&cov)
                        .portfolio_variance(std::hint::black_box(&w))
                        .unwrap();
                    std::hint::black_box(q);
                }
                let p_ns = t_pv.elapsed().as_nanos() as f64 / effective_iters as f64;

                let t_base = std::time::Instant::now();
                for _ in 0..effective_iters {
                    let q = naive_unvalidated_quad(
                        std::hint::black_box(&cov.data),
                        std::hint::black_box(&w),
                        n,
                    );
                    std::hint::black_box(q);
                }
                let b_ns = (t_base.elapsed().as_nanos() as f64 / effective_iters as f64).max(1.0);
                (b_ns, p_ns, p_ulp_ns, pv_es_ns, pv_es_ulp_ns)
            };

            base_samples.push(base_ns);
            pv_samples.push(pv_ns);
            pv_ulp_samples.push(pv_ulp_ns);
            pvar_samples.push(pvar_ns);
            pvar_ulp_samples.push(pvar_ulp_ns);
            pv_ratios.push(pv_ns / base_ns);
            pv_ulp_ratios.push(pv_ulp_ns / pv_ns.max(1.0));
            pvar_ratios.push(pvar_ns / base_ns);
            pvar_ulp_ratios.push(pvar_ulp_ns / pvar_ns.max(1.0));
        }

        base_samples.sort_by(f64::total_cmp);
        pv_samples.sort_by(f64::total_cmp);
        pv_ulp_samples.sort_by(f64::total_cmp);
        pvar_samples.sort_by(f64::total_cmp);
        pvar_ulp_samples.sort_by(f64::total_cmp);
        pv_ratios.sort_by(f64::total_cmp);
        pv_ulp_ratios.sort_by(f64::total_cmp);
        pvar_ratios.sort_by(f64::total_cmp);
        pvar_ulp_ratios.sort_by(f64::total_cmp);
        let med = rounds / 2;
        let med_base_ns = base_samples[med];
        let med_pv_ns = pv_samples[med];
        let med_pv_ulp_ns = pv_ulp_samples[med];
        let med_pvar_ns = pvar_samples[med];
        let med_pvar_ulp_ns = pvar_ulp_samples[med];
        let pv_ratio = pv_ratios[med];
        let pv_ulp_ratio = pv_ulp_ratios[med];
        let pvar_ratio = pvar_ratios[med];
        let pvar_ulp_ratio = pvar_ulp_ratios[med];
        println!(
            "[issue219 perf n={n:3} iters={effective_iters}] naive_quad={med_base_ns:.1} ns, portfolio_variance={med_pv_ns:.1} ns ({pv_ratio:.2}x), pv_ulp100={med_pv_ulp_ns:.1} ns ({pv_ulp_ratio:.2}x sym), parametric_var_es={med_pvar_ns:.1} ns ({pvar_ratio:.2}x), pvar_ulp100={med_pvar_ulp_ns:.1} ns ({pvar_ulp_ratio:.2}x sym)"
        );

        // Measured paired-median distributions vs unvalidated naive loop after #250 fix
        // (`mat_vec_mul_and_quad_into` sliced block inner loop, stack `sigma_w` for `n <= 256`,
        // and hardware `f64::sqrt` replacing ~101 `libm::sqrt` calls in `parametric_var_es`):
        // - arm64: portfolio_variance 0.88x..1.25x, parametric_var_es 0.96x..1.47x
        // - x86_64 (pre-fix R27-02 on swarmer03): portfolio_variance 1.31x..1.34x,
        //   parametric_var_es 2.97x..3.08x (14.2 us vs 6.2 us from `libm::sqrt` + heap alloc);
        //   post-fix removes ~7-8 us of software sqrt + heap alloc + bounds-check overhead.
        // Bounds <= 2.25x (portfolio_variance) and <= 2.60x (parametric_var_es) pass reliably on
        // both architectures while catching two-pass check_symmetry + mat_vec_mul regressions.
        if !cfg!(debug_assertions) {
            assert!(
                pv_ratio <= 2.25,
                "n={n}: portfolio_variance paired median ({med_pv_ns:.1} ns) exceeded 2.25x naive baseline ({med_base_ns:.1} ns): {pv_ratio:.2}x"
            );
            assert!(
                pvar_ratio <= 2.60,
                "n={n}: parametric_var_es paired median ({med_pvar_ns:.1} ns) exceeded 2.60x naive baseline ({med_base_ns:.1} ns): {pvar_ratio:.2}x"
            );
            assert!(
                pv_ulp_ratio <= 1.30,
                "n={n}: portfolio_variance ulp100% ({med_pv_ulp_ns:.1} ns) exceeded 1.30x symmetric ({med_pv_ns:.1} ns): {pv_ulp_ratio:.2}x"
            );
            assert!(
                pvar_ulp_ratio <= 1.30,
                "n={n}: parametric_var_es ulp100% ({med_pvar_ulp_ns:.1} ns) exceeded 1.30x symmetric ({med_pvar_ns:.1} ns): {pvar_ulp_ratio:.2}x"
            );
        }
    }
}

/// Issue #250: Verify IEEE-754 hardware `f64::sqrt` matches `libm::sqrt` bit-for-bit across
/// finite `x >= 0.0` edge values and `parametric_var_es` variance inputs (positive + zero).
#[test]
fn issue250_hardware_sqrt_matches_libm_bit_for_bit() {
    let edge_values = [
        0.0_f64,
        -0.0_f64,
        f64::from_bits(1),
        1.0e-310_f64,
        f64::MIN_POSITIVE,
        0.25_f64,
        0.5_f64,
        1.0_f64,
        2.0_f64,
        3.0_f64,
        1.0e-16_f64,
        1.0e16_f64,
        1.0e150_f64,
        1.0e-150_f64,
        f64::MAX,
    ];
    for &x in &edge_values {
        assert_eq!(
            x.sqrt().to_bits(),
            libm::sqrt(x).to_bits(),
            "sqrt bit mismatch at edge value {x:e}"
        );
    }

    let mut state = 0x5EED_0250_u64;
    for _ in 0..1_000 {
        let u = lcg_f64(&mut state).abs() + 1e-12;
        let scaled = u * 1.0e6;
        assert_eq!(scaled.sqrt().to_bits(), libm::sqrt(scaled).to_bits());
        let tiny = u * 1.0e-308;
        assert_eq!(tiny.sqrt().to_bits(), libm::sqrt(tiny).to_bits());
    }

    // Cross-check `parametric_var_es` for both n <= 256 (stack buffer) and n > 256 (heap fallback).
    for n in [1_usize, 100, 256, 257] {
        let mut data = vec![0.0_f64; n * n];
        for i in 0..n {
            for j in i..n {
                let v = if i == j {
                    0.04 + 0.001 * ((i % 7) as f64)
                } else {
                    0.001
                };
                data[i * n + j] = v;
                data[j * n + i] = v;
            }
        }
        let cov = CovarianceMatrix::from_flat(n, data).unwrap();
        let w: Vec<f64> = (0..n)
            .map(|i| {
                if n > 1 && i % 5 == 0 {
                    0.0
                } else {
                    1.0 / (n as f64)
                }
            })
            .collect();
        let mu = vec![0.001_f64; n];
        let rep = parametric_var_es(&mu, &cov, &w, 0.99).unwrap();
        let sigma_w = cov.mat_vec_mul(&w).unwrap();
        let mut port_var_mv = 0.0_f64;
        for i in 0..n {
            port_var_mv += w[i] * sigma_w[i];
        }
        assert_eq!(
            rep.portfolio_vol.to_bits(),
            libm::sqrt(port_var_mv).to_bits(),
            "n={n}: portfolio_vol bits must match libm::sqrt(w^T (Sigma w))"
        );
        // Also check sub_v -> sub_vol bit-for-bit via incremental_var for i=0 (where w[0]=0 when n>1).
        if n > 1 {
            assert_eq!(rep.incremental_var[0], 0.0);
        }
    }
}

/// Issue #218: Ill-conditioned `n = 2`, equicorrelation `n = 3, 10, 50` (`eps = 1e-7..1e-14`),
/// and random ill-conditioned spectra (`lmin = 1e-8..1e-14`) either converge accurately to ERC
/// or fail fast via stagnation / line-search exit in well under 100 iterations even when
/// `max_iters = 1_000_000`.
#[test]
fn issue218_risk_parity_ill_conditioned_and_stagnation_fast_exit() {
    let verify_erc_or_fast_fail = |cov: &CovarianceMatrix,
                                   max_iters: usize,
                                   tol: f64,
                                   expected_weights: Option<&[f64]>,
                                   rc_eval_tol: f64,
                                   label: &str| {
        let n = cov.dim;
        let target = 1.0 / (n as f64);
        match risk_parity_weights(cov, max_iters, tol) {
            Ok(w) => {
                assert_eq!(w.len(), n, "{label}: length mismatch");
                assert!(
                    w.iter().all(|&wi| wi.is_finite() && wi > 0.0),
                    "{label}: weights must be strictly positive finite"
                );
                assert!(
                    (w.iter().sum::<f64>() - 1.0).abs() <= 1.0e-12,
                    "{label}: weights must sum to 1"
                );
                if let Some(exp_w) = expected_weights {
                    for (i, (&wi, &ewi)) in w.iter().zip(exp_w.iter()).enumerate() {
                        assert!(
                            (wi - ewi).abs() <= 1.0e-6,
                            "{label}: expected weight {ewi}, got w[{i}]={wi}"
                        );
                    }
                } else {
                    let sw = cov.mat_vec_mul(&w).unwrap();
                    let pvar = cov.portfolio_variance(&w).unwrap();
                    assert!(pvar.is_finite() && pvar > 0.0, "{label}: pvar={pvar}");
                    for i in 0..n {
                        let rc_frac = (w[i] * sw[i]) / pvar;
                        assert!(
                            (rc_frac - target).abs() <= rc_eval_tol,
                            "{label}: asset {i} rc_frac={rc_frac} != {target} (tol={rc_eval_tol:e})"
                        );
                    }
                }
            }
            Err(AnalyticsError::ConvergenceFailed(_)) => {}
            Err(other) => panic!("{label}: unexpected error {other:?}"),
        }
    };

    let t_start = std::time::Instant::now();
    let huge_iters = 1_000_000_usize;
    let tol = 1.0e-9_f64;

    // 1. n = 2 near-singular PD: rho = -(1 - eps) for eps in 1e-8..1e-13 (unit & heterogeneous).
    for eps in [1.0e-8_f64, 1.0e-9, 1.0e-10, 1.0e-11, 1.0e-12, 1.0e-13] {
        let rho = -(1.0 - eps);
        let unit = CovarianceMatrix::from_flat(2, vec![1.0, rho, rho, 1.0]).unwrap();
        verify_erc_or_fast_fail(
            &unit,
            huge_iters,
            tol,
            Some(&[0.5, 0.5]),
            1.0e-8,
            &format!("2x2 unit eps={eps:e}"),
        );

        let sig = [0.05_f64, 20.0];
        let inv_sum = 1.0 / sig[0] + 1.0 / sig[1];
        let het_exact = [(1.0 / sig[0]) / inv_sum, (1.0 / sig[1]) / inv_sum];
        let het = CovarianceMatrix::from_flat(
            2,
            vec![
                sig[0] * sig[0],
                sig[0] * sig[1] * rho,
                sig[0] * sig[1] * rho,
                sig[1] * sig[1],
            ],
        )
        .unwrap();
        verify_erc_or_fast_fail(
            &het,
            huge_iters,
            tol,
            Some(&het_exact),
            1.0e-4,
            &format!("2x2 het eps={eps:e}"),
        );
    }

    // 2. Equicorrelation n = 3, 10, 50 with eps = 1e-7..1e-14 (with huge max_iters to prove fast exit).
    for n in [3_usize, 10, 50] {
        let base_rho = -1.0 / ((n - 1) as f64);
        let eq_w = vec![1.0 / (n as f64); n];
        for eps in [1.0e-7_f64, 1.0e-8, 1.0e-10, 1.0e-12, 1.0e-14] {
            let rho = base_rho + eps;
            let mut unit_data = vec![0.0_f64; n * n];
            for i in 0..n {
                for j in 0..n {
                    unit_data[i * n + j] = if i == j { 1.0 } else { rho };
                }
            }
            let unit = CovarianceMatrix::from_flat(n, unit_data).unwrap();
            verify_erc_or_fast_fail(
                &unit,
                huge_iters,
                tol,
                Some(&eq_w),
                1.0e-8,
                &format!("equicorr n={n} unit eps={eps:e}"),
            );

            if n <= 10 {
                let mut het_data = vec![0.0_f64; n * n];
                let sigmas: Vec<f64> = (0..n).map(|i| 0.01 * 1.6_f64.powi(i as i32)).collect();
                for i in 0..n {
                    for j in 0..n {
                        let r = if i == j { 1.0 } else { rho };
                        het_data[i * n + j] = sigmas[i] * sigmas[j] * r;
                    }
                }
                let het = CovarianceMatrix::from_flat(n, het_data).unwrap();
                let rc_tol = (1.0e-13 / eps).max(1.0e-8);
                verify_erc_or_fast_fail(
                    &het,
                    huge_iters,
                    tol,
                    None,
                    rc_tol,
                    &format!("equicorr n={n} het eps={eps:e}"),
                );
            }
        }
    }

    // 3. Random ill-conditioned spectra (lmin = 1e-8..1e-14, vols spread 1e-2..1e2).
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    for n in [3_usize, 10, 30] {
        for lmin in [1.0e-8_f64, 1.0e-10, 1.0e-12, 1.0e-14] {
            // Build orthogonal Q via deterministic Givens sweeps on identity.
            let mut q = vec![0.0_f64; n * n];
            for i in 0..n {
                q[i * n + i] = 1.0;
            }
            for i in 0..n {
                for j in (i + 1)..n {
                    let angle = lcg_f64(&mut seed) * std::f64::consts::PI;
                    let c = angle.cos();
                    let s = angle.sin();
                    for k in 0..n {
                        let q_ki = q[k * n + i];
                        let q_kj = q[k * n + j];
                        q[k * n + i] = c * q_ki - s * q_kj;
                        q[k * n + j] = s * q_ki + c * q_kj;
                    }
                }
            }
            let eigs: Vec<f64> = (0..n)
                .map(|i| {
                    if i == 0 {
                        lmin
                    } else {
                        0.1 + (i as f64) / (n as f64)
                    }
                })
                .collect();
            let vols: Vec<f64> = (0..n)
                .map(|i| 10.0_f64.powf(-2.0 + 4.0 * (i as f64) / ((n - 1) as f64)))
                .collect();

            let mut mat = vec![0.0_f64; n * n];
            for i in 0..n {
                for j in i..n {
                    let mut sum = 0.0_f64;
                    for k in 0..n {
                        sum += q[i * n + k] * eigs[k] * q[j * n + k];
                    }
                    let val = vols[i] * vols[j] * sum;
                    mat[i * n + j] = val;
                    mat[j * n + i] = val;
                }
            }
            let cov = CovarianceMatrix::from_flat(n, mat).unwrap();
            let rc_tol = (1.0e-13 / lmin).max(1.0e-8);
            verify_erc_or_fast_fail(
                &cov,
                10_000,
                tol,
                None,
                rc_tol,
                &format!("random spectrum n={n} lmin={lmin:e}"),
            );
        }
    }

    let elapsed = t_start.elapsed();
    assert!(
        elapsed.as_secs_f64() < 5.0,
        "ill-conditioned suite took too long (expected fast convergence or early stall): {elapsed:?}"
    );
}

/// Issue #218: Large well-conditioned factor-model portfolios (`n = 100, 200`) converge
/// accurately via the O(n^2) CCD fast path without per-iteration O(n^3) Cholesky solves.
#[test]
fn issue218_risk_parity_large_well_conditioned_ccd_fast_path() {
    let mut seed = 0x517c_c1b7_2722_0a95_u64;
    for n in [100_usize, 200] {
        let k = 3_usize;
        let mut b = vec![0.0_f64; n * k];
        for v in &mut b {
            *v = lcg_f64(&mut seed) * 0.4;
        }
        let mut data = vec![0.0_f64; n * n];
        for i in 0..n {
            for j in i..n {
                let mut dot = 0.0_f64;
                for f in 0..k {
                    dot += b[i * k + f] * b[j * k + f];
                }
                if i == j {
                    dot += 0.04 + 0.02 * ((i % 7) as f64);
                }
                data[i * n + j] = dot;
                data[j * n + i] = dot;
            }
        }
        let cov = CovarianceMatrix::from_flat(n, data).unwrap();
        let t0 = std::time::Instant::now();
        let w = risk_parity_weights(&cov, 200, 1.0e-9).unwrap();
        let elapsed = t0.elapsed();

        assert_eq!(w.len(), n);
        assert!(w.iter().all(|&wi| wi.is_finite() && wi > 0.0));
        assert!((w.iter().sum::<f64>() - 1.0).abs() <= 1.0e-12);

        let sw = cov.mat_vec_mul(&w).unwrap();
        let pvar = cov.portfolio_variance(&w).unwrap();
        let target = 1.0 / (n as f64);
        for (i, (&wi, &swi)) in w.iter().zip(sw.iter()).enumerate() {
            let rc_frac = (wi * swi) / pvar;
            assert!(
                (rc_frac - target).abs() <= 1.0e-9,
                "n={n} asset {i}: rc_frac={rc_frac} != {target}"
            );
        }
        println!("[issue218 ccd fast path n={n}] elapsed={elapsed:?}");
    }
}

/// Issue #222: `risk_parity_weights` must not falsely report `"risk parity solver stalled"` on
/// well-conditioned positive definite inputs at tight tolerances (`tol = 1e-10 / 1e-12`).
#[test]
fn issue222_risk_parity_no_false_stall_on_well_conditioned_pd() {
    let assert_converged = |cov: &CovarianceMatrix, max_iters: usize, tol: f64, label: &str| {
        let w = risk_parity_weights(cov, max_iters, tol)
            .unwrap_or_else(|e| panic!("{label}: unexpected failure at tol={tol:e}: {e:?}"));
        let n = cov.dim;
        let target = 1.0 / (n as f64);
        assert_eq!(w.len(), n, "{label}: weight length mismatch");
        assert!(
            w.iter().all(|&wi| wi.is_finite() && wi > 0.0),
            "{label}: weights must be strictly positive finite: {w:?}"
        );
        assert!(
            (w.iter().sum::<f64>() - 1.0).abs() <= 1.0e-12,
            "{label}: weights must sum to 1"
        );
        let sw = cov.mat_vec_mul(&w).unwrap();
        let pvar = cov.portfolio_variance(&w).unwrap();
        assert!(
            pvar.is_finite() && pvar > 0.0,
            "{label}: invalid pvar={pvar}"
        );
        for i in 0..n {
            let rc_frac = (w[i] * sw[i]) / pvar;
            let rel_err = (rc_frac - target).abs();
            assert!(
                rel_err <= tol,
                "{label}: asset {i} rc_frac={rc_frac} target={target} rel_err={rel_err:e} > tol={tol:e}"
            );
        }
    };

    // 1. Exact n = 3 reproducer from issue #222.
    let repro = CovarianceMatrix::from_flat(
        3,
        vec![
            0.44051710610947964,
            0.5934469479102197,
            -0.05490451861445317,
            0.5934469479102197,
            0.8207866383239397,
            -0.07326097547143728,
            -0.05490451861445317,
            -0.07326097547143728,
            0.006884669623729026,
        ],
    )
    .unwrap();
    for (max_iters, tol) in [
        (100_usize, 1.0e-6_f64),
        (100, 1.0e-8),
        (10_000, 1.0e-9),
        (10_000, 1.0e-10),
        (10_000, 1.0e-12),
    ] {
        assert_converged(
            &repro,
            max_iters,
            tol,
            &format!("issue222 repro max_iters={max_iters} tol={tol:e}"),
        );
    }

    // 2. Deterministic 600-matrix PD sweep (n = 3..=12, condition numbers 1e2..1e4) at tol = 1e-10 and 1e-12.
    let mut seed = 0x2220_4242_cafe_babe_u64;
    for case_idx in 0..600_usize {
        let n = 3 + (case_idx % 10);
        let mut q = vec![0.0_f64; n * n];
        for i in 0..n {
            q[i * n + i] = 1.0;
        }
        for i in 0..n {
            for j in (i + 1)..n {
                let angle = lcg_f64(&mut seed) * std::f64::consts::PI;
                let c = angle.cos();
                let s = angle.sin();
                for k in 0..n {
                    let q_ki = q[k * n + i];
                    let q_kj = q[k * n + j];
                    q[k * n + i] = c * q_ki - s * q_kj;
                    q[k * n + j] = s * q_ki + c * q_kj;
                }
            }
        }

        let u_cond = lcg_f64(&mut seed) + 0.5;
        let cond = 10.0_f64.powf(2.0 + 2.0 * u_cond);
        let mut eigs = vec![0.0_f64; n];
        eigs[0] = 1.0 / cond;
        eigs[n - 1] = 1.0;
        for e in eigs.iter_mut().take(n - 1).skip(1) {
            let u_e = lcg_f64(&mut seed) + 0.5;
            *e = 10.0_f64.powf(-(2.0 + 2.0 * u_cond) * u_e);
        }

        let vols: Vec<f64> = (0..n)
            .map(|_| {
                let u_v = lcg_f64(&mut seed) + 0.5;
                10.0_f64.powf(-1.0 + 2.0 * u_v)
            })
            .collect();

        let mut data = vec![0.0_f64; n * n];
        for i in 0..n {
            for j in i..n {
                let mut dot = 0.0_f64;
                for k in 0..n {
                    dot += q[i * n + k] * eigs[k] * q[j * n + k];
                }
                let val = vols[i] * vols[j] * dot;
                data[i * n + j] = val;
                data[j * n + i] = val;
            }
        }
        let cov = CovarianceMatrix::from_flat(n, data).unwrap();
        for tol in [1.0e-10_f64, 1.0e-12] {
            assert_converged(
                &cov,
                10_000,
                tol,
                &format!("sweep case={case_idx} n={n} cond={cond:.1}"),
            );
        }
    }
}

/// Issue #218: 3-factor PD covariances (`Sigma = B B^T + D`) at `n = 100, 200, 400, 800`
/// converge accurately at `tol = 1e-9` via vectorized Cholesky and CCD headroom, while
/// ill-conditioned / near-singular / degenerate PSD cases still exit fast.
#[test]
fn issue218_risk_parity_factor3_large_n_and_ill_conditioned_fast_exit() {
    let mut seed = 0x517c_c1b7_2722_0a95_u64;
    let dims: &[usize] = if cfg!(debug_assertions) {
        &[100, 200, 400]
    } else {
        &[100, 200, 400, 800]
    };

    for &n in dims {
        let k = 3_usize;
        let mut b = vec![0.0_f64; n * k];
        for v in &mut b {
            *v = lcg_f64(&mut seed) * 0.4;
        }
        let mut data = vec![0.0_f64; n * n];
        for i in 0..n {
            for j in i..n {
                let mut dot = 0.0_f64;
                for f in 0..k {
                    dot += b[i * k + f] * b[j * k + f];
                }
                if i == j {
                    dot += 0.04 + 0.02 * ((i % 7) as f64);
                }
                data[i * n + j] = dot;
                data[j * n + i] = dot;
            }
        }
        let cov = CovarianceMatrix::from_flat(n, data).unwrap();
        let t0 = std::time::Instant::now();
        let w = risk_parity_weights(&cov, 200, 1.0e-9).unwrap();
        let elapsed = t0.elapsed();

        assert_eq!(w.len(), n);
        assert!(w.iter().all(|&wi| wi.is_finite() && wi > 0.0));
        assert!((w.iter().sum::<f64>() - 1.0).abs() <= 1.0e-12);

        let sw = cov.mat_vec_mul(&w).unwrap();
        let pvar = cov.portfolio_variance(&w).unwrap();
        let target = 1.0 / (n as f64);
        for (i, (&wi, &swi)) in w.iter().zip(sw.iter()).enumerate() {
            let rc_frac = (wi * swi) / pvar;
            assert!(
                (rc_frac - target).abs() <= 1.0e-9,
                "factor3 n={n} asset {i}: rc_frac={rc_frac} != {target}"
            );
        }
        println!("[issue218 factor3 n={n}] elapsed={elapsed:?}");
    }

    // Confirm ill-conditioned 2x2 and degenerate PSD early exit remain fast even with huge max_iters.
    let t_fast = std::time::Instant::now();
    let deg_2x2 = CovarianceMatrix::from_flat(2, vec![1.0, -1.0, -1.0, 1.0]).unwrap();
    assert!(matches!(
        risk_parity_weights(&deg_2x2, 1_000_000, 1.0e-10),
        Err(AnalyticsError::ConvergenceFailed(_))
    ));
    let near_sing =
        CovarianceMatrix::from_flat(2, vec![1.0, -(1.0 - 1.0e-13), -(1.0 - 1.0e-13), 1.0]).unwrap();
    match risk_parity_weights(&near_sing, 1_000_000, 1.0e-9) {
        Ok(w) => {
            assert!((w[0] - 0.5).abs() <= 1.0e-6 && (w[1] - 0.5).abs() <= 1.0e-6);
        }
        Err(AnalyticsError::ConvergenceFailed(_)) => {}
        Err(other) => panic!("unexpected error on near-singular 2x2: {other:?}"),
    }
    assert!(t_fast.elapsed().as_secs_f64() < 0.5);
}

/// Issue #224: `n == 2` solves in closed form for any PD 2x2 covariance (including extreme
/// anti-correlations `rho = -(1 - 1e-14)`, `-(1 - 1e-15)`, `-(1 - 1e-16)` and extreme scale
/// ratios), while `rho == -1.0` and degenerate `n >= 3` PSD matrices return `ConvergenceFailed`
/// with `"numerically singular"`.
#[test]
fn issue224_risk_parity_n2_closed_form_and_numerically_singular_message() {
    let eps_list = [1.0e-14_f64, 1.0e-15, 1.0e-16];
    let vol_pairs = [(1.0_f64, 1.0_f64), (1.0, 3.0), (1.0e-6, 1.0e6)];

    for &(s0, s1) in &vol_pairs {
        let inv0 = 1.0 / s0;
        let inv1 = 1.0 / s1;
        let inv_sum = inv0 + inv1;
        let exp0 = inv0 / inv_sum;
        let exp1 = inv1 / inv_sum;

        for &eps in &eps_list {
            let rho = -(1.0 - eps);
            let cov_01 = rho * s0 * s1;
            let cov =
                CovarianceMatrix::from_flat(2, vec![s0 * s0, cov_01, cov_01, s1 * s1]).unwrap();
            let w = risk_parity_weights(&cov, 200, 1.0e-12).unwrap_or_else(|e| {
                panic!("n=2 closed form failed for s=({s0:e}, {s1:e}), eps={eps:e}: {e:?}")
            });
            assert_eq!(w.len(), 2);
            assert!(
                (w[0] - exp0).abs() <= 1.0e-15 && (w[1] - exp1).abs() <= 1.0e-15,
                "s=({s0:e}, {s1:e}) eps={eps:e}: got {:?}, expected [{exp0}, {exp1}]",
                w
            );
            assert!(((w[0] + w[1]) - 1.0).abs() <= 1.0e-15);
        }
    }

    // n = 2 with rho = -1.0 -> ConvergenceFailed("...numerically singular...").
    let deg_2x2 = CovarianceMatrix::from_flat(2, vec![1.0, -1.0, -1.0, 1.0]).unwrap();
    match risk_parity_weights(&deg_2x2, 200, 1.0e-10) {
        Err(AnalyticsError::ConvergenceFailed(msg)) => {
            assert!(
                msg.contains("numerically singular"),
                "unexpected 2x2 message: {msg}"
            );
        }
        other => panic!("expected ConvergenceFailed for 2x2 rho=-1, got {other:?}"),
    }

    // n = 3 degenerate PSD -> ConvergenceFailed("...numerically singular...").
    let deg_3x3 = CovarianceMatrix::from_flat(
        3,
        vec![
            1.0, -1.0, 0.0, //
            -1.0, 1.0, 0.0, //
            0.0, 0.0, 1.0,
        ],
    )
    .unwrap();
    match risk_parity_weights(&deg_3x3, 200, 1.0e-10) {
        Err(AnalyticsError::ConvergenceFailed(msg)) => {
            assert!(
                msg.contains("numerically singular"),
                "unexpected 3x3 message: {msg}"
            );
        }
        other => panic!("expected ConvergenceFailed for 3x3 degenerate PSD, got {other:?}"),
    }
}
