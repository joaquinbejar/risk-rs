//! Python bindings for the completeness modes and the reduction exemption of `StressEngine`.

use pyo3::prelude::*;
use pyo3::types::PyAny;
use risk_portfolio::{MissingStressInput, StressBudgetApproval, StressMode};

use crate::portfolio::{PyStressReport, opt_decimal_to_py};

#[pyclass(
    name = "StressMode",
    module = "risk_rs._risk_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum PyStressMode {
    Permissive = 0,
    RequireShocks = 1,
    Strict = 2,
}

impl From<PyStressMode> for StressMode {
    fn from(v: PyStressMode) -> Self {
        match v {
            PyStressMode::Permissive => StressMode::Permissive,
            PyStressMode::RequireShocks => StressMode::RequireShocks,
            PyStressMode::Strict => StressMode::Strict,
        }
    }
}

impl From<StressMode> for PyStressMode {
    fn from(v: StressMode) -> Self {
        match v {
            StressMode::Permissive => PyStressMode::Permissive,
            StressMode::RequireShocks => PyStressMode::RequireShocks,
            StressMode::Strict => PyStressMode::Strict,
        }
    }
}

#[pyclass(
    name = "MissingStressInput",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyMissingStressInput {
    pub(crate) inner: MissingStressInput,
}

#[pymethods]
impl PyMissingStressInput {
    #[getter]
    fn kind(&self) -> &'static str {
        match self.inner {
            MissingStressInput::Shock { .. } => "Shock",
            MissingStressInput::RepricedValue { .. } => "RepricedValue",
        }
    }

    #[getter]
    fn scenario_id(&self) -> u64 {
        match self.inner {
            MissingStressInput::Shock { scenario_id, .. }
            | MissingStressInput::RepricedValue { scenario_id, .. } => scenario_id,
        }
    }

    #[getter]
    fn underlying_id(&self) -> Option<u64> {
        match self.inner {
            MissingStressInput::Shock { underlying_id, .. } => Some(underlying_id.0),
            MissingStressInput::RepricedValue { .. } => None,
        }
    }

    #[getter]
    fn instrument_id(&self) -> Option<u64> {
        match self.inner {
            MissingStressInput::Shock { .. } => None,
            MissingStressInput::RepricedValue { instrument_id, .. } => Some(instrument_id.0),
        }
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

#[pyclass(name = "StressBudgetApproval", module = "risk_rs._risk_rs", eq, frozen)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PyStressBudgetApproval {
    pub(crate) inner: StressBudgetApproval,
}

#[pymethods]
impl PyStressBudgetApproval {
    #[getter]
    fn report(&self) -> PyStressReport {
        PyStressReport {
            inner: self.inner.report.clone(),
        }
    }

    #[getter]
    fn reduced_from<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyAny>>> {
        opt_decimal_to_py(py, self.inner.reduced_from)
    }
}

/// Registers the stress mode classes.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyStressMode>()?;
    m.add_class::<PyMissingStressInput>()?;
    m.add_class::<PyStressBudgetApproval>()?;
    Ok(())
}
