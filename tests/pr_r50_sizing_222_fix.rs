//! Regression tests for issue #222 (`risk_parity_weights` Phase 2 damped Spinu Newton
//! solver convergence across well-conditioned and ill-conditioned PD covariances).

#![cfg(feature = "analytics")]
#![allow(clippy::float_arithmetic)]

use risk_rs::analytics::{AnalyticsError, CovarianceMatrix, risk_parity_weights};

fn lcg_f64(state: &mut u64) -> f64 {
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    ((*state >> 11) as f64) / ((1_u64 << 53) as f64) - 0.5
}

fn assert_risk_parity_converged(
    cov: &CovarianceMatrix,
    max_iters: usize,
    tol: f64,
    parity_tol: f64,
    label: &str,
) {
    let w = risk_parity_weights(cov, max_iters, tol)
        .unwrap_or_else(|e| panic!("{label}: failed at tol={tol:e}: {e:?}"));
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
    let total = cov.portfolio_variance(&w).unwrap();
    assert!(
        total.is_finite() && total > 0.0,
        "{label}: invalid portfolio variance {total}"
    );
    let mut max_rel_err = 0.0_f64;
    for i in 0..n {
        let rc_i = w[i] * sw[i];
        let err = (rc_i / total - target).abs();
        if err > max_rel_err {
            max_rel_err = err;
        }
    }
    assert!(
        max_rel_err <= parity_tol,
        "{label}: max_i |rc_i / total - 1/n| = {max_rel_err:e} > parity_tol={parity_tol:e} (tol={tol:e})"
    );
}

fn random_pd_covariance(
    seed: &mut u64,
    n: usize,
    cond: f64,
    vol_decade_span: f64,
) -> CovarianceMatrix {
    let mut q = vec![0.0_f64; n * n];
    for i in 0..n {
        q[i * n + i] = 1.0;
    }
    for i in 0..n {
        for j in (i + 1)..n {
            let angle = lcg_f64(seed) * std::f64::consts::PI;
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

    let log_cond = cond.log10();
    let mut eigs = vec![0.0_f64; n];
    eigs[0] = 1.0 / cond;
    eigs[n - 1] = 1.0;
    for e in eigs.iter_mut().take(n - 1).skip(1) {
        let u_e = lcg_f64(seed) + 0.5;
        *e = 10.0_f64.powf(-log_cond * u_e);
    }
    let eig_sum: f64 = eigs.iter().sum();
    let scale = (n as f64) / eig_sum;
    for e in &mut eigs {
        *e *= scale;
    }

    let mut corr = vec![0.0_f64; n * n];
    for i in 0..n {
        for j in i..n {
            let mut dot = 0.0_f64;
            for k in 0..n {
                dot += q[i * n + k] * eigs[k] * q[j * n + k];
            }
            corr[i * n + j] = dot;
            corr[j * n + i] = dot;
        }
    }

    // Davies-Higham orthogonal similarity rotations to set every diagonal entry to 1.0
    // while preserving the exact eigenvalues (and exact correlation condition number `cond`).
    for _ in 0..(2 * n) {
        let mut idx_low = None;
        let mut idx_high = None;
        for i in 0..n {
            let d = corr[i * n + i];
            if d < 1.0 - 1.0e-14 && idx_low.is_none() {
                idx_low = Some(i);
            } else if d > 1.0 + 1.0e-14 && idx_high.is_none() {
                idx_high = Some(i);
            }
        }
        let (Some(i), Some(j)) = (idx_low, idx_high) else {
            break;
        };
        let a = corr[i * n + i];
        let b = corr[j * n + j];
        let c = corr[i * n + j];
        let disc = (c * c - (b - 1.0) * (a - 1.0)).max(0.0).sqrt();
        let t = (-c + disc) / (b - 1.0);
        let cos_t = 1.0 / (1.0 + t * t).sqrt();
        let sin_t = t * cos_t;

        for k in 0..n {
            let r_ki = corr[k * n + i];
            let r_kj = corr[k * n + j];
            corr[k * n + i] = cos_t * r_ki + sin_t * r_kj;
            corr[k * n + j] = -sin_t * r_ki + cos_t * r_kj;
        }
        for k in 0..n {
            let r_ik = corr[i * n + k];
            let r_jk = corr[j * n + k];
            corr[i * n + k] = cos_t * r_ik + sin_t * r_jk;
            corr[j * n + k] = -sin_t * r_ik + cos_t * r_jk;
        }
        corr[i * n + i] = 1.0;
    }
    for i in 0..n {
        corr[i * n + i] = 1.0;
        for j in (i + 1)..n {
            let avg = 0.5 * (corr[i * n + j] + corr[j * n + i]);
            corr[i * n + j] = avg;
            corr[j * n + i] = avg;
        }
    }

    let vols: Vec<f64> = (0..n)
        .map(|_| {
            let u_v = lcg_f64(seed) + 0.5;
            if vol_decade_span <= 0.0 {
                1.0 + 4.0 * u_v
            } else {
                10.0_f64.powf(-0.5 * vol_decade_span + vol_decade_span * u_v)
            }
        })
        .collect();

    let mut data = vec![0.0_f64; n * n];
    for i in 0..n {
        for j in i..n {
            let val = vols[i] * vols[j] * corr[i * n + j];
            data[i * n + j] = val;
            data[j * n + i] = val;
        }
    }
    CovarianceMatrix::from_flat(n, data).unwrap()
}

#[test]
fn issue222_exact_n3_and_n5_repros() {
    let repro_n3 = CovarianceMatrix::from_flat(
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
        assert_risk_parity_converged(
            &repro_n3,
            max_iters,
            tol,
            tol,
            &format!("issue222 n3 repro max_iters={max_iters} tol={tol:e}"),
        );
    }

    let repro_n5 = CovarianceMatrix::from_flat(
        5,
        vec![
            0.00018882198230324158,
            -0.03047415511443327,
            0.0009708243218493109,
            0.010394387384332753,
            0.10737465278241143,
            -0.03047415511443327,
            8.201167925030896,
            0.7219435350981788,
            -3.3092043430632048,
            12.065575790967435,
            0.0009708243218493109,
            0.7219435350981788,
            0.2427289428556559,
            -0.3833842847398791,
            8.171144338421428,
            0.010394387384332753,
            -3.3092043430632048,
            -0.3833842847398791,
            1.3832053843060794,
            -8.661140415862407,
            0.10737465278241143,
            12.065575790967435,
            8.171144338421428,
            -8.661140415862407,
            363.5225505571594,
        ],
    )
    .unwrap();

    for tol in [1.0e-6_f64, 1.0e-7, 1.0e-8, 1.0e-10] {
        assert_risk_parity_converged(
            &repro_n5,
            10_000,
            tol,
            tol,
            &format!("issue222 n5 repro tol={tol:e}"),
        );
    }
}

#[test]
fn issue222_condition_number_sweeps_converge() {
    let mut seed = 0x2220_5050_dead_beef_u64;
    let conds = [1.0e2_f64, 1.0e4, 1.0e5, 1.0e6, 1.0e7];
    let dims = [3_usize, 5, 10, 16];
    let cases_per_cell = 50_usize;

    for &cond in &conds {
        for &n in &dims {
            for case_idx in 0..cases_per_cell {
                let cov = random_pd_covariance(&mut seed, n, cond, 0.0);
                let tols: &[f64] = if cond <= 1.0e5 {
                    &[1.0e-8, 1.0e-10, 1.0e-12]
                } else if cond <= 1.0e6 {
                    &[1.0e-8, 1.0e-10]
                } else if n >= 5 {
                    &[1.0e-8, 1.0e-9, 1.0e-10]
                } else {
                    &[1.0e-8, 1.0e-9]
                };
                for &tol in tols {
                    // When tol approaches or dips below cond * f64::EPSILON, evaluating
                    // w_i * (Sigma * w)_i / (w^T Sigma w) in original Sigma coordinates has
                    // O(cond * eps) floating-point rounding between R*z and Sigma*w.
                    let parity_tol = if tol < 1.0e-15 * cond {
                        tol + 10.0 * cond * f64::EPSILON
                    } else {
                        tol
                    };
                    assert_risk_parity_converged(
                        &cov,
                        10_000,
                        tol,
                        parity_tol,
                        &format!("sweep cond={cond:e} n={n} case={case_idx}"),
                    );
                }
            }
        }
    }

    // Seeded sweep with vols spanning 4 decades (n = 3..30, cond = 1e5..1e7) at tol = 1e-8.
    let multi_decade_cases = if cfg!(debug_assertions) {
        150_usize
    } else {
        1500_usize
    };
    for &cond in &[1.0e5_f64, 1.0e6, 1.0e7] {
        for case_idx in 0..multi_decade_cases {
            let n = 3 + (case_idx % 28);
            let cov = random_pd_covariance(&mut seed, n, cond, 4.0);
            assert_risk_parity_converged(
                &cov,
                10_000,
                1.0e-8,
                1.0e-8,
                &format!("multi-decade sweep cond={cond:e} n={n} case={case_idx}"),
            );
        }
    }
}

#[test]
fn issue222_degenerate_psd_and_indefinite_still_fail() {
    // Indefinite 3x3 matrix (eigenvalues include negative value).
    let indef_3x3 = CovarianceMatrix::from_flat(
        3,
        vec![
            1.0, 0.9, 0.9, //
            0.9, 1.0, -0.5, //
            0.9, -0.5, 1.0,
        ],
    )
    .unwrap();
    assert!(matches!(
        risk_parity_weights(&indef_3x3, 200, 1.0e-8),
        Err(AnalyticsError::NotPositiveDefinite(_))
    ));

    // Impossible pairwise correlation |r_ij| > 1.
    let bad_corr = CovarianceMatrix::from_flat(2, vec![1.0, 1.05, 1.05, 1.0]).unwrap();
    assert!(matches!(
        risk_parity_weights(&bad_corr, 200, 1.0e-8),
        Err(AnalyticsError::NotPositiveDefinite(_))
    ));

    // Degenerate 2x2 PSD with no strictly positive equal-risk solution.
    let deg_2x2 = CovarianceMatrix::from_flat(2, vec![1.0, -1.0, -1.0, 1.0]).unwrap();
    assert!(matches!(
        risk_parity_weights(&deg_2x2, 10_000, 1.0e-10),
        Err(AnalyticsError::ConvergenceFailed(_))
    ));

    // Degenerate 3x3 block PSD with no strictly positive equal-risk solution.
    let deg_3x3 = CovarianceMatrix::from_flat(
        3,
        vec![
            1.0, -1.0, 0.0, //
            -1.0, 1.0, 0.0, //
            0.0, 0.0, 1.0,
        ],
    )
    .unwrap();
    assert!(matches!(
        risk_parity_weights(&deg_3x3, 10_000, 1.0e-10),
        Err(AnalyticsError::ConvergenceFailed(_))
    ));
}
