//! Python bindings for the Greeks limits of each underlying (`risk-portfolio`).

use std::collections::BTreeMap;

use pyo3::prelude::*;
use pyo3::types::PyAny;
use risk_core::UnderlyingId;
use risk_portfolio::{PerUnderlyingGreeksLimits, UnderlyingGreeksLimits};

use crate::portfolio::{opt_decimal_to_py, opt_py_to_decimal};

#[pyclass(
    name = "UnderlyingGreeksLimits",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(crate) struct PyUnderlyingGreeksLimits {
    inner: UnderlyingGreeksLimits,
}

#[pymethods]
impl PyUnderlyingGreeksLimits {
    #[new]
    #[pyo3(signature = (
        max_abs_delta = None,
        max_abs_dollar_delta = None,
        max_abs_gamma = None,
        max_abs_dollar_gamma = None,
        max_abs_vega = None,
        max_abs_theta = None,
        max_short_gamma = None,
        max_short_dollar_gamma = None,
        max_short_vega = None,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        max_abs_delta: Option<&Bound<'_, PyAny>>,
        max_abs_dollar_delta: Option<&Bound<'_, PyAny>>,
        max_abs_gamma: Option<&Bound<'_, PyAny>>,
        max_abs_dollar_gamma: Option<&Bound<'_, PyAny>>,
        max_abs_vega: Option<&Bound<'_, PyAny>>,
        max_abs_theta: Option<&Bound<'_, PyAny>>,
        max_short_gamma: Option<&Bound<'_, PyAny>>,
        max_short_dollar_gamma: Option<&Bound<'_, PyAny>>,
        max_short_vega: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        Ok(Self {
            inner: UnderlyingGreeksLimits {
                max_abs_delta: opt_py_to_decimal(max_abs_delta)?,
                max_abs_dollar_delta: opt_py_to_decimal(max_abs_dollar_delta)?,
                max_abs_gamma: opt_py_to_decimal(max_abs_gamma)?,
                max_abs_dollar_gamma: opt_py_to_decimal(max_abs_dollar_gamma)?,
                max_abs_vega: opt_py_to_decimal(max_abs_vega)?,
                max_abs_theta: opt_py_to_decimal(max_abs_theta)?,
                max_short_gamma: opt_py_to_decimal(max_short_gamma)?,
                max_short_dollar_gamma: opt_py_to_decimal(max_short_dollar_gamma)?,
                max_short_vega: opt_py_to_decimal(max_short_vega)?,
            },
        })
    }

    #[getter]
    fn max_abs_delta<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyAny>>> {
        opt_decimal_to_py(py, self.inner.max_abs_delta)
    }

    #[getter]
    fn max_abs_dollar_delta<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyAny>>> {
        opt_decimal_to_py(py, self.inner.max_abs_dollar_delta)
    }

    #[getter]
    fn max_abs_gamma<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyAny>>> {
        opt_decimal_to_py(py, self.inner.max_abs_gamma)
    }

    #[getter]
    fn max_abs_dollar_gamma<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyAny>>> {
        opt_decimal_to_py(py, self.inner.max_abs_dollar_gamma)
    }

    #[getter]
    fn max_abs_vega<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyAny>>> {
        opt_decimal_to_py(py, self.inner.max_abs_vega)
    }

    #[getter]
    fn max_abs_theta<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyAny>>> {
        opt_decimal_to_py(py, self.inner.max_abs_theta)
    }

    #[getter]
    fn max_short_gamma<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyAny>>> {
        opt_decimal_to_py(py, self.inner.max_short_gamma)
    }

    #[getter]
    fn max_short_dollar_gamma<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyAny>>> {
        opt_decimal_to_py(py, self.inner.max_short_dollar_gamma)
    }

    #[getter]
    fn max_short_vega<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyAny>>> {
        opt_decimal_to_py(py, self.inner.max_short_vega)
    }
}

#[pyclass(
    name = "PerUnderlyingGreeksLimits",
    module = "risk_rs._risk_rs",
    eq,
    frozen
)]
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct PyPerUnderlyingGreeksLimits {
    pub(crate) inner: PerUnderlyingGreeksLimits,
}

#[pymethods]
impl PyPerUnderlyingGreeksLimits {
    #[new]
    #[pyo3(signature = (default_limits = None, by_underlying = None))]
    fn new(
        default_limits: Option<PyUnderlyingGreeksLimits>,
        by_underlying: Option<BTreeMap<u64, PyUnderlyingGreeksLimits>>,
    ) -> Self {
        Self {
            inner: PerUnderlyingGreeksLimits {
                default_limits: default_limits.map(|l| l.inner),
                by_underlying: by_underlying
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(id, l)| (UnderlyingId(id), l.inner))
                    .collect(),
            },
        }
    }

    #[getter]
    fn default_limits(&self) -> Option<PyUnderlyingGreeksLimits> {
        self.inner
            .default_limits
            .map(|inner| PyUnderlyingGreeksLimits { inner })
    }

    #[getter]
    fn by_underlying(&self) -> BTreeMap<u64, PyUnderlyingGreeksLimits> {
        self.inner
            .by_underlying
            .iter()
            .map(|(id, &inner)| (id.0, PyUnderlyingGreeksLimits { inner }))
            .collect()
    }

    fn limits_for(&self, underlying_id: u64) -> Option<PyUnderlyingGreeksLimits> {
        self.inner
            .limits_for(UnderlyingId(underlying_id))
            .map(|&inner| PyUnderlyingGreeksLimits { inner })
    }
}

/// Registers the per-underlying limit classes.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyUnderlyingGreeksLimits>()?;
    m.add_class::<PyPerUnderlyingGreeksLimits>()?;
    Ok(())
}
