//! Regression tests for `joaquinbejar/risk-rs#238`:
//! `CovarianceMatrix::portfolio_variance` and `check_asym_pair_finite_and_tol`
//! must not spuriously overflow intermediate products/sums near `f64::MAX / 2`
//! (`~9e307`) when the true mathematical quadratic form is finite (or zero),
//! while still validating finiteness and symmetry even under zero weights.

#![cfg(feature = "analytics")]
#![allow(clippy::float_arithmetic)]

use risk_rs::analytics::{AnalyticsError, CovarianceMatrix};

#[test]
fn issue238_zero_and_mixed_weights_with_half_max_entries_return_zero() {
    let half_max = f64::MAX / 2.0;
    let nine_e307 = 9.0e307_f64;

    for entry in [half_max, nine_e307] {
        // Exact symmetric off-diagonals and large diagonals, all-zero weights.
        let cov_full = CovarianceMatrix {
            dim: 2,
            data: vec![entry, entry, entry, entry],
        };
        assert_eq!(cov_full.portfolio_variance(&[0.0, 0.0]).unwrap(), 0.0);

        // Mixed weights [0.0, 1.0] and [1.0, 0.0] where weighted terms are zero.
        let cov_d0 = CovarianceMatrix {
            dim: 2,
            data: vec![entry, entry, entry, 0.0],
        };
        assert_eq!(cov_d0.portfolio_variance(&[0.0, 1.0]).unwrap(), 0.0);

        let cov_d1 = CovarianceMatrix {
            dim: 2,
            data: vec![0.0, entry, entry, entry],
        };
        assert_eq!(cov_d1.portfolio_variance(&[1.0, 0.0]).unwrap(), 0.0);

        // Tolerated asymmetry within 1e-10 relative tolerance: a + b would overflow
        // to inf, so (a + b) * 0.0 would have produced NaN.
        let b_asym = entry * (1.0 - 1.0e-12);
        let cov_asym_full = CovarianceMatrix {
            dim: 2,
            data: vec![entry, entry, b_asym, entry],
        };
        assert_eq!(cov_asym_full.portfolio_variance(&[0.0, 0.0]).unwrap(), 0.0);

        let cov_asym_d0 = CovarianceMatrix {
            dim: 2,
            data: vec![entry, entry, b_asym, 0.0],
        };
        assert_eq!(cov_asym_d0.portfolio_variance(&[0.0, 1.0]).unwrap(), 0.0);

        let cov_asym_d1 = CovarianceMatrix {
            dim: 2,
            data: vec![0.0, entry, b_asym, entry],
        };
        assert_eq!(cov_asym_d1.portfolio_variance(&[1.0, 0.0]).unwrap(), 0.0);
    }

    // Multi-column block where sum of a * w[j] for wi == 0.0 would overflow if accumulated.
    let cov_3 = CovarianceMatrix {
        dim: 3,
        data: vec![
            0.0, half_max, half_max, //
            half_max, 0.0, 0.0, //
            half_max, 0.0, 0.0,
        ],
    };
    assert_eq!(cov_3.portfolio_variance(&[0.0, 1.0, 1.0]).unwrap(), 0.0);
}

#[test]
fn issue238_half_weight_with_half_max_off_diagonal_avoids_two_times_sym_dot_overflow() {
    let half_max = f64::MAX / 2.0;
    let cov = CovarianceMatrix {
        dim: 2,
        data: vec![0.0, half_max, half_max, 0.0],
    };
    let var = cov.portfolio_variance(&[0.5, 1.0]).unwrap();
    assert_eq!(var, half_max);

    // Same for tolerated asymmetry (triggers per-element fallback when asym_dot overflows).
    let b_asym = half_max * (1.0 - 1.0e-12);
    let cov_asym = CovarianceMatrix {
        dim: 2,
        data: vec![0.0, half_max, b_asym, 0.0],
    };
    let var_asym = cov_asym.portfolio_variance(&[0.5, 1.0]).unwrap();
    assert!(var_asym.is_finite());
    let expected = 0.5 * half_max + 0.5 * b_asym;
    assert!((var_asym - expected).abs() <= half_max * 1.0e-15);
}

#[test]
fn issue238_small_weights_with_half_max_entries_return_exact_finite_value() {
    let half_max = f64::MAX / 2.0;
    let w_val = 1.0e-200_f64;
    let w = [w_val, w_val];

    let cov_off_only = CovarianceMatrix {
        dim: 2,
        data: vec![0.0, half_max, half_max, 0.0],
    };
    let var_off = cov_off_only.portfolio_variance(&w).unwrap();
    let half = w_val * (half_max * w_val);
    let expected_off = half + half;
    assert!(var_off.is_finite());
    assert_eq!(var_off, expected_off);

    let cov_all = CovarianceMatrix {
        dim: 2,
        data: vec![half_max, half_max, half_max, half_max],
    };
    let var_all = cov_all.portfolio_variance(&w).unwrap();
    let expected_all = half + half + half + half;
    assert!(var_all.is_finite());
    assert_eq!(var_all, expected_all);

    // Fallback when sym_dot overflows across multiple j while wi is tiny.
    let cov_3 = CovarianceMatrix {
        dim: 3,
        data: vec![
            0.0, half_max, half_max, //
            half_max, 0.0, 0.0, //
            half_max, 0.0, 0.0,
        ],
    };
    let var_3 = cov_3.portfolio_variance(&[w_val, 1.0, 1.0]).unwrap();
    let expected_3 = 4.0 * (w_val * half_max);
    assert!(var_3.is_finite());
    assert!((var_3 - expected_3).abs() <= expected_3 * 1.0e-15);

    // Fallback when half = wi * sym_dot overflows while a * (wi * wj) stays finite.
    let quarter_max = 0.25 * f64::MAX;
    let cov_q = CovarianceMatrix {
        dim: 2,
        data: vec![0.0, quarter_max, quarter_max, 0.0],
    };
    let big_pow2 = 2.0_f64.powi(600);
    let tiny_pow2 = 2.0_f64.powi(-600);
    let var_q = cov_q.portfolio_variance(&[big_pow2, tiny_pow2]).unwrap();
    assert_eq!(var_q, 0.5 * f64::MAX);
}

#[test]
fn issue238_truly_overflowing_variance_returns_non_finite_result() {
    let half_max = f64::MAX / 2.0;
    let cov_full = CovarianceMatrix {
        dim: 2,
        data: vec![half_max, half_max, half_max, half_max],
    };
    assert!(matches!(
        cov_full.portfolio_variance(&[1.0, 1.0]),
        Err(AnalyticsError::NonFiniteResult(_))
    ));

    let nine_e307 = 9.0e307_f64;
    let cov_off = CovarianceMatrix {
        dim: 2,
        data: vec![0.0, nine_e307, nine_e307, 0.0],
    };
    assert!(matches!(
        cov_off.portfolio_variance(&[1.0, 1.0]),
        Err(AnalyticsError::NonFiniteResult(_))
    ));
}

#[test]
fn issue238_invalid_entries_still_rejected_under_zero_weights() {
    let half_max = f64::MAX / 2.0;
    let zero_w = [0.0, 0.0];

    // Opposite-sign large entries near +-f64::MAX / 2 where (a - b).abs() overflows.
    let cov_opp = CovarianceMatrix {
        dim: 2,
        data: vec![half_max, half_max, -half_max, half_max],
    };
    assert!(matches!(
        cov_opp.portfolio_variance(&zero_w),
        Err(AnalyticsError::InvalidInput(_))
    ));

    // Even larger opposite-sign entries near +-0.75 * f64::MAX.
    let three_quarter_max = 0.75 * f64::MAX;
    let cov_opp_big = CovarianceMatrix {
        dim: 2,
        data: vec![
            three_quarter_max,
            three_quarter_max,
            -three_quarter_max,
            three_quarter_max,
        ],
    };
    assert!(matches!(
        cov_opp_big.portfolio_variance(&zero_w),
        Err(AnalyticsError::InvalidInput(_))
    ));

    // Asymmetry exceeding 1e-10 relative tolerance.
    let cov_asym_bad = CovarianceMatrix {
        dim: 2,
        data: vec![half_max, half_max, half_max * (1.0 - 1.0e-8), half_max],
    };
    assert!(matches!(
        cov_asym_bad.portfolio_variance(&zero_w),
        Err(AnalyticsError::InvalidInput(_))
    ));

    // Non-finite off-diagonal and diagonal entries under zero weights.
    for data in [
        vec![1.0, f64::NAN, 0.0, 1.0],
        vec![1.0, f64::INFINITY, f64::INFINITY, 1.0],
        vec![1.0, f64::NEG_INFINITY, f64::NEG_INFINITY, 1.0],
        vec![f64::NAN, 0.0, 0.0, 1.0],
        vec![1.0, 0.0, 0.0, f64::INFINITY],
    ] {
        let cov = CovarianceMatrix { dim: 2, data };
        assert!(matches!(
            cov.portfolio_variance(&zero_w),
            Err(AnalyticsError::InvalidInput(_))
        ));
    }

    // Off-diagonal 64x64 block asymmetry still rejected when all weights are zero.
    let n = 70_usize;
    let mut big_data = vec![0.0_f64; n * n];
    for i in 0..n {
        big_data[i * n + i] = 1.0;
    }
    big_data[2 * n + 66] = 1.0;
    big_data[66 * n + 2] = -1.0;
    let cov_big = CovarianceMatrix {
        dim: n,
        data: big_data,
    };
    assert!(matches!(
        cov_big.portfolio_variance(&vec![0.0; n]),
        Err(AnalyticsError::InvalidInput(_))
    ));
}
