//! Regression and performance tests for issue #218 (Round 26 R26-05: multi-factor
//! CCD retention via 3-sweep window contraction, `ccd_cap` clamping, and small-`n` overhead).

#![cfg(feature = "analytics")]
#![allow(clippy::float_arithmetic)]

use risk_rs::analytics::{AnalyticsError, CovarianceMatrix, risk_parity_weights};

mod common;
#[cfg(not(debug_assertions))]
use common::TimingGuards;

fn lcg_f64(state: &mut u64) -> f64 {
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    ((*state >> 11) as f64) / ((1_u64 << 53) as f64) - 0.5
}

fn make_factor3_mixed_cov(n: usize, seed_init: u64) -> CovarianceMatrix {
    let mut seed = seed_init;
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
    CovarianceMatrix::from_flat(n, data).unwrap()
}

fn make_factor3_equity_cov(n: usize, seed_init: u64) -> CovarianceMatrix {
    let mut seed = seed_init;
    let k = 3_usize;
    let mut b = vec![0.0_f64; n * k];
    for i in 0..n {
        b[i * k] = 0.6 + lcg_f64(&mut seed) * 0.8;
        b[i * k + 1] = lcg_f64(&mut seed) * 1.2;
        b[i * k + 2] = lcg_f64(&mut seed) * 1.2;
    }
    let mut data = vec![0.0_f64; n * n];
    for i in 0..n {
        for j in i..n {
            let mut dot = 0.0_f64;
            for f in 0..k {
                dot += b[i * k + f] * b[j * k + f];
            }
            if i == j {
                dot += 0.15 + 0.05 * ((i % 7) as f64);
            }
            data[i * n + j] = dot;
            data[j * n + i] = dot;
        }
    }
    CovarianceMatrix::from_flat(n, data).unwrap()
}

fn make_ar1_cov(n: usize, rho: f64) -> CovarianceMatrix {
    let mut data = vec![0.0_f64; n * n];
    for i in 0..n {
        for j in i..n {
            let val = rho.powi((j - i) as i32);
            data[i * n + j] = val;
            data[j * n + i] = val;
        }
    }
    CovarianceMatrix::from_flat(n, data).unwrap()
}

#[cfg(not(debug_assertions))]
fn make_wishart_cov(n: usize, t_obs: usize, seed_init: u64) -> CovarianceMatrix {
    let mut seed = seed_init;
    let mut x = vec![0.0_f64; t_obs * n];
    for v in &mut x {
        *v = lcg_f64(&mut seed) * 2.0;
    }
    let mut data = vec![0.0_f64; n * n];
    for i in 0..n {
        for j in i..n {
            let mut sum = 0.0_f64;
            for t in 0..t_obs {
                sum += x[t * n + i] * x[t * n + j];
            }
            let val = sum / (t_obs as f64);
            data[i * n + j] = val;
            data[j * n + i] = val;
        }
    }
    CovarianceMatrix::from_flat(n, data).unwrap()
}

fn make_equicorr_cov(n: usize, rho: f64) -> CovarianceMatrix {
    let mut data = vec![0.0_f64; n * n];
    for i in 0..n {
        let si = 0.05 + 0.01 * ((i % 11) as f64);
        for j in i..n {
            let sj = 0.05 + 0.01 * ((j % 11) as f64);
            let r = if i == j { 1.0 } else { rho };
            let val = si * sj * r;
            data[i * n + j] = val;
            data[j * n + i] = val;
        }
    }
    CovarianceMatrix::from_flat(n, data).unwrap()
}

fn make_spec_cov(n: usize, lmin: f64, seed_init: u64) -> CovarianceMatrix {
    let mut seed = seed_init;
    let mut q = vec![0.0_f64; n * n];
    for i in 0..n {
        q[i * n + i] = 1.0;
    }
    for _ in 0..32 {
        let mut v = vec![0.0_f64; n];
        let mut norm_sq = 0.0_f64;
        for vi in &mut v {
            let x = lcg_f64(&mut seed);
            *vi = x;
            norm_sq += x * x;
        }
        let inv_norm_sq = 2.0 / norm_sq;
        for col in 0..n {
            let mut dot = 0.0_f64;
            for row in 0..n {
                dot += v[row] * q[row * n + col];
            }
            let scale = inv_norm_sq * dot;
            for row in 0..n {
                q[row * n + col] -= scale * v[row];
            }
        }
    }
    let eigs: Vec<f64> = (0..n)
        .map(|i| {
            let t = (i as f64) / ((n - 1) as f64);
            lmin * (1.0_f64 / lmin).powf(t)
        })
        .collect();
    let mut data = vec![0.0_f64; n * n];
    for i in 0..n {
        for j in i..n {
            let mut sum = 0.0_f64;
            for k in 0..n {
                sum += q[i * n + k] * eigs[k] * q[j * n + k];
            }
            data[i * n + j] = sum;
            data[j * n + i] = sum;
        }
    }
    CovarianceMatrix::from_flat(n, data).unwrap()
}

fn assert_erc(cov: &CovarianceMatrix, w: &[f64], tol: f64, label: &str) {
    let n = cov.dim;
    assert_eq!(w.len(), n, "{label}: length mismatch");
    assert!(
        w.iter().all(|&wi| wi.is_finite() && wi > 0.0),
        "{label}: non-positive weight"
    );
    assert!(
        (w.iter().sum::<f64>() - 1.0).abs() <= 1.0e-12,
        "{label}: weights do not sum to 1"
    );
    let sw = cov.mat_vec_mul(w).unwrap();
    let pvar = cov.portfolio_variance(w).unwrap();
    assert!(pvar.is_finite() && pvar > 0.0, "{label}: invalid pvar");
    let target = 1.0 / (n as f64);
    let mut max_err = 0.0_f64;
    for (&wi, &swi) in w.iter().zip(sw.iter()) {
        let err = ((wi * swi) / pvar - target).abs();
        if err > max_err {
            max_err = err;
        }
    }
    assert!(max_err <= tol, "{label}: max_err={max_err:e} > tol={tol:e}");
}

#[test]
fn issue218_r26_factor3_ccd_fast_convergence_and_scaling() {
    let dims: &[usize] = if cfg!(debug_assertions) {
        &[100, 200, 400]
    } else {
        &[100, 200, 400, 800]
    };

    for &n in dims {
        let cov_eq = make_factor3_equity_cov(n, 0x1234_5678_9abc_def0_u64);
        let t0 = std::time::Instant::now();
        let w_eq = risk_parity_weights(&cov_eq, 200, 1.0e-9).unwrap();
        let elapsed_eq = t0.elapsed();
        assert_erc(&cov_eq, &w_eq, 1.0e-9, &format!("factor3_equity n={n}"));
        println!("[r26 factor3_equity n={n}] elapsed={elapsed_eq:?}");

        let cov_mix = make_factor3_mixed_cov(n, 0x517c_c1b7_2722_0a95_u64);
        let t1 = std::time::Instant::now();
        let w_mix = risk_parity_weights(&cov_mix, 200, 1.0e-9).unwrap();
        let elapsed_mix = t1.elapsed();
        assert_erc(&cov_mix, &w_mix, 1.0e-9, &format!("factor3_mixed n={n}"));
        println!("[r26 factor3_mixed n={n}] elapsed={elapsed_mix:?}");

        if !cfg!(debug_assertions) && n == 400 {
            assert!(
                elapsed_eq.as_secs_f64() < 0.05,
                "factor3_equity n=400 took too long: {elapsed_eq:?}"
            );
        }
        if !cfg!(debug_assertions) && n == 800 {
            assert!(
                elapsed_eq.as_secs_f64() < 0.25,
                "factor3_equity n=800 took too long: {elapsed_eq:?}"
            );
            assert!(
                elapsed_mix.as_secs_f64() < 0.50,
                "factor3_mixed n=800 took too long: {elapsed_mix:?}"
            );
        }
    }

    if !cfg!(debug_assertions) {
        let cov_equi = make_equicorr_cov(800, 0.3);
        let t0 = std::time::Instant::now();
        let w_equi = risk_parity_weights(&cov_equi, 200, 1.0e-9).unwrap();
        let elapsed_equi = t0.elapsed();
        assert_erc(&cov_equi, &w_equi, 1.0e-9, "equi03 n=800");
        println!("[r26 equi03 n=800] elapsed={elapsed_equi:?}");
        assert!(
            elapsed_equi.as_secs_f64() < 0.25,
            "equi03 n=800 took too long: {elapsed_equi:?}"
        );

        let cov_spec = make_spec_cov(800, 1.0e-6, 0x9e37_79b9_7f4a_7c15_u64);
        let t1 = std::time::Instant::now();
        let w_spec = risk_parity_weights(&cov_spec, 10_000, 1.0e-9).unwrap();
        let elapsed_spec = t1.elapsed();
        assert_erc(&cov_spec, &w_spec, 1.0e-9, "spec1e-6 n=800");
        println!("[r26 spec1e-6 n=800] elapsed={elapsed_spec:?}");
        assert!(
            elapsed_spec.as_secs_f64() < 1.5,
            "spec1e-6 n=800 took too long: {elapsed_spec:?}"
        );
    }

    let seed_n = if cfg!(debug_assertions) { 100 } else { 400 };
    for seed_idx in 0..8_u64 {
        let cov = make_factor3_equity_cov(seed_n, 0xdead_beef_0000_0001_u64 + seed_idx);
        let w = risk_parity_weights(&cov, 200, 1.0e-9).unwrap();
        assert_erc(&cov, &w, 1.0e-9, &format!("factor3 seed={seed_idx}"));
    }
}

#[test]
fn issue218_r26_ccd_cap_edge_cases() {
    // 1. max_iters <= 4 gets full budget in CCD (e.g. max_iters = 3 solves loose tol in 3 sweeps).
    let cov_easy = make_equicorr_cov(5, 0.3);
    let w_3 = risk_parity_weights(&cov_easy, 3, 1.0e-3).unwrap();
    assert_erc(&cov_easy, &w_3, 1.0e-3, "max_iters=3 loose tol");

    // 2. max_iters = 10 leaves Newton budget (ccd_cap = 7, 3 Newton iters); max_iters = 30
    // solves the ill-conditioned issue #222 3x3 reproducer cleanly after CCD handoff.
    let cov_10_cond = make_spec_cov(10, 1.0e-2, 0x1111_2222_3333_4444_u64);
    let w_10_cond = risk_parity_weights(&cov_10_cond, 10, 1.0e-8).unwrap();
    assert_erc(&cov_10_cond, &w_10_cond, 1.0e-8, "max_iters=10 spec10");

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
    let w_30 = risk_parity_weights(&repro_n3, 30, 1.0e-6).unwrap();
    assert_erc(&repro_n3, &w_30, 1.0e-6, "max_iters=30 repro_n3");

    let cov_10 = make_equicorr_cov(10, 0.35);
    let w_eq10 = risk_parity_weights(&cov_10, 10, 1.0e-9).unwrap();
    assert_erc(&cov_10, &w_eq10, 1.0e-9, "max_iters=10 equicorr10");

    // 3. Large max_iters = 100_000 respects cap (120..500) and hands off cleanly to Newton.
    let t0 = std::time::Instant::now();
    let cov_spec30 = make_spec_cov(30, 1.0e-4, 0x2220_4242_cafe_babe_u64);
    let w_spec30 = risk_parity_weights(&cov_spec30, 100_000, 1.0e-12).unwrap();
    assert_erc(&cov_spec30, &w_spec30, 1.0e-12, "max_iters=100_000 spec30");

    let rho_near = -1.0 / 9.0 + 1.0e-12;
    let mut near_data = vec![0.0_f64; 100];
    for i in 0..10 {
        for j in 0..10 {
            near_data[i * 10 + j] = if i == j { 1.0 } else { rho_near };
        }
    }
    let cov_near = CovarianceMatrix::from_flat(10, near_data).unwrap();
    match risk_parity_weights(&cov_near, 100_000, 1.0e-9) {
        Ok(w) => {
            assert_eq!(w.len(), 10);
            for (i, &wi) in w.iter().enumerate() {
                assert!(
                    (wi - 0.1).abs() <= 1.0e-6,
                    "max_iters=100_000 near-boundary w[{i}]={wi} != 0.1"
                );
            }
        }
        Err(AnalyticsError::ConvergenceFailed(_)) => {}
        Err(other) => panic!("unexpected error: {other:?}"),
    }
    assert!(
        t0.elapsed().as_secs_f64() < 0.5,
        "huge max_iters took too long"
    );
}

#[test]
fn issue218_r26_small_n_and_n1_overhead() {
    let cov1 = CovarianceMatrix::from_flat(1, vec![0.04]).unwrap();
    let w1 = risk_parity_weights(&cov1, 1, 1.0e-12).unwrap();
    assert_eq!(w1, vec![1.0]);

    let cov1_zero = CovarianceMatrix::from_flat(1, vec![0.0]).unwrap();
    assert!(matches!(
        risk_parity_weights(&cov1_zero, 10, 1.0e-9),
        Err(AnalyticsError::NotPositiveDefinite(_))
    ));

    for &n in &[5_usize, 10] {
        let cov = make_equicorr_cov(n, 0.35);
        let w = risk_parity_weights(&cov, 200, 1.0e-10).unwrap();
        assert_erc(&cov, &w, 1.0e-10, &format!("small n={n}"));

        let iters = if cfg!(debug_assertions) { 500 } else { 20_000 };
        let t0 = std::time::Instant::now();
        for _ in 0..iters {
            let w_iter = risk_parity_weights(std::hint::black_box(&cov), 200, 1.0e-10).unwrap();
            std::hint::black_box(w_iter);
        }
        let ns_per_call = t0.elapsed().as_nanos() as f64 / iters as f64;
        println!("[r26 small n={n} iters={iters}] per_call={ns_per_call:.1} ns");
        if !cfg!(debug_assertions) {
            assert!(
                ns_per_call < 10_000.0,
                "small n={n} call overhead too high: {ns_per_call:.1} ns"
            );
        }
    }
}

#[test]
fn issue242_r26_negative_corr_cost_invariant_and_small_budgets() {
    let cases: &[(&str, CovarianceMatrix, usize, f64)] = &[
        (
            "equicorr n=3 rho=-1/2+1e-2 max=10",
            make_equicorr_cov(3, -0.5 + 1.0e-2),
            10,
            1.0e-9,
        ),
        ("ar1 n=4 rho=-0.9 max=10", make_ar1_cov(4, -0.9), 10, 1.0e-9),
        (
            "equicorr n=5 rho=-1/4+3e-3 max=20",
            make_equicorr_cov(5, -0.25 + 3.0e-3),
            20,
            1.0e-9,
        ),
    ];
    for (label, cov, max_iters, tol) in cases {
        let w = risk_parity_weights(cov, *max_iters, *tol)
            .unwrap_or_else(|e| panic!("{label}: failed: {e:?}"));
        assert_erc(cov, &w, *tol, label);
    }

    #[cfg(not(debug_assertions))]
    {
        let scan_cases: &[(&str, CovarianceMatrix, f64, usize)] = &[
            (
                "equicorr n=5 rho=-1/4+3e-3",
                make_equicorr_cov(5, -0.25 + 3.0e-3),
                1.0e-9,
                5000,
            ),
            (
                "equicorr n=8 rho=-1/7+3e-3",
                make_equicorr_cov(8, -1.0 / 7.0 + 3.0e-3),
                1.0e-9,
                5000,
            ),
            (
                "equicorr n=16 rho=-1/15+1e-3",
                make_equicorr_cov(16, -1.0 / 15.0 + 1.0e-3),
                1.0e-9,
                2000,
            ),
            (
                "equicorr n=3 rho=-1/2+1e-2",
                make_equicorr_cov(3, -0.5 + 1.0e-2),
                1.0e-9,
                5000,
            ),
            ("ar1 n=50 rho=-0.9", make_ar1_cov(50, -0.9), 1.0e-12, 500),
            (
                "equicorr n=50 rho=-1/49+1e-3",
                make_equicorr_cov(50, -1.0 / 49.0 + 1.0e-3),
                1.0e-12,
                500,
            ),
        ];

        for (label, cov, tol, _) in scan_cases {
            let w_warm = risk_parity_weights(cov, 100, *tol).unwrap();
            assert_erc(cov, &w_warm, *tol, label);
            for max_iters in [1_000_usize, 100_000] {
                let w = risk_parity_weights(cov, max_iters, *tol).unwrap();
                assert_eq!(
                    w, w_warm,
                    "{label}: max_iters={max_iters} changed the weights"
                );
            }
        }

        // The budgets take turns inside each sample, so a slow phase of the host reaches all of
        // them. Timed one after another, it reached only one and moved the ratio.
        TimingGuards::run(|guards| {
            for (label, cov, tol, iters) in scan_cases {
                const SAMPLES: usize = 15;
                let budgets = [100_usize, 1_000, 100_000];
                let calls = iters / 5;
                let mut best_ns = [f64::INFINITY; 3];
                for _ in 0..SAMPLES {
                    for (max_iters, best) in budgets.into_iter().zip(&mut best_ns) {
                        let t0 = std::time::Instant::now();
                        for _ in 0..calls {
                            let w = risk_parity_weights(std::hint::black_box(cov), max_iters, *tol)
                                .unwrap();
                            std::hint::black_box(w);
                        }
                        *best = best.min(t0.elapsed().as_nanos() as f64 / (calls as f64));
                    }
                }
                let ratio = best_ns[2] / best_ns[0];
                println!(
                    "[r26-07 scan {label}] 100={:.1}ns 1000={:.1}ns 1e5={:.1}ns ratio={ratio:.2}x",
                    best_ns[0], best_ns[1], best_ns[2]
                );
                guards.check(
                    ratio <= 1.2,
                    format_args!(
                        "{label}: max_iters=1e5 ({:.1}ns) > 1.2x max_iters=100 ({:.1}ns), ratio={ratio:.2}x",
                        best_ns[2], best_ns[0]
                    ),
                );
            }
        });

        let cov_n3_f = make_factor3_equity_cov(3, 42);
        let cov_n5_w = make_wishart_cov(5, 10, 42);
        for (label, cov, tol) in [
            ("n=3 factor tol=1e-9", &cov_n3_f, 1.0e-9),
            ("n=3 factor tol=1e-12", &cov_n3_f, 1.0e-12),
            ("n=5 wishart T=10 tol=1e-9", &cov_n5_w, 1.0e-9),
        ] {
            let iters = 10_000_usize;
            let t0 = std::time::Instant::now();
            for _ in 0..iters {
                let w = risk_parity_weights(std::hint::black_box(cov), 200, tol).unwrap();
                std::hint::black_box(w);
            }
            let ns = t0.elapsed().as_nanos() as f64 / (iters as f64);
            println!("[r26-06 {label}] per_call={ns:.1} ns");
        }
    }
}
