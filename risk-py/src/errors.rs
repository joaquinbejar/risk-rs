//! Python exception hierarchy for `risk_rs`.

use pyo3::create_exception;
use pyo3::exceptions::PyException;
use pyo3::prelude::*;
use risk_analytics::AnalyticsError as RustAnalyticsError;
use risk_core::RiskError;

create_exception!(risk_rs._risk_rs, RiskRsError, PyException);
create_exception!(risk_rs._risk_rs, InvalidConfigError, RiskRsError);
create_exception!(risk_rs._risk_rs, InvalidInputError, RiskRsError);
create_exception!(risk_rs._risk_rs, ArithmeticOverflowError, RiskRsError);
create_exception!(risk_rs._risk_rs, HostViewError, RiskRsError);
create_exception!(risk_rs._risk_rs, FeeModelError, RiskRsError);
create_exception!(risk_rs._risk_rs, MarginOracleError, RiskRsError);
create_exception!(risk_rs._risk_rs, OrderNotFoundError, RiskRsError);
create_exception!(risk_rs._risk_rs, ReconciliationError, RiskRsError);
create_exception!(risk_rs._risk_rs, HoldError, RiskRsError);
create_exception!(risk_rs._risk_rs, HoldTableFullError, RiskRsError);
create_exception!(risk_rs._risk_rs, PrivilegedCapError, RiskRsError);
create_exception!(risk_rs._risk_rs, AnalyticsError, RiskRsError);
create_exception!(risk_rs._risk_rs, NotPositiveDefiniteError, AnalyticsError);
create_exception!(risk_rs._risk_rs, NonMonotoneExpansionError, AnalyticsError);
create_exception!(risk_rs._risk_rs, ConvergenceFailedError, AnalyticsError);
create_exception!(risk_rs._risk_rs, NonFiniteResultError, AnalyticsError);

/// Converts a `risk_core::RiskError` into the matching `RiskRsError` subclass.
pub(crate) fn risk_error_to_py(err: RiskError) -> PyErr {
    let msg = err.to_string();
    match err {
        RiskError::InvalidConfig(_) => InvalidConfigError::new_err(msg),
        RiskError::InvalidInput(_) => InvalidInputError::new_err(msg),
        RiskError::ArithmeticOverflow => ArithmeticOverflowError::new_err(msg),
        RiskError::HostView(_) => HostViewError::new_err(msg),
        RiskError::FeeModel(_) => FeeModelError::new_err(msg),
        RiskError::MarginOracle(_) => MarginOracleError::new_err(msg),
        RiskError::ReconciliationMismatch { .. } => ReconciliationError::new_err(msg),
        RiskError::OrderNotFound(_) => OrderNotFoundError::new_err(msg),
    }
}

/// Converts a `risk_analytics::AnalyticsError` into the matching `AnalyticsError` / `RiskRsError` subclass.
pub(crate) fn analytics_error_to_py(err: RustAnalyticsError) -> PyErr {
    let msg = err.to_string();
    match err {
        RustAnalyticsError::InvalidInput(_) => InvalidInputError::new_err(msg),
        RustAnalyticsError::NotPositiveDefinite(_) => NotPositiveDefiniteError::new_err(msg),
        RustAnalyticsError::NonMonotoneExpansion => NonMonotoneExpansionError::new_err(msg),
        RustAnalyticsError::ConvergenceFailed(_) => ConvergenceFailedError::new_err(msg),
        RustAnalyticsError::NonFiniteResult(_) => NonFiniteResultError::new_err(msg),
    }
}

/// Registers all exception types on the `_risk_rs` Python module.
pub(crate) fn register(py: Python<'_>, m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("RiskRsError", py.get_type::<RiskRsError>())?;
    m.add("InvalidConfigError", py.get_type::<InvalidConfigError>())?;
    m.add("InvalidInputError", py.get_type::<InvalidInputError>())?;
    m.add(
        "ArithmeticOverflowError",
        py.get_type::<ArithmeticOverflowError>(),
    )?;
    m.add("HostViewError", py.get_type::<HostViewError>())?;
    m.add("FeeModelError", py.get_type::<FeeModelError>())?;
    m.add("MarginOracleError", py.get_type::<MarginOracleError>())?;
    m.add("OrderNotFoundError", py.get_type::<OrderNotFoundError>())?;
    m.add("ReconciliationError", py.get_type::<ReconciliationError>())?;
    m.add("HoldError", py.get_type::<HoldError>())?;
    m.add("HoldTableFullError", py.get_type::<HoldTableFullError>())?;
    m.add("PrivilegedCapError", py.get_type::<PrivilegedCapError>())?;
    m.add("AnalyticsError", py.get_type::<AnalyticsError>())?;
    m.add(
        "NotPositiveDefiniteError",
        py.get_type::<NotPositiveDefiniteError>(),
    )?;
    m.add(
        "NonMonotoneExpansionError",
        py.get_type::<NonMonotoneExpansionError>(),
    )?;
    m.add(
        "ConvergenceFailedError",
        py.get_type::<ConvergenceFailedError>(),
    )?;
    m.add(
        "NonFiniteResultError",
        py.get_type::<NonFiniteResultError>(),
    )?;
    Ok(())
}
