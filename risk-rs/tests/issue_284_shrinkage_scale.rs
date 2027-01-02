//! Ledoit-Wolf shrinkage intensity does not depend on the scale of the returns (#284).

#![cfg(feature = "analytics")]
#![allow(clippy::float_arithmetic)]

use risk_rs::{ledoit_wolf_constant_correlation, ledoit_wolf_scaled_identity};

const T_OBS: usize = 8;
const N_ASSETS: usize = 3;
const BASE: [f64; T_OBS * N_ASSETS] = [
    0.01, 0.02, -0.01, //
    -0.02, 0.01, 0.03, //
    0.03, -0.01, 0.01, //
    -0.01, -0.02, -0.02, //
    0.02, 0.03, 0.00, //
    -0.03, -0.01, 0.02, //
    0.01, -0.02, -0.03, //
    0.00, 0.01, 0.01,
];

fn scaled(scale: f64) -> Vec<f64> {
    BASE.iter().map(|x| x * scale).collect()
}

const SCALES: [f64; 9] = [1e-120, 1e-90, 1e-30, 0.5, 3.0, 2e78, 3e78, 1e120, 1e150];

#[test]
fn constant_correlation_intensity_is_scale_invariant() {
    let (_, base, _) = ledoit_wolf_constant_correlation(&BASE, T_OBS, N_ASSETS).unwrap();
    assert!((base - 0.891_576_755_226).abs() < 1e-12, "{base}");
    for scale in SCALES {
        let (cov, delta, pd) =
            ledoit_wolf_constant_correlation(&scaled(scale), T_OBS, N_ASSETS).unwrap();
        assert!((delta - base).abs() < 1e-12, "scale {scale}: {delta}");
        assert!(pd, "scale {scale}");
        assert!(cov.data.iter().all(|v| v.is_finite()));
    }
}

#[test]
fn a_power_of_two_keeps_every_bit_of_the_intensity() {
    let (_, base, _) = ledoit_wolf_constant_correlation(&BASE, T_OBS, N_ASSETS).unwrap();
    for exponent in [-300, -20, 20, 300] {
        let scale = 2.0_f64.powi(exponent);
        let (_, delta, _) =
            ledoit_wolf_constant_correlation(&scaled(scale), T_OBS, N_ASSETS).unwrap();
        assert_eq!(delta.to_bits(), base.to_bits(), "2^{exponent}");
    }
}

#[test]
fn scaled_identity_intensity_is_scale_invariant() {
    // One asset is ten times more volatile, so the intensity is well below one.
    let panel = |scale: f64| -> Vec<f64> {
        BASE.iter()
            .enumerate()
            .map(|(i, x)| x * scale * if i % N_ASSETS == 0 { 10.0 } else { 1.0 })
            .collect()
    };
    let (_, base) = ledoit_wolf_scaled_identity(&panel(1.0), T_OBS, N_ASSETS).unwrap();
    assert!(base > 0.0 && base < 0.9, "{base}");
    for scale in SCALES {
        let (_, delta) = ledoit_wolf_scaled_identity(&panel(scale), T_OBS, N_ASSETS).unwrap();
        assert!((delta - base).abs() < 1e-12, "scale {scale}: {delta}");
    }
}
