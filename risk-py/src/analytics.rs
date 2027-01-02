//! Python bindings for `risk-analytics` (VaR/ES, covariance, sizing, EVT/GPD, drawdown).

use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyAny, PySequence};
use risk_analytics::{
    AnalyticsError as RustAnalyticsError, CovarianceMatrix, DrawdownMetrics, EmpiricalTailReport,
    FullRevalPricer, GpdFit, ParametricVarReport, cholesky_lower, compute_drawdown_metrics,
    cornish_fisher_var, evt_var_es, ewma_covariance, filtered_historical_var_es, fit_gpd_pot,
    historical_var_es, kelly_weights, ledoit_wolf_constant_correlation,
    ledoit_wolf_scaled_identity, monte_carlo_var_es, norm_inv_cdf, norm_pdf, parametric_var_es,
    project_psd_jacobi, risk_parity_weights, sample_covariance, volatility_target_scale,
};

use crate::errors::analytics_error_to_py;

pub(crate) fn extract_f64_vec(obj: &Bound<'_, PyAny>, name: &str) -> PyResult<Vec<f64>> {
    if obj.is_instance_of::<pyo3::types::PyString>() || obj.is_instance_of::<pyo3::types::PyBytes>()
    {
        return Err(PyTypeError::new_err(format!(
            "{name} must be a sequence of floats"
        )));
    }
    let seq = obj.cast::<PySequence>()?;
    let len = seq.len()?;
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        out.push(seq.get_item(i)?.extract::<f64>()?);
    }
    Ok(out)
}

pub(crate) fn extract_returns_panel(
    returns: &Bound<'_, PyAny>,
    t_obs: Option<usize>,
    n_assets: Option<usize>,
) -> PyResult<(Vec<f64>, usize, usize)> {
    if returns.is_instance_of::<pyo3::types::PyString>()
        || returns.is_instance_of::<pyo3::types::PyBytes>()
    {
        return Err(PyTypeError::new_err(
            "returns must be a 1D or 2D sequence of floats",
        ));
    }
    let outer = returns.cast::<PySequence>()?;
    let outer_len = outer.len()?;
    if outer_len == 0 {
        return Err(analytics_error_to_py(RustAnalyticsError::InvalidInput(
            "returns panel must not be empty",
        )));
    }
    let first = outer.get_item(0)?;
    if let (Some(t), Some(n)) = (t_obs, n_assets)
        && first.extract::<f64>().is_ok()
    {
        let flat = extract_f64_vec(returns, "returns")?;
        return Ok((flat, t, n));
    }

    // 2D sequence of rows
    let first_seq = first.cast::<PySequence>().map_err(|_| {
        PyValueError::new_err(
            "returns must be a 2D sequence of rows, or a 1D flat sequence with t_obs and n_assets",
        )
    })?;
    let inferred_n = first_seq.len()?;
    let inferred_t = outer_len;
    if let Some(expected_t) = t_obs
        && expected_t != inferred_t
    {
        return Err(analytics_error_to_py(RustAnalyticsError::InvalidInput(
            "t_obs does not match outer length of 2D returns",
        )));
    }
    if let Some(expected_n) = n_assets
        && expected_n != inferred_n
    {
        return Err(analytics_error_to_py(RustAnalyticsError::InvalidInput(
            "n_assets does not match row length of 2D returns",
        )));
    }
    let mut flat = Vec::with_capacity(inferred_t.saturating_mul(inferred_n));
    for i in 0..inferred_t {
        let row_obj = outer.get_item(i)?;
        let row = row_obj.cast::<PySequence>()?;
        if row.len()? != inferred_n {
            return Err(analytics_error_to_py(RustAnalyticsError::InvalidInput(
                "returns panel rows must all have the same length",
            )));
        }
        for j in 0..inferred_n {
            flat.push(row.get_item(j)?.extract::<f64>()?);
        }
    }
    Ok((flat, inferred_t, inferred_n))
}

#[pyclass(
    name = "CovarianceMatrix",
    module = "risk_rs._risk_rs",
    eq,
    from_py_object
)]
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PyCovarianceMatrix {
    pub(crate) inner: CovarianceMatrix,
}

#[pymethods]
impl PyCovarianceMatrix {
    #[new]
    fn new(rows: &Bound<'_, PyAny>) -> PyResult<Self> {
        Self::from_rows(rows)
    }

    #[staticmethod]
    fn from_flat(dim: usize, data: &Bound<'_, PyAny>) -> PyResult<Self> {
        let flat = extract_f64_vec(data, "data")?;
        CovarianceMatrix::from_flat(dim, flat)
            .map(|inner| Self { inner })
            .map_err(analytics_error_to_py)
    }

    #[staticmethod]
    fn from_rows(rows: &Bound<'_, PyAny>) -> PyResult<Self> {
        let (flat, t, n) = extract_returns_panel(rows, None, None)?;
        if t != n {
            return Err(analytics_error_to_py(RustAnalyticsError::InvalidInput(
                "covariance matrix must be square N x N",
            )));
        }
        CovarianceMatrix::from_flat(n, flat)
            .map(|inner| Self { inner })
            .map_err(analytics_error_to_py)
    }

    #[getter]
    fn dim(&self) -> usize {
        self.inner.dim
    }

    #[getter]
    fn data(&self) -> Vec<f64> {
        self.inner.data.clone()
    }

    fn to_rows(&self) -> Vec<Vec<f64>> {
        let n = self.inner.dim;
        (0..n)
            .map(|i| self.inner.data[i * n..(i + 1) * n].to_vec())
            .collect()
    }

    fn get(&self, i: usize, j: usize) -> f64 {
        self.inner.get(i, j)
    }

    fn portfolio_variance(&self, weights: &Bound<'_, PyAny>) -> PyResult<f64> {
        let w = extract_f64_vec(weights, "weights")?;
        self.inner
            .portfolio_variance(&w)
            .map_err(analytics_error_to_py)
    }
}

#[pyclass(name = "ParametricVarReport", module = "risk_rs._risk_rs", eq)]
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PyParametricVarReport {
    inner: ParametricVarReport,
}

#[pymethods]
impl PyParametricVarReport {
    #[getter]
    fn var(&self) -> f64 {
        self.inner.var
    }

    #[getter]
    fn expected_shortfall(&self) -> f64 {
        self.inner.expected_shortfall
    }

    #[getter]
    fn portfolio_mean(&self) -> f64 {
        self.inner.portfolio_mean
    }

    #[getter]
    fn portfolio_vol(&self) -> f64 {
        self.inner.portfolio_vol
    }

    #[getter]
    fn marginal_var(&self) -> Vec<f64> {
        self.inner.marginal_var.clone()
    }

    #[getter]
    fn component_var(&self) -> Vec<f64> {
        self.inner.component_var.clone()
    }

    #[getter]
    fn incremental_var(&self) -> Vec<f64> {
        self.inner.incremental_var.clone()
    }
}

#[pyclass(name = "EmpiricalTailReport", module = "risk_rs._risk_rs", eq)]
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PyEmpiricalTailReport {
    pub(crate) inner: EmpiricalTailReport,
}

#[pymethods]
impl PyEmpiricalTailReport {
    #[getter]
    fn var(&self) -> f64 {
        self.inner.var
    }

    #[getter]
    fn expected_shortfall(&self) -> f64 {
        self.inner.expected_shortfall
    }

    #[getter]
    fn empirical_component_es(&self) -> Vec<f64> {
        self.inner.empirical_component_es.clone()
    }

    #[getter]
    fn empirical_marginal_var_fd(&self) -> Vec<f64> {
        self.inner.empirical_marginal_var_fd.clone()
    }
}

#[pyclass(name = "GpdFit", module = "risk_rs._risk_rs", eq, from_py_object)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PyGpdFit {
    inner: GpdFit,
}

#[pymethods]
impl PyGpdFit {
    #[new]
    fn new(xi: f64, beta: f64, threshold: f64, exceedance_prob: f64) -> Self {
        Self {
            inner: GpdFit {
                xi,
                beta,
                threshold,
                exceedance_prob,
            },
        }
    }

    #[getter]
    fn xi(&self) -> f64 {
        self.inner.xi
    }

    #[getter]
    fn beta(&self) -> f64 {
        self.inner.beta
    }

    #[getter]
    fn threshold(&self) -> f64 {
        self.inner.threshold
    }

    #[getter]
    fn exceedance_prob(&self) -> f64 {
        self.inner.exceedance_prob
    }
}

#[pyclass(name = "DrawdownMetrics", module = "risk_rs._risk_rs", eq)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PyDrawdownMetrics {
    inner: DrawdownMetrics,
}

#[pymethods]
impl PyDrawdownMetrics {
    #[getter]
    fn max_drawdown(&self) -> f64 {
        self.inner.max_drawdown
    }

    #[getter]
    fn max_drawdown_duration(&self) -> usize {
        self.inner.max_drawdown_duration
    }

    #[getter]
    fn ulcer_index(&self) -> f64 {
        self.inner.ulcer_index
    }

    #[getter]
    fn calmar_ratio(&self) -> Option<f64> {
        self.inner.calmar_ratio
    }

    #[getter]
    fn sterling_ratio(&self) -> Option<f64> {
        self.inner.sterling_ratio
    }
}

pub(crate) struct PyFullRevalCallback<'py> {
    obj: Bound<'py, PyAny>,
    is_callable: bool,
    last_err: std::cell::RefCell<Option<PyErr>>,
}

impl<'py> PyFullRevalCallback<'py> {
    pub(crate) fn new(pricer: &Bound<'py, PyAny>) -> Self {
        Self {
            is_callable: pricer.is_callable(),
            obj: pricer.clone(),
            last_err: std::cell::RefCell::new(None),
        }
    }

    /// Returns the exception raised by the pricer, if any, in place of `result`.
    pub(crate) fn finish<R>(&self, result: Result<R, RustAnalyticsError>) -> PyResult<R> {
        match self.last_err.take() {
            Some(err) => Err(err),
            None => result.map_err(analytics_error_to_py),
        }
    }
}

impl FullRevalPricer for PyFullRevalCallback<'_> {
    fn scenario_loss(&self, returns: &[f64]) -> Result<f64, RustAnalyticsError> {
        let arg = returns.to_vec();
        let res = if self.is_callable {
            self.obj.call1((arg,))
        } else {
            self.obj.call_method1("scenario_loss", (arg,))
        };
        match res.and_then(|v| v.extract::<f64>()) {
            Ok(loss) => Ok(loss),
            Err(e) => {
                if let Ok(mut slot) = self.last_err.try_borrow_mut()
                    && slot.is_none()
                {
                    *slot = Some(e);
                }
                Err(RustAnalyticsError::InvalidInput(
                    "Python pricer callback failed",
                ))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Analytics Functions
// ---------------------------------------------------------------------------

#[pyfunction]
#[pyo3(name = "norm_pdf")]
fn py_norm_pdf(z: f64) -> f64 {
    norm_pdf(z)
}

#[pyfunction]
#[pyo3(name = "norm_inv_cdf")]
fn py_norm_inv_cdf(p: f64) -> PyResult<f64> {
    norm_inv_cdf(p).map_err(analytics_error_to_py)
}

#[pyfunction]
#[pyo3(name = "parametric_var_es")]
fn py_parametric_var_es(
    py: Python<'_>,
    mean_returns: &Bound<'_, PyAny>,
    cov: &PyCovarianceMatrix,
    weights: &Bound<'_, PyAny>,
    alpha: f64,
) -> PyResult<PyParametricVarReport> {
    let means = extract_f64_vec(mean_returns, "mean_returns")?;
    let w = extract_f64_vec(weights, "weights")?;
    let cov_mat = cov.inner.clone();
    let report = py
        .detach(|| parametric_var_es(&means, &cov_mat, &w, alpha))
        .map_err(analytics_error_to_py)?;
    Ok(PyParametricVarReport { inner: report })
}

#[pyfunction]
#[pyo3(name = "cornish_fisher_var")]
fn py_cornish_fisher_var(
    mean: f64,
    std_dev: f64,
    skew: f64,
    excess_kurtosis: f64,
    alpha: f64,
) -> PyResult<f64> {
    cornish_fisher_var(mean, std_dev, skew, excess_kurtosis, alpha).map_err(analytics_error_to_py)
}

#[pyfunction]
#[pyo3(name = "historical_var_es", signature = (returns, weights, alpha, fd_eps = 1e-4, *, t_obs = None, n_assets = None))]
fn py_historical_var_es(
    py: Python<'_>,
    returns: &Bound<'_, PyAny>,
    weights: &Bound<'_, PyAny>,
    alpha: f64,
    fd_eps: f64,
    t_obs: Option<usize>,
    n_assets: Option<usize>,
) -> PyResult<PyEmpiricalTailReport> {
    let (flat, t, n) = extract_returns_panel(returns, t_obs, n_assets)?;
    let w = extract_f64_vec(weights, "weights")?;
    let report = py
        .detach(|| historical_var_es(&flat, t, n, &w, alpha, fd_eps))
        .map_err(analytics_error_to_py)?;
    Ok(PyEmpiricalTailReport { inner: report })
}

#[pyfunction]
#[pyo3(name = "filtered_historical_var_es", signature = (returns, weights, alpha, decay_lambda, fd_eps = 1e-4, *, t_obs = None, n_assets = None))]
#[allow(clippy::too_many_arguments)]
fn py_filtered_historical_var_es(
    py: Python<'_>,
    returns: &Bound<'_, PyAny>,
    weights: &Bound<'_, PyAny>,
    alpha: f64,
    decay_lambda: f64,
    fd_eps: f64,
    t_obs: Option<usize>,
    n_assets: Option<usize>,
) -> PyResult<PyEmpiricalTailReport> {
    let (flat, t, n) = extract_returns_panel(returns, t_obs, n_assets)?;
    let w = extract_f64_vec(weights, "weights")?;
    let report = py
        .detach(|| filtered_historical_var_es(&flat, t, n, &w, alpha, decay_lambda, fd_eps))
        .map_err(analytics_error_to_py)?;
    Ok(PyEmpiricalTailReport { inner: report })
}

#[pyfunction]
#[pyo3(name = "monte_carlo_var_es", signature = (mean_returns, cov, weights, num_paths, alpha, seed, pricer = None))]
#[allow(clippy::too_many_arguments)]
fn py_monte_carlo_var_es(
    py: Python<'_>,
    mean_returns: &Bound<'_, PyAny>,
    cov: &PyCovarianceMatrix,
    weights: &Bound<'_, PyAny>,
    num_paths: usize,
    alpha: f64,
    seed: u64,
    pricer: Option<&Bound<'_, PyAny>>,
) -> PyResult<PyEmpiricalTailReport> {
    let means = extract_f64_vec(mean_returns, "mean_returns")?;
    let w = extract_f64_vec(weights, "weights")?;
    let cov_mat = cov.inner.clone();
    if let Some(p_obj) = pricer {
        let cb = PyFullRevalCallback::new(p_obj);
        let res = monte_carlo_var_es(&means, &cov_mat, &w, num_paths, alpha, seed, Some(&cb));
        let report = cb.finish(res)?;
        Ok(PyEmpiricalTailReport { inner: report })
    } else {
        let report = py
            .detach(|| monte_carlo_var_es(&means, &cov_mat, &w, num_paths, alpha, seed, None))
            .map_err(analytics_error_to_py)?;
        Ok(PyEmpiricalTailReport { inner: report })
    }
}

#[pyfunction]
#[pyo3(name = "sample_covariance", signature = (returns, unbiased = true, *, t_obs = None, n_assets = None))]
fn py_sample_covariance(
    py: Python<'_>,
    returns: &Bound<'_, PyAny>,
    unbiased: bool,
    t_obs: Option<usize>,
    n_assets: Option<usize>,
) -> PyResult<PyCovarianceMatrix> {
    let (flat, t, n) = extract_returns_panel(returns, t_obs, n_assets)?;
    let mat = py
        .detach(|| sample_covariance(&flat, t, n, unbiased))
        .map_err(analytics_error_to_py)?;
    Ok(PyCovarianceMatrix { inner: mat })
}

#[pyfunction]
#[pyo3(name = "ewma_covariance", signature = (returns, decay_lambda, *, t_obs = None, n_assets = None))]
fn py_ewma_covariance(
    py: Python<'_>,
    returns: &Bound<'_, PyAny>,
    decay_lambda: f64,
    t_obs: Option<usize>,
    n_assets: Option<usize>,
) -> PyResult<PyCovarianceMatrix> {
    let (flat, t, n) = extract_returns_panel(returns, t_obs, n_assets)?;
    let mat = py
        .detach(|| ewma_covariance(&flat, t, n, decay_lambda))
        .map_err(analytics_error_to_py)?;
    Ok(PyCovarianceMatrix { inner: mat })
}

#[pyfunction]
#[pyo3(name = "ledoit_wolf_scaled_identity", signature = (returns, *, t_obs = None, n_assets = None))]
fn py_ledoit_wolf_scaled_identity(
    py: Python<'_>,
    returns: &Bound<'_, PyAny>,
    t_obs: Option<usize>,
    n_assets: Option<usize>,
) -> PyResult<(PyCovarianceMatrix, f64)> {
    let (flat, t, n) = extract_returns_panel(returns, t_obs, n_assets)?;
    let (mat, delta) = py
        .detach(|| ledoit_wolf_scaled_identity(&flat, t, n))
        .map_err(analytics_error_to_py)?;
    Ok((PyCovarianceMatrix { inner: mat }, delta))
}

#[pyfunction]
#[pyo3(name = "ledoit_wolf_constant_correlation", signature = (returns, *, t_obs = None, n_assets = None))]
fn py_ledoit_wolf_constant_correlation(
    py: Python<'_>,
    returns: &Bound<'_, PyAny>,
    t_obs: Option<usize>,
    n_assets: Option<usize>,
) -> PyResult<(PyCovarianceMatrix, f64, bool)> {
    let (flat, t, n) = extract_returns_panel(returns, t_obs, n_assets)?;
    let (mat, delta, pd) = py
        .detach(|| ledoit_wolf_constant_correlation(&flat, t, n))
        .map_err(analytics_error_to_py)?;
    Ok((PyCovarianceMatrix { inner: mat }, delta, pd))
}

#[pyfunction]
#[pyo3(name = "project_psd_jacobi", signature = (mat, floor_eig = 0.0))]
fn py_project_psd_jacobi(
    py: Python<'_>,
    mat: &PyCovarianceMatrix,
    floor_eig: f64,
) -> PyResult<PyCovarianceMatrix> {
    let owned = mat.inner.clone();
    let proj = py
        .detach(|| project_psd_jacobi(&owned, floor_eig))
        .map_err(analytics_error_to_py)?;
    Ok(PyCovarianceMatrix { inner: proj })
}

#[pyfunction]
#[pyo3(name = "cholesky_lower")]
fn py_cholesky_lower(py: Python<'_>, mat: &PyCovarianceMatrix) -> PyResult<Vec<f64>> {
    let owned = mat.inner.clone();
    py.detach(|| cholesky_lower(&owned))
        .map_err(analytics_error_to_py)
}

#[pyfunction]
#[pyo3(name = "kelly_weights", signature = (expected_returns, cov, fraction = 1.0))]
fn py_kelly_weights(
    py: Python<'_>,
    expected_returns: &Bound<'_, PyAny>,
    cov: &PyCovarianceMatrix,
    fraction: f64,
) -> PyResult<Vec<f64>> {
    let er = extract_f64_vec(expected_returns, "expected_returns")?;
    let owned = cov.inner.clone();
    py.detach(|| kelly_weights(&er, &owned, fraction))
        .map_err(analytics_error_to_py)
}

#[pyfunction]
#[pyo3(name = "risk_parity_weights", signature = (cov, max_iters = 1000, tol = 1e-10))]
fn py_risk_parity_weights(
    py: Python<'_>,
    cov: &PyCovarianceMatrix,
    max_iters: usize,
    tol: f64,
) -> PyResult<Vec<f64>> {
    let owned = cov.inner.clone();
    py.detach(|| risk_parity_weights(&owned, max_iters, tol))
        .map_err(analytics_error_to_py)
}

#[pyfunction]
#[pyo3(name = "volatility_target_scale")]
fn py_volatility_target_scale(realized_vol: f64, target_vol: f64, max_scale: f64) -> PyResult<f64> {
    volatility_target_scale(realized_vol, target_vol, max_scale).map_err(analytics_error_to_py)
}

#[pyfunction]
#[pyo3(name = "fit_gpd_pot")]
fn py_fit_gpd_pot(py: Python<'_>, losses: &Bound<'_, PyAny>, threshold: f64) -> PyResult<PyGpdFit> {
    let loss_vec = extract_f64_vec(losses, "losses")?;
    let fit = py
        .detach(|| fit_gpd_pot(&loss_vec, threshold))
        .map_err(analytics_error_to_py)?;
    Ok(PyGpdFit { inner: fit })
}

#[pyfunction]
#[pyo3(name = "evt_var_es")]
fn py_evt_var_es(fit: &PyGpdFit, alpha: f64) -> PyResult<(f64, f64)> {
    evt_var_es(&fit.inner, alpha).map_err(analytics_error_to_py)
}

#[pyfunction]
#[pyo3(name = "compute_drawdown_metrics", signature = (equity_curve, periods_per_year = 252.0))]
fn py_compute_drawdown_metrics(
    py: Python<'_>,
    equity_curve: &Bound<'_, PyAny>,
    periods_per_year: f64,
) -> PyResult<PyDrawdownMetrics> {
    let eq = extract_f64_vec(equity_curve, "equity_curve")?;
    let metrics = py
        .detach(|| compute_drawdown_metrics(&eq, periods_per_year))
        .map_err(analytics_error_to_py)?;
    Ok(PyDrawdownMetrics { inner: metrics })
}

/// Registers all `risk-analytics` types and functions on the `_risk_rs` module.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyCovarianceMatrix>()?;
    m.add_class::<PyParametricVarReport>()?;
    m.add_class::<PyEmpiricalTailReport>()?;
    m.add_class::<PyGpdFit>()?;
    m.add_class::<PyDrawdownMetrics>()?;

    m.add_function(wrap_pyfunction!(py_norm_pdf, m)?)?;
    m.add_function(wrap_pyfunction!(py_norm_inv_cdf, m)?)?;
    m.add_function(wrap_pyfunction!(py_parametric_var_es, m)?)?;
    m.add_function(wrap_pyfunction!(py_cornish_fisher_var, m)?)?;
    m.add_function(wrap_pyfunction!(py_historical_var_es, m)?)?;
    m.add_function(wrap_pyfunction!(py_filtered_historical_var_es, m)?)?;
    m.add_function(wrap_pyfunction!(py_monte_carlo_var_es, m)?)?;
    m.add_function(wrap_pyfunction!(py_sample_covariance, m)?)?;
    m.add_function(wrap_pyfunction!(py_ewma_covariance, m)?)?;
    m.add_function(wrap_pyfunction!(py_ledoit_wolf_scaled_identity, m)?)?;
    m.add_function(wrap_pyfunction!(py_ledoit_wolf_constant_correlation, m)?)?;
    m.add_function(wrap_pyfunction!(py_project_psd_jacobi, m)?)?;
    m.add_function(wrap_pyfunction!(py_cholesky_lower, m)?)?;
    m.add_function(wrap_pyfunction!(py_kelly_weights, m)?)?;
    m.add_function(wrap_pyfunction!(py_risk_parity_weights, m)?)?;
    m.add_function(wrap_pyfunction!(py_volatility_target_scale, m)?)?;
    m.add_function(wrap_pyfunction!(py_fit_gpd_pot, m)?)?;
    m.add_function(wrap_pyfunction!(py_evt_var_es, m)?)?;
    m.add_function(wrap_pyfunction!(py_compute_drawdown_metrics, m)?)?;
    Ok(())
}
