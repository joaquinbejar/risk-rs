//! Python bindings for filtered returns and full-repricing VaR / ES (`risk-analytics`).

use std::cell::RefCell;

use pyo3::PyTraverseError;
use pyo3::exceptions::PyTypeError;
use pyo3::gc::PyVisit;
use pyo3::prelude::*;
use pyo3::types::PyAny;
use risk_analytics::{
    AggregateRevalPricer, AnalyticsError as RustAnalyticsError, FullRevalPricer,
    FullRevalTailReport, PositionRevalPricer, RevalPortfolio, RevalPosition,
    filtered_historical_full_reval_var_es, filtered_historical_returns,
    filtered_historical_var_es_with_warmup, historical_full_reval_var_es,
};

use crate::analytics::{
    PyEmpiricalTailReport, PyFullRevalCallback, extract_f64_vec, extract_returns_panel,
};
use crate::errors::analytics_error_to_py;

type UnitValueFn<'a> = Box<dyn Fn(usize, &[f64]) -> Result<f64, RustAnalyticsError> + 'a>;

#[pyclass(
    name = "RevalPosition",
    module = "risk_rs._risk_rs",
    eq,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PyRevalPosition {
    inner: RevalPosition,
}

#[pymethods]
impl PyRevalPosition {
    #[new]
    #[pyo3(signature = (quantity, multiplier, current_value, value_floor = None))]
    fn new(quantity: f64, multiplier: f64, current_value: f64, value_floor: Option<f64>) -> Self {
        Self {
            inner: RevalPosition {
                quantity,
                multiplier,
                current_value,
                value_floor,
            },
        }
    }

    #[getter]
    fn quantity(&self) -> f64 {
        self.inner.quantity
    }

    #[getter]
    fn multiplier(&self) -> f64 {
        self.inner.multiplier
    }

    #[getter]
    fn current_value(&self) -> f64 {
        self.inner.current_value
    }

    #[getter]
    fn value_floor(&self) -> Option<f64> {
        self.inner.value_floor
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// Positions plus the Python callable `unit_value(position_index, returns) -> float`.
#[pyclass(name = "RevalPortfolio", module = "risk_rs._risk_rs", frozen)]
pub(crate) struct PyRevalPortfolio {
    positions: Vec<RevalPosition>,
    unit_value: Py<PyAny>,
}

impl PyRevalPortfolio {
    /// Runs `f` on the Rust portfolio. An exception raised by the Python callable is returned as
    /// it is, in place of the error it caused in the estimator.
    fn with_book<R>(
        &self,
        py: Python<'_>,
        f: impl FnOnce(&RevalPortfolio<UnitValueFn<'_>>) -> Result<R, RustAnalyticsError>,
    ) -> PyResult<R> {
        let raised: RefCell<Option<PyErr>> = RefCell::new(None);
        let unit_value: UnitValueFn<'_> = Box::new(|index, returns| {
            self.unit_value
                .bind(py)
                .call1((index, returns.to_vec()))
                .and_then(|value| value.extract::<f64>())
                .map_err(|err| {
                    raised.replace(Some(err));
                    RustAnalyticsError::InvalidInput("Python unit_value callback failed")
                })
        });
        let result = RevalPortfolio::new(self.positions.clone(), unit_value).and_then(|b| f(&b));
        match raised.take() {
            Some(err) => Err(err),
            None => result.map_err(analytics_error_to_py),
        }
    }
}

#[pymethods]
impl PyRevalPortfolio {
    #[new]
    fn new(
        py: Python<'_>,
        positions: Vec<PyRevalPosition>,
        unit_value: Py<PyAny>,
    ) -> PyResult<Self> {
        if !unit_value.bind(py).is_callable() {
            return Err(PyTypeError::new_err("unit_value must be callable"));
        }
        let book = Self {
            positions: positions.into_iter().map(|p| p.inner).collect(),
            unit_value,
        };
        // Reports an invalid position here rather than at the first evaluation.
        book.with_book(py, |_| Ok(()))?;
        Ok(book)
    }

    #[getter]
    fn positions(&self) -> Vec<PyRevalPosition> {
        self.positions
            .iter()
            .map(|&inner| PyRevalPosition { inner })
            .collect()
    }

    fn position_losses(&self, py: Python<'_>, returns: &Bound<'_, PyAny>) -> PyResult<Vec<f64>> {
        let shock = extract_f64_vec(returns, "returns")?;
        self.with_book(py, |book| {
            let mut losses = vec![0.0_f64; book.position_count()];
            book.position_losses(&shock, &mut losses)?;
            Ok(losses)
        })
    }

    /// Lets the portfolio be the `pricer` of `monte_carlo_var_es`.
    fn scenario_loss(&self, py: Python<'_>, returns: &Bound<'_, PyAny>) -> PyResult<f64> {
        let shock = extract_f64_vec(returns, "returns")?;
        self.with_book(py, |book| book.scenario_loss(&shock))
    }

    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        visit.call(&self.unit_value)
    }
}

#[pyclass(name = "FullRevalTailReport", module = "risk_rs._risk_rs", eq, frozen)]
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PyFullRevalTailReport {
    inner: FullRevalTailReport,
}

#[pymethods]
impl PyFullRevalTailReport {
    #[getter]
    fn var(&self) -> f64 {
        self.inner.var
    }

    #[getter]
    fn expected_shortfall(&self) -> f64 {
        self.inner.expected_shortfall
    }

    #[getter]
    fn component_es(&self) -> Vec<f64> {
        self.inner.component_es.clone()
    }

    #[getter]
    fn tail_rows(&self) -> Vec<usize> {
        self.inner.tail_rows.clone()
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// Runs `f` with a `RevalPortfolio`, or with any portfolio-level pricer as a single position.
///
/// The interpreter stays attached because every scenario calls back into Python.
fn with_pricer(
    pricer: &Bound<'_, PyAny>,
    f: impl FnOnce(&dyn PositionRevalPricer) -> Result<FullRevalTailReport, RustAnalyticsError>,
) -> PyResult<PyFullRevalTailReport> {
    let inner = if let Ok(book) = pricer.cast::<PyRevalPortfolio>() {
        book.get().with_book(pricer.py(), |b| f(b))?
    } else {
        let callback = PyFullRevalCallback::new(pricer);
        let result = f(&AggregateRevalPricer(&callback));
        callback.finish(result)?
    };
    Ok(PyFullRevalTailReport { inner })
}

#[pyfunction]
#[pyo3(name = "historical_full_reval_var_es", signature = (returns, pricer, alpha, *, t_obs = None, n_factors = None))]
fn py_historical_full_reval_var_es(
    returns: &Bound<'_, PyAny>,
    pricer: &Bound<'_, PyAny>,
    alpha: f64,
    t_obs: Option<usize>,
    n_factors: Option<usize>,
) -> PyResult<PyFullRevalTailReport> {
    let (flat, t, n) = extract_returns_panel(returns, t_obs, n_factors)?;
    with_pricer(pricer, |p| {
        historical_full_reval_var_es(&flat, t, n, p, alpha)
    })
}

#[pyfunction]
#[pyo3(name = "filtered_historical_full_reval_var_es", signature = (returns, pricer, alpha, decay_lambda, warmup_obs, *, t_obs = None, n_factors = None))]
fn py_filtered_historical_full_reval_var_es(
    returns: &Bound<'_, PyAny>,
    pricer: &Bound<'_, PyAny>,
    alpha: f64,
    decay_lambda: f64,
    warmup_obs: usize,
    t_obs: Option<usize>,
    n_factors: Option<usize>,
) -> PyResult<PyFullRevalTailReport> {
    let (flat, t, n) = extract_returns_panel(returns, t_obs, n_factors)?;
    with_pricer(pricer, |p| {
        filtered_historical_full_reval_var_es(&flat, t, n, p, alpha, decay_lambda, warmup_obs)
    })
}

/// Returns the filtered panel as rows, ready to be passed back as `returns`.
#[pyfunction]
#[pyo3(name = "filtered_historical_returns", signature = (returns, decay_lambda, warmup_obs, *, t_obs = None, n_assets = None))]
fn py_filtered_historical_returns(
    py: Python<'_>,
    returns: &Bound<'_, PyAny>,
    decay_lambda: f64,
    warmup_obs: usize,
    t_obs: Option<usize>,
    n_assets: Option<usize>,
) -> PyResult<Vec<Vec<f64>>> {
    let (flat, t, n) = extract_returns_panel(returns, t_obs, n_assets)?;
    let filtered = py
        .detach(|| filtered_historical_returns(&flat, t, n, decay_lambda, warmup_obs))
        .map_err(analytics_error_to_py)?;
    // A panel without columns was already rejected; `max` only keeps the chunk size non-zero.
    Ok(filtered.chunks(n.max(1)).map(<[f64]>::to_vec).collect())
}

#[pyfunction]
#[pyo3(name = "filtered_historical_var_es_with_warmup", signature = (returns, weights, alpha, decay_lambda, warmup_obs, fd_eps = 1e-4, *, t_obs = None, n_assets = None))]
#[allow(clippy::too_many_arguments)]
fn py_filtered_historical_var_es_with_warmup(
    py: Python<'_>,
    returns: &Bound<'_, PyAny>,
    weights: &Bound<'_, PyAny>,
    alpha: f64,
    decay_lambda: f64,
    warmup_obs: usize,
    fd_eps: f64,
    t_obs: Option<usize>,
    n_assets: Option<usize>,
) -> PyResult<PyEmpiricalTailReport> {
    let (flat, t, n) = extract_returns_panel(returns, t_obs, n_assets)?;
    let w = extract_f64_vec(weights, "weights")?;
    py.detach(|| {
        filtered_historical_var_es_with_warmup(
            &flat,
            t,
            n,
            &w,
            alpha,
            decay_lambda,
            warmup_obs,
            fd_eps,
        )
    })
    .map(|inner| PyEmpiricalTailReport { inner })
    .map_err(analytics_error_to_py)
}

/// Registers the full-repricing classes and functions.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyRevalPosition>()?;
    m.add_class::<PyRevalPortfolio>()?;
    m.add_class::<PyFullRevalTailReport>()?;
    m.add_function(wrap_pyfunction!(py_historical_full_reval_var_es, m)?)?;
    m.add_function(wrap_pyfunction!(
        py_filtered_historical_full_reval_var_es,
        m
    )?)?;
    m.add_function(wrap_pyfunction!(py_filtered_historical_returns, m)?)?;
    m.add_function(wrap_pyfunction!(
        py_filtered_historical_var_es_with_warmup,
        m
    )?)?;
    Ok(())
}
