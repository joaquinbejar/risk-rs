//! Expected shortfall close to `f64::MAX` stays finite (#286).

#![cfg(feature = "analytics")]
#![allow(clippy::float_arithmetic)]

use risk_rs::{RevalPortfolio, RevalPosition, historical_full_reval_var_es};

#[test]
fn full_revaluation_shortfall_does_not_overflow() {
    let position = RevalPosition {
        quantity: 1e308,
        multiplier: 1.0,
        current_value: 2.0,
        value_floor: None,
    };
    let portfolio = RevalPortfolio::new(vec![position], |_, _| Ok(1.0)).unwrap();
    let report =
        historical_full_reval_var_es(&[0.01, 0.02, 0.03, 0.04], 4, 1, &portfolio, 0.5).unwrap();
    assert_eq!(report.var, 1e308);
    assert_eq!(report.expected_shortfall, 1e308);
    assert_eq!(report.component_es, [1e308]);
}
