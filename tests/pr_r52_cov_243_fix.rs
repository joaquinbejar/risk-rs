//! Regression and release performance tests for `joaquinbejar/risk-rs#243`:
//! `sym_pair_fast_ok` keeps 1-ulp / rounded tolerated asymmetries off the cold
//! `check_asym_pair_finite_and_tol` (`libm::sqrt`) path across `from_flat`,
//! `portfolio_variance`, `mat_vec_mul`, and `parametric_var_es`, while preserving
//! identical acceptance/rejection semantics and zero branch misprediction overhead.

#![cfg(feature = "analytics")]
#![allow(clippy::float_arithmetic)]

use risk_rs::analytics::{
    AnalyticsError, CovarianceMatrix, parametric_var_es, risk_parity_weights,
};

fn build_pd_matrix(n: usize, perturb_every_nth: Option<usize>, ulps: u64) -> Vec<f64> {
    let mut data = vec![0.0_f64; n * n];
    let mut pair_idx = 0_usize;
    for i in 0..n {
        data[i * n + i] = 0.04 + 0.001 * ((i % 17) as f64);
        for j in (i + 1)..n {
            let v = 0.002 + 0.0001 * (((i + j) % 11) as f64);
            data[i * n + j] = v;
            data[j * n + i] = match perturb_every_nth {
                Some(step) if pair_idx.is_multiple_of(step) => f64::from_bits(v.to_bits() + ulps),
                _ => v,
            };
            pair_idx += 1;
        }
    }
    data
}

#[test]
fn issue243_fast_symmetry_edge_cases_match_exact_tolerance_semantics() {
    // 1. +0.0 / -0.0 and signed zeros.
    for (a, b) in [
        (0.0_f64, -0.0_f64),
        (-0.0_f64, 0.0_f64),
        (-0.0_f64, -0.0_f64),
    ] {
        let cov = CovarianceMatrix::from_flat(2, vec![1.0, a, b, 1.0]).unwrap();
        assert_eq!(cov.portfolio_variance(&[0.5, 0.5]).unwrap(), 0.5);
        assert_eq!(cov.mat_vec_mul(&[0.5, 0.5]).unwrap(), vec![0.5, 0.5]);
        let rep = parametric_var_es(&[0.0, 0.0], &cov, &[0.5, 0.5], 0.99).unwrap();
        assert!(rep.portfolio_vol.is_finite());
    }

    // 2. Borderline (0.99e-10, 1.0e-10] accepted via cold fallback, > 1e-10 rejected.
    let borderline_ok = 0.5_f64 * (1.0 + 0.995e-10);
    let borderline_bad = 0.5_f64 * (1.0 + 2.01e-10);
    let cov_ok = CovarianceMatrix::from_flat(2, vec![1.0, 0.5, borderline_ok, 1.0]).unwrap();
    assert!(cov_ok.portfolio_variance(&[0.5, 0.5]).is_ok());
    assert!(cov_ok.mat_vec_mul(&[0.5, 0.5]).is_ok());
    assert!(parametric_var_es(&[0.0, 0.0], &cov_ok, &[0.5, 0.5], 0.99).is_ok());
    assert!(risk_parity_weights(&cov_ok, 200, 1e-10).is_ok());

    assert!(matches!(
        CovarianceMatrix::from_flat(2, vec![1.0, 0.5, borderline_bad, 1.0]),
        Err(AnalyticsError::InvalidInput(_))
    ));
    let cov_bad = CovarianceMatrix {
        dim: 2,
        data: vec![1.0, 0.5, borderline_bad, 1.0],
    };
    assert!(matches!(
        cov_bad.portfolio_variance(&[0.5, 0.5]),
        Err(AnalyticsError::InvalidInput(_))
    ));
    assert!(matches!(
        cov_bad.portfolio_variance(&[0.0, 0.0]),
        Err(AnalyticsError::InvalidInput(_))
    ));
    assert!(matches!(
        cov_bad.mat_vec_mul(&[0.5, 0.5]),
        Err(AnalyticsError::InvalidInput(_))
    ));
    assert!(matches!(
        parametric_var_es(&[0.0, 0.0], &cov_bad, &[0.5, 0.5], 0.99),
        Err(AnalyticsError::InvalidInput(_))
    ));

    // 3. Diagonal-scale tolerance when off-diagonals are near zero (accepted via fallback).
    let cov_diag_tol = CovarianceMatrix::from_flat(2, vec![1.0, 0.0, 0.5e-10, 1.0]).unwrap();
    assert!(cov_diag_tol.portfolio_variance(&[0.5, 0.5]).is_ok());
    assert!(cov_diag_tol.mat_vec_mul(&[0.5, 0.5]).is_ok());

    // 4. Subnormal entries accepted within tolerance and rejected above tolerance.
    let sub = 1.0e-315_f64;
    let cov_sub_ok = CovarianceMatrix::from_flat(2, vec![sub, sub, sub, sub]).unwrap();
    assert!(cov_sub_ok.portfolio_variance(&[1.0, 1.0]).is_ok());
    let cov_sub_asym =
        CovarianceMatrix::from_flat(2, vec![1.0e-300, sub, sub * 2.0, 1.0e-300]).unwrap();
    assert!(cov_sub_asym.portfolio_variance(&[1.0, 1.0]).is_ok());
    assert!(matches!(
        CovarianceMatrix::from_flat(2, vec![sub, sub, sub * 2.0, sub]),
        Err(AnalyticsError::InvalidInput(_))
    ));

    // 5. Opposite-sign huge entries (+half_max, -half_max) where (a - b) overflows -> rejected.
    let half_max = f64::MAX / 2.0;
    assert!(matches!(
        CovarianceMatrix::from_flat(2, vec![half_max, half_max, -half_max, half_max]),
        Err(AnalyticsError::InvalidInput(_))
    ));
    let cov_opp = CovarianceMatrix {
        dim: 2,
        data: vec![half_max, half_max, -half_max, half_max],
    };
    assert!(matches!(
        cov_opp.portfolio_variance(&[0.0, 0.0]),
        Err(AnalyticsError::InvalidInput(_))
    ));
    assert!(matches!(
        cov_opp.portfolio_variance(&[1.0, 1.0]),
        Err(AnalyticsError::InvalidInput(_))
    ));
    assert!(matches!(
        cov_opp.mat_vec_mul(&[0.0, 0.0]),
        Err(AnalyticsError::InvalidInput(_))
    ));

    // 6. Non-finite entries (NaN, +Inf, -Inf) rejected across all entry points, including zero weights.
    for (a, b) in [
        (f64::NAN, 0.0),
        (0.0, f64::NAN),
        (f64::NAN, f64::NAN),
        (f64::INFINITY, 0.0),
        (0.0, f64::NEG_INFINITY),
        (f64::INFINITY, f64::INFINITY),
        (f64::NEG_INFINITY, f64::NEG_INFINITY),
    ] {
        assert!(matches!(
            CovarianceMatrix::from_flat(2, vec![1.0, a, b, 1.0]),
            Err(AnalyticsError::InvalidInput(_))
        ));
        let cov_nf = CovarianceMatrix {
            dim: 2,
            data: vec![1.0, a, b, 1.0],
        };
        assert!(matches!(
            cov_nf.portfolio_variance(&[0.0, 0.0]),
            Err(AnalyticsError::InvalidInput(_))
        ));
        assert!(matches!(
            cov_nf.portfolio_variance(&[0.5, 0.5]),
            Err(AnalyticsError::InvalidInput(_))
        ));
        assert!(matches!(
            cov_nf.mat_vec_mul(&[0.5, 0.5]),
            Err(AnalyticsError::InvalidInput(_))
        ));
        assert!(matches!(
            parametric_var_es(&[0.0, 0.0], &cov_nf, &[0.5, 0.5], 0.99),
            Err(AnalyticsError::InvalidInput(_))
        ));
    }

    // 7. Numerical parity on 100% 100-ulp perturbed n = 150 matrix (spans multiple 64x64 tiles).
    let n = 150_usize;
    let raw = build_pd_matrix(n, Some(1), 100);
    let cov = CovarianceMatrix::from_flat(n, raw.clone()).unwrap();
    let w: Vec<f64> = (0..n)
        .map(|i| 1.0 / (n as f64) + 1e-4 * (i as f64))
        .collect();
    let mu = vec![0.001_f64; n];

    let mut expected_sw = vec![0.0_f64; n];
    let mut expected_var = 0.0_f64;
    for i in 0..n {
        let mut row_dot = 0.0_f64;
        for j in 0..n {
            row_dot += raw[i * n + j] * w[j];
        }
        expected_sw[i] = row_dot;
        expected_var += w[i] * row_dot;
    }

    let pv = cov.portfolio_variance(&w).unwrap();
    assert!((pv - expected_var).abs() <= 1.0e-13 * expected_var);

    let sw = cov.mat_vec_mul(&w).unwrap();
    for i in 0..n {
        assert!((sw[i] - expected_sw[i]).abs() <= 1.0e-14);
    }

    let rep = parametric_var_es(&mu, &cov, &w, 0.99).unwrap();
    assert!((rep.portfolio_vol * rep.portfolio_vol - expected_var).abs() <= 1.0e-13 * expected_var);

    // Zero weights on 100% 1-ulp perturbed matrix (hits validate_off_diag_block).
    assert_eq!(cov.portfolio_variance(&vec![0.0; n]).unwrap(), 0.0);
}

#[test]
fn issue243_rounded_cov_release_perf_sym_vs_ulp10_vs_ulp100() {
    for (n, iters, from_flat_iters) in [
        (50_usize, 10_000_usize, 500_usize),
        (200_usize, 1_000_usize, 100_usize),
        (500_usize, 150_usize, 20_usize),
    ] {
        let eff_iters = if cfg!(debug_assertions) {
            (iters / 100).max(5)
        } else {
            iters
        };
        let eff_ff_iters = if cfg!(debug_assertions) {
            (from_flat_iters / 20).max(3)
        } else {
            from_flat_iters
        };
        let rounds = if cfg!(debug_assertions) {
            1_usize
        } else {
            5_usize
        };

        let data_sym = build_pd_matrix(n, None, 0);
        let data_10 = build_pd_matrix(n, Some(10), 1);
        let data_100 = build_pd_matrix(n, Some(1), 1);

        let cov_sym = CovarianceMatrix::from_flat(n, data_sym.clone()).unwrap();
        let cov_10 = CovarianceMatrix::from_flat(n, data_10.clone()).unwrap();
        let cov_100 = CovarianceMatrix::from_flat(n, data_100.clone()).unwrap();

        let w: Vec<f64> = (0..n)
            .map(|i| 1.0 / (n as f64) + 1e-4 * (i as f64))
            .collect();
        let mu = vec![0.001_f64; n];

        let time_pv = |cov: &CovarianceMatrix| -> f64 {
            let t = std::time::Instant::now();
            for _ in 0..eff_iters {
                std::hint::black_box(
                    std::hint::black_box(cov)
                        .portfolio_variance(std::hint::black_box(&w))
                        .unwrap(),
                );
            }
            t.elapsed().as_nanos() as f64 / eff_iters as f64
        };

        let time_pvar = |cov: &CovarianceMatrix| -> f64 {
            let t = std::time::Instant::now();
            for _ in 0..eff_iters {
                std::hint::black_box(
                    parametric_var_es(
                        std::hint::black_box(&mu),
                        std::hint::black_box(cov),
                        std::hint::black_box(&w),
                        0.99,
                    )
                    .unwrap(),
                );
            }
            t.elapsed().as_nanos() as f64 / eff_iters as f64
        };

        let time_mvm = |cov: &CovarianceMatrix| -> f64 {
            let t = std::time::Instant::now();
            for _ in 0..eff_iters {
                std::hint::black_box(
                    std::hint::black_box(cov)
                        .mat_vec_mul(std::hint::black_box(&w))
                        .unwrap(),
                );
            }
            t.elapsed().as_nanos() as f64 / eff_iters as f64
        };

        let time_ff = |raw: &[f64]| -> f64 {
            let batch: Vec<Vec<f64>> = (0..eff_ff_iters).map(|_| raw.to_vec()).collect();
            let mut out = Vec::with_capacity(eff_ff_iters);
            let t = std::time::Instant::now();
            for cloned in batch {
                out.push(CovarianceMatrix::from_flat(n, std::hint::black_box(cloned)).unwrap());
            }
            let elapsed_ns = t.elapsed().as_nanos() as f64;
            std::hint::black_box(&out);
            drop(out);
            elapsed_ns / eff_ff_iters as f64
        };

        // Warmup.
        std::hint::black_box(CovarianceMatrix::from_flat(n, data_sym.clone()).unwrap());
        std::hint::black_box(CovarianceMatrix::from_flat(n, data_10.clone()).unwrap());
        std::hint::black_box(CovarianceMatrix::from_flat(n, data_100.clone()).unwrap());
        std::hint::black_box(cov_sym.portfolio_variance(&w).unwrap());
        std::hint::black_box(cov_10.portfolio_variance(&w).unwrap());
        std::hint::black_box(cov_100.portfolio_variance(&w).unwrap());
        std::hint::black_box(cov_sym.mat_vec_mul(&w).unwrap());
        std::hint::black_box(cov_10.mat_vec_mul(&w).unwrap());
        std::hint::black_box(cov_100.mat_vec_mul(&w).unwrap());
        std::hint::black_box(parametric_var_es(&mu, &cov_sym, &w, 0.99).unwrap());
        std::hint::black_box(parametric_var_es(&mu, &cov_10, &w, 0.99).unwrap());
        std::hint::black_box(parametric_var_es(&mu, &cov_100, &w, 0.99).unwrap());

        let (mut pv_sym, mut pv_10, mut pv_100) = (f64::INFINITY, f64::INFINITY, f64::INFINITY);
        let (mut pvar_sym, mut pvar_10, mut pvar_100) =
            (f64::INFINITY, f64::INFINITY, f64::INFINITY);
        let (mut mvm_sym, mut mvm_10, mut mvm_100) = (f64::INFINITY, f64::INFINITY, f64::INFINITY);
        let (mut ff_sym, mut ff_10, mut ff_100) = (f64::INFINITY, f64::INFINITY, f64::INFINITY);

        for _ in 0..rounds {
            pv_sym = pv_sym.min(time_pv(&cov_sym));
            pv_10 = pv_10.min(time_pv(&cov_10));
            pv_100 = pv_100.min(time_pv(&cov_100));

            pvar_sym = pvar_sym.min(time_pvar(&cov_sym));
            pvar_10 = pvar_10.min(time_pvar(&cov_10));
            pvar_100 = pvar_100.min(time_pvar(&cov_100));

            mvm_sym = mvm_sym.min(time_mvm(&cov_sym));
            mvm_10 = mvm_10.min(time_mvm(&cov_10));
            mvm_100 = mvm_100.min(time_mvm(&cov_100));

            ff_sym = ff_sym.min(time_ff(&data_sym));
            ff_10 = ff_10.min(time_ff(&data_10));
            ff_100 = ff_100.min(time_ff(&data_100));
        }

        println!(
            "[issue243 n={n:3}] pv: sym={pv_sym:.1}ns ulp10%={pv_10:.1}ns ({:.2}x) ulp100%={pv_100:.1}ns ({:.2}x)",
            pv_10 / pv_sym,
            pv_100 / pv_sym
        );
        println!(
            "[issue243 n={n:3}] pvar: sym={pvar_sym:.1}ns ulp10%={pvar_10:.1}ns ({:.2}x) ulp100%={pvar_100:.1}ns ({:.2}x)",
            pvar_10 / pvar_sym,
            pvar_100 / pvar_sym
        );
        println!(
            "[issue243 n={n:3}] mvm: sym={mvm_sym:.1}ns ulp10%={mvm_10:.1}ns ({:.2}x) ulp100%={mvm_100:.1}ns ({:.2}x)",
            mvm_10 / mvm_sym,
            mvm_100 / mvm_sym
        );
        println!(
            "[issue243 n={n:3}] from_flat: sym={ff_sym:.1}ns ulp10%={ff_10:.1}ns ({:.2}x) ulp100%={ff_100:.1}ns ({:.2}x)",
            ff_10 / ff_sym,
            ff_100 / ff_sym
        );

        if !cfg!(debug_assertions) {
            for (label, ratio) in [
                ("pv ulp10%", pv_10 / pv_sym),
                ("pv ulp100%", pv_100 / pv_sym),
                ("pvar ulp10%", pvar_10 / pvar_sym),
                ("pvar ulp100%", pvar_100 / pvar_sym),
                ("mvm ulp10%", mvm_10 / mvm_sym),
                ("mvm ulp100%", mvm_100 / mvm_sym),
                ("from_flat ulp10%", ff_10 / ff_sym),
                ("from_flat ulp100%", ff_100 / ff_sym),
            ] {
                assert!(
                    ratio <= 1.30,
                    "n={n} {label} exceeded 1.30x of symmetric: {ratio:.2}x"
                );
            }
        }
    }
}
