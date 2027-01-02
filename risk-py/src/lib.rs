//! Python bindings (`risk-py` / `risk_rs._risk_rs`) for `risk-core`, `risk-portfolio`, and `risk-analytics`.

#![deny(unsafe_code)]

mod action_quota;
mod analytics;
mod core;
mod errors;
mod isolated;
mod portfolio;

use pyo3::prelude::*;

#[pymodule]
fn _risk_rs(py: Python<'_>, m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    errors::register(py, m)?;
    core::register(m)?;
    action_quota::register(m)?;
    isolated::register(m)?;
    portfolio::register(m)?;
    analytics::register(m)?;
    Ok(())
}
