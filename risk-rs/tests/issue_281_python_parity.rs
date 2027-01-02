//! Reference numbers shared with `risk-py/tests/test_issue_281_parity.py` (#281).
//!
//! Both files build the same inputs and assert the same constants, so a binding that changes a
//! result, an argument order, or a default fails on the Python side only.

#![cfg(feature = "analytics")]
#![allow(clippy::float_arithmetic)]

use risk_rs::analytics::{
    AnalyticsError, RevalPortfolio, RevalPosition, filtered_historical_full_reval_var_es,
    filtered_historical_returns, filtered_historical_var_es_with_warmup,
    historical_full_reval_var_es,
};

const T_OBS: usize = 24;
const FILTERED_FIRST_ROW: [f64; 2] = [0.015374064846016403, -0.005569194269528709];
const FILTERED_LAST_ROW: [f64; 2] = [0.007846796498059005, 0.015317371407807473];
const WARMUP_VAR_ES: [f64; 2] = [0.014338987185488462, 0.015409676258665588];
const WARMUP_COMPONENT_ES: [f64; 2] = [0.013097216906045782, 0.002312459352619807];
const FULL_VAR_ES: [f64; 2] = [70.5, 73.2];
const FULL_COMPONENT_ES: [f64; 2] = [74.25, -1.05];
const FULL_TAIL_ROWS: [usize; 4] = [22, 11, 0, 8];
const FILTERED_FULL_VAR_ES: [f64; 2] = [69.22508718589718, 72.78625283445955];
const FILTERED_FULL_COMPONENT_ES: [f64; 2] = [73.55707261866615, -0.7708197842066038];
const FILTERED_FULL_TAIL_ROWS: [usize; 3] = [22, 11, 8];

fn panel() -> Vec<f64> {
    (0..24_u32)
        .flat_map(|t| {
            [
                (f64::from((t * 7) % 11) - 5.0) * 0.004,
                (f64::from((t * 5) % 13) - 6.0) * 0.003,
            ]
        })
        .collect()
}

/// A long call with a floor and a short linear position.
fn book() -> RevalPortfolio<impl Fn(usize, &[f64]) -> Result<f64, AnalyticsError>> {
    let positions = vec![
        RevalPosition {
            quantity: 3.0,
            multiplier: 10.0,
            current_value: 2.5,
            value_floor: Some(0.0),
        },
        RevalPosition {
            quantity: -2.0,
            multiplier: 1.0,
            current_value: 50.0,
            value_floor: None,
        },
    ];
    RevalPortfolio::new(positions, |i, r: &[f64]| {
        Ok(if i == 0 {
            100.0 * (1.0 + r[0]) - 98.0 + 20.0 * r[1]
        } else {
            50.0 * (1.0 + r[1])
        })
    })
    .unwrap()
}

fn assert_all_close(actual: &[f64], expected: &[f64]) {
    assert_eq!(actual.len(), expected.len());
    for (a, e) in actual.iter().zip(expected) {
        assert!(
            (a - e).abs() <= 1e-12,
            "expected {expected:?}, got {actual:?}"
        );
    }
}

#[test]
fn filtered_returns_and_warmup_reference() {
    let returns = panel();
    let filtered = filtered_historical_returns(&returns, T_OBS, 2, 0.94, 6).unwrap();
    assert_eq!(filtered.len(), 18 * 2);
    assert_all_close(&filtered[..2], &FILTERED_FIRST_ROW);
    assert_all_close(&filtered[34..], &FILTERED_LAST_ROW);

    let report =
        filtered_historical_var_es_with_warmup(&returns, T_OBS, 2, &[0.7, 0.3], 0.8, 0.94, 6, 1e-4)
            .unwrap();
    assert_all_close(&[report.var, report.expected_shortfall], &WARMUP_VAR_ES);
    assert_all_close(&report.empirical_component_es, &WARMUP_COMPONENT_ES);
}

#[test]
fn full_reval_reference() {
    let returns = panel();
    let full = historical_full_reval_var_es(&returns, T_OBS, 2, &book(), 0.8).unwrap();
    assert_all_close(&[full.var, full.expected_shortfall], &FULL_VAR_ES);
    assert_all_close(&full.component_es, &FULL_COMPONENT_ES);
    assert_eq!(full.tail_rows, FULL_TAIL_ROWS);

    let filtered =
        filtered_historical_full_reval_var_es(&returns, T_OBS, 2, &book(), 0.8, 0.94, 6).unwrap();
    assert_all_close(
        &[filtered.var, filtered.expected_shortfall],
        &FILTERED_FULL_VAR_ES,
    );
    assert_all_close(&filtered.component_es, &FILTERED_FULL_COMPONENT_ES);
    assert_eq!(filtered.tail_rows, FILTERED_FULL_TAIL_ROWS);
}
