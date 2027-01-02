//! Overflowing losses and reports are errors, never `Ok(inf)` (#283).

#![cfg(feature = "analytics")]
#![allow(clippy::float_arithmetic)]

use risk_rs::{
    AnalyticsError, CovarianceMatrix, FullRevalPricer, PositionRevalPricer, RevalPortfolio,
    RevalPosition, parametric_var_es,
};

fn position(quantity: f64, multiplier: f64) -> RevalPosition {
    RevalPosition {
        quantity,
        multiplier,
        current_value: 2.0,
        value_floor: None,
    }
}

#[test]
fn a_position_loss_that_overflows_is_an_error() {
    for quantity in [1e200, -1e200] {
        let portfolio =
            RevalPortfolio::new(vec![position(quantity, 1e200)], |_, _| Ok(1.0)).unwrap();
        assert!(matches!(
            portfolio.scenario_loss(&[0.01]),
            Err(AnalyticsError::NonFiniteResult(_))
        ));
        let mut losses = [0.0];
        assert!(matches!(
            portfolio.position_losses(&[0.01], &mut losses),
            Err(AnalyticsError::NonFiniteResult(_))
        ));
    }
}

#[test]
fn a_portfolio_sum_that_overflows_is_an_error() {
    let portfolio = RevalPortfolio::new(vec![position(1e308, 1.0); 2], |_, _| Ok(1.0)).unwrap();
    let mut losses = [0.0; 2];
    portfolio.position_losses(&[0.01], &mut losses).unwrap();
    assert_eq!(losses, [1e308; 2]);
    assert!(matches!(
        portfolio.scenario_loss(&[0.01]),
        Err(AnalyticsError::NonFiniteResult(_))
    ));
}

#[test]
fn a_parametric_report_that_overflows_is_an_error() {
    // The variance is finite, but the mean return of the portfolio is not.
    let cov = CovarianceMatrix::from_flat(1, vec![1e-4]).unwrap();
    assert!(matches!(
        parametric_var_es(&[1e200], &cov, &[1e150], 0.99),
        Err(AnalyticsError::NonFiniteResult(_))
    ));
    assert!(parametric_var_es(&[1e100], &cov, &[1e150], 0.99).is_ok());
}
