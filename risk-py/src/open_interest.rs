//! Python types for the open interest limit of `AdmissionGate`.

use pyo3::prelude::*;
use risk_core::{OpenInterestConfig, OpenInterestSource, OpenInterestUnit, OpenInterestUsage};

#[pyclass(
    name = "OpenInterestUnit",
    module = "risk_rs._risk_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum PyOpenInterestUnit {
    Lots = 0,
    Notional = 1,
}

#[pyclass(
    name = "OpenInterestSource",
    module = "risk_rs._risk_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum PyOpenInterestSource {
    ConservativeEstimate = 0,
    AccountCapacity = 1,
}

#[pyclass(
    name = "OpenInterestConfig",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyOpenInterestConfig {
    pub(crate) inner: OpenInterestConfig,
}

#[pymethods]
impl PyOpenInterestConfig {
    #[new]
    #[pyo3(signature = (
        max_data_age_ns,
        unit = PyOpenInterestUnit::Lots,
        source = PyOpenInterestSource::ConservativeEstimate,
    ))]
    fn new(max_data_age_ns: u64, unit: PyOpenInterestUnit, source: PyOpenInterestSource) -> Self {
        Self {
            inner: OpenInterestConfig {
                unit: match unit {
                    PyOpenInterestUnit::Lots => OpenInterestUnit::Lots,
                    PyOpenInterestUnit::Notional => OpenInterestUnit::Notional,
                },
                source: match source {
                    PyOpenInterestSource::ConservativeEstimate => {
                        OpenInterestSource::ConservativeEstimate
                    }
                    PyOpenInterestSource::AccountCapacity => OpenInterestSource::AccountCapacity,
                },
                max_data_age_ns,
            },
        }
    }

    #[getter]
    fn unit(&self) -> PyOpenInterestUnit {
        match self.inner.unit {
            OpenInterestUnit::Lots => PyOpenInterestUnit::Lots,
            OpenInterestUnit::Notional => PyOpenInterestUnit::Notional,
        }
    }

    #[getter]
    fn source(&self) -> PyOpenInterestSource {
        match self.inner.source {
            OpenInterestSource::ConservativeEstimate => PyOpenInterestSource::ConservativeEstimate,
            OpenInterestSource::AccountCapacity => PyOpenInterestSource::AccountCapacity,
        }
    }

    #[getter]
    fn max_data_age_ns(&self) -> u64 {
        self.inner.max_data_age_ns
    }
}

#[pyclass(
    name = "OpenInterestUsage",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyOpenInterestUsage {
    pub(crate) inner: OpenInterestUsage,
}

#[pymethods]
impl PyOpenInterestUsage {
    #[getter]
    fn resting_lots(&self) -> u128 {
        self.inner.resting_lots
    }

    #[getter]
    fn unconfirmed_fill_lots(&self) -> u128 {
        self.inner.unconfirmed_fill_lots
    }

    fn __repr__(&self) -> String {
        format!(
            "OpenInterestUsage(resting_lots={}, unconfirmed_fill_lots={})",
            self.inner.resting_lots, self.inner.unconfirmed_fill_lots
        )
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyOpenInterestUnit>()?;
    m.add_class::<PyOpenInterestSource>()?;
    m.add_class::<PyOpenInterestConfig>()?;
    m.add_class::<PyOpenInterestUsage>()?;
    Ok(())
}
