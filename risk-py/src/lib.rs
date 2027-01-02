//! Python bindings (`risk-py` / `risk_rs._risk_rs`) for `risk-core`, `risk-portfolio`, and `risk-analytics`.

#![deny(unsafe_code)]

mod action_quota;
mod adl;
mod analytics;
mod core;
mod errors;
mod funding;
mod isolated;
mod liquidation;
mod market;
mod open_interest;
mod portfolio;
mod reval;
mod sizing;
mod stress_mode;
mod underlying_limits;

use pyo3::prelude::*;

#[pymodule]
fn _risk_rs(py: Python<'_>, m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    errors::register(py, m)?;
    core::register(m)?;
    action_quota::register(m)?;
    adl::register(m)?;
    market::register(m)?;
    open_interest::register(m)?;
    isolated::register(m)?;
    liquidation::register(m)?;
    funding::register(m)?;
    portfolio::register(m)?;
    stress_mode::register(m)?;
    underlying_limits::register(m)?;
    sizing::register(m)?;
    analytics::register(m)?;
    reval::register(m)?;
    Ok(())
}
