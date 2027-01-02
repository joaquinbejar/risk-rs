//! Python bindings for `risk-portfolio` (`Decimal` Greeks, stress testing, concentration checks, and `MarginRsOracle`).

use std::collections::BTreeMap;

use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyAny, PyDict, PySequence, PyType};
#[cfg(feature = "margin")]
use risk_core::{
    AccountId, CollateralPool, InstrumentLeverage, MarginOracle, MarginQuery, PositionEntry,
    RestingOrderExposure, RiskError,
};
use risk_core::{InstrumentId, UnderlyingId, VenueId};
#[cfg(feature = "margin")]
use risk_portfolio::MarginRsOracle;
use risk_portfolio::{
    Delta, ExpiryBucket, Gamma, GreeksLimits, GreeksPosition, GreeksTotals, PortfolioGreeks,
    RhoPerRatePoint, StressEngine, StressPosition, StressReport, StressScenario, ThetaPerDay,
    UnderlyingShock, UnitGreeks, Vanna, VegaPerVolPoint, VenueExposure, VenueExposureLimits, Volga,
    check_days_to_liquidate, check_oi_concentration, check_venue_exposure,
};
use rust_decimal::Decimal;

#[cfg(feature = "margin")]
use crate::core::{
    PyCollateralPool, PyFeeTreatment, PyFillSubsetSemantics, PyLeverage, PyLinearMarginTier,
    PyLinearTierTable, PyMarginResult, PyNewOrderInput, PyPositionEntry, PyRestingOrderExposure,
};
use crate::core::{PyRiskVerdict, PySide};
use crate::errors::risk_error_to_py;
use crate::stress_mode::{PyMissingStressInput, PyStressBudgetApproval, PyStressMode};
use crate::underlying_limits::PyPerUnderlyingGreeksLimits;

static DECIMAL_CLS: PyOnceLock<Py<PyType>> = PyOnceLock::new();

fn decimal_cls<'py>(py: Python<'py>) -> PyResult<&'py Bound<'py, PyType>> {
    DECIMAL_CLS
        .get_or_try_init(py, || -> PyResult<Py<PyType>> {
            let module = py.import("decimal")?;
            let cls = module.getattr("Decimal")?.cast_into::<PyType>()?;
            Ok(cls.unbind())
        })
        .map(|cls| cls.bind(py))
}

/// Converts a Python `decimal.Decimal` into `rust_decimal::Decimal` with zero rounding or float routing.
pub(crate) fn py_to_decimal(obj: &Bound<'_, PyAny>) -> PyResult<Decimal> {
    let py = obj.py();
    let cls = decimal_cls(py)?;
    if !obj.is_instance(cls)? {
        return Err(PyTypeError::new_err(
            "expected decimal.Decimal (float is not permitted for exact Decimal fields)",
        ));
    }
    let is_finite: bool = obj.call_method0("is_finite")?.extract()?;
    if !is_finite {
        return Err(PyValueError::new_err(
            "Decimal must be finite (NaN and Infinity are rejected)",
        ));
    }
    let tuple = obj.call_method0("as_tuple")?;
    let exp: i64 = tuple.getattr("exponent")?.extract()?;
    if exp < -28 {
        return Err(PyValueError::new_err(format!(
            "Decimal scale {} exceeds maximum supported scale 28",
            -exp
        )));
    }
    if exp > 29 {
        let is_zero: bool = obj.call_method0("is_zero")?.extract()?;
        if !is_zero {
            return Err(PyValueError::new_err(
                "Decimal mantissa exceeds 96-bit maximum",
            ));
        }
    }
    let raw_str = obj.str()?.extract::<String>()?;
    let parse_str = if raw_str.contains('e') || raw_str.contains('E') {
        obj.call_method1("__format__", ("f",))?
            .extract::<String>()?
    } else {
        raw_str
    };
    Decimal::from_str_exact(&parse_str)
        .map_err(|e| PyValueError::new_err(format!("Decimal out of 96-bit/scale-28 bounds: {e}")))
}

/// Converts `rust_decimal::Decimal` into an exact Python `decimal.Decimal`.
pub(crate) fn decimal_to_py<'py>(py: Python<'py>, val: Decimal) -> PyResult<Bound<'py, PyAny>> {
    decimal_cls(py)?.call1((val.to_string(),))
}

pub(crate) fn opt_py_to_decimal(obj: Option<&Bound<'_, PyAny>>) -> PyResult<Option<Decimal>> {
    obj.map(py_to_decimal).transpose()
}

pub(crate) fn opt_decimal_to_py<'py>(
    py: Python<'py>,
    val: Option<Decimal>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    val.map(|d| decimal_to_py(py, d)).transpose()
}

// ---------------------------------------------------------------------------
// ExpiryBucket, UnitGreeks, GreeksPosition, GreeksTotals, GreeksLimits, PortfolioGreeks
// ---------------------------------------------------------------------------

#[pyclass(
    name = "ExpiryBucket",
    module = "risk_rs._risk_rs",
    eq,
    eq_int,
    ord,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum PyExpiryBucket {
    ZeroToOneDay = 0,
    OneToSevenDays = 1,
    SevenToThirtyDays = 2,
    ThirtyToNinetyDays = 3,
    OverNinetyDays = 4,
}

impl From<PyExpiryBucket> for ExpiryBucket {
    fn from(v: PyExpiryBucket) -> Self {
        match v {
            PyExpiryBucket::ZeroToOneDay => ExpiryBucket::ZeroToOneDay,
            PyExpiryBucket::OneToSevenDays => ExpiryBucket::OneToSevenDays,
            PyExpiryBucket::SevenToThirtyDays => ExpiryBucket::SevenToThirtyDays,
            PyExpiryBucket::ThirtyToNinetyDays => ExpiryBucket::ThirtyToNinetyDays,
            PyExpiryBucket::OverNinetyDays => ExpiryBucket::OverNinetyDays,
        }
    }
}

impl From<ExpiryBucket> for PyExpiryBucket {
    fn from(v: ExpiryBucket) -> Self {
        match v {
            ExpiryBucket::ZeroToOneDay => PyExpiryBucket::ZeroToOneDay,
            ExpiryBucket::OneToSevenDays => PyExpiryBucket::OneToSevenDays,
            ExpiryBucket::SevenToThirtyDays => PyExpiryBucket::SevenToThirtyDays,
            ExpiryBucket::ThirtyToNinetyDays => PyExpiryBucket::ThirtyToNinetyDays,
            ExpiryBucket::OverNinetyDays => PyExpiryBucket::OverNinetyDays,
        }
    }
}

#[pymethods]
impl PyExpiryBucket {
    #[staticmethod]
    fn from_days(days_to_expiry: u32) -> Self {
        ExpiryBucket::from_days(days_to_expiry).into()
    }

    fn __repr__(&self) -> &'static str {
        match self {
            PyExpiryBucket::ZeroToOneDay => "ExpiryBucket.ZeroToOneDay",
            PyExpiryBucket::OneToSevenDays => "ExpiryBucket.OneToSevenDays",
            PyExpiryBucket::SevenToThirtyDays => "ExpiryBucket.SevenToThirtyDays",
            PyExpiryBucket::ThirtyToNinetyDays => "ExpiryBucket.ThirtyToNinetyDays",
            PyExpiryBucket::OverNinetyDays => "ExpiryBucket.OverNinetyDays",
        }
    }

    fn __str__(&self) -> &'static str {
        self.__repr__()
    }
}

#[pyclass(
    name = "UnitGreeks",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(crate) struct PyUnitGreeks {
    pub(crate) inner: UnitGreeks,
}

#[pymethods]
impl PyUnitGreeks {
    #[new]
    #[pyo3(signature = (
        delta = None,
        gamma = None,
        vega = None,
        theta = None,
        rho = None,
        vanna = None,
        volga = None,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        delta: Option<&Bound<'_, PyAny>>,
        gamma: Option<&Bound<'_, PyAny>>,
        vega: Option<&Bound<'_, PyAny>>,
        theta: Option<&Bound<'_, PyAny>>,
        rho: Option<&Bound<'_, PyAny>>,
        vanna: Option<&Bound<'_, PyAny>>,
        volga: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        Ok(Self {
            inner: UnitGreeks {
                delta: Delta(opt_py_to_decimal(delta)?.unwrap_or(Decimal::ZERO)),
                gamma: Gamma(opt_py_to_decimal(gamma)?.unwrap_or(Decimal::ZERO)),
                vega: VegaPerVolPoint(opt_py_to_decimal(vega)?.unwrap_or(Decimal::ZERO)),
                theta: ThetaPerDay(opt_py_to_decimal(theta)?.unwrap_or(Decimal::ZERO)),
                rho: RhoPerRatePoint(opt_py_to_decimal(rho)?.unwrap_or(Decimal::ZERO)),
                vanna: Vanna(opt_py_to_decimal(vanna)?.unwrap_or(Decimal::ZERO)),
                volga: Volga(opt_py_to_decimal(volga)?.unwrap_or(Decimal::ZERO)),
            },
        })
    }

    #[getter]
    fn delta<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.delta.0)
    }

    #[getter]
    fn gamma<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.gamma.0)
    }

    #[getter]
    fn vega<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.vega.0)
    }

    #[getter]
    fn theta<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.theta.0)
    }

    #[getter]
    fn rho<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.rho.0)
    }

    #[getter]
    fn vanna<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.vanna.0)
    }

    #[getter]
    fn volga<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.volga.0)
    }
}

#[pyclass(
    name = "GreeksPosition",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyGreeksPosition {
    pub(crate) inner: GreeksPosition,
}

#[pymethods]
impl PyGreeksPosition {
    #[new]
    #[pyo3(signature = (
        instrument_id,
        underlying_id,
        bucket,
        contracts,
        multiplier,
        underlying_price,
        beta = None,
        unit_greeks = None,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        instrument_id: u64,
        underlying_id: u64,
        bucket: PyExpiryBucket,
        contracts: &Bound<'_, PyAny>,
        multiplier: &Bound<'_, PyAny>,
        underlying_price: &Bound<'_, PyAny>,
        beta: Option<&Bound<'_, PyAny>>,
        unit_greeks: Option<PyUnitGreeks>,
    ) -> PyResult<Self> {
        Ok(Self {
            inner: GreeksPosition {
                instrument_id: InstrumentId(instrument_id),
                underlying_id: UnderlyingId(underlying_id),
                bucket: bucket.into(),
                contracts: py_to_decimal(contracts)?,
                multiplier: py_to_decimal(multiplier)?,
                underlying_price: py_to_decimal(underlying_price)?,
                beta: opt_py_to_decimal(beta)?.unwrap_or(Decimal::ONE),
                unit_greeks: unit_greeks.map_or_else(UnitGreeks::default, |u| u.inner),
            },
        })
    }

    #[getter]
    fn instrument_id(&self) -> u64 {
        self.inner.instrument_id.0
    }

    #[getter]
    fn underlying_id(&self) -> u64 {
        self.inner.underlying_id.0
    }

    #[getter]
    fn bucket(&self) -> PyExpiryBucket {
        self.inner.bucket.into()
    }
}

#[pyclass(
    name = "GreeksTotals",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(crate) struct PyGreeksTotals {
    pub(crate) inner: GreeksTotals,
}

#[pymethods]
impl PyGreeksTotals {
    #[staticmethod]
    fn from_scaled(
        scale: &Bound<'_, PyAny>,
        underlying_price: &Bound<'_, PyAny>,
        beta: &Bound<'_, PyAny>,
        unit_greeks: &PyUnitGreeks,
    ) -> PyResult<Self> {
        GreeksTotals::from_scaled(
            py_to_decimal(scale)?,
            py_to_decimal(underlying_price)?,
            py_to_decimal(beta)?,
            &unit_greeks.inner,
        )
        .map(|inner| Self { inner })
        .map_err(risk_error_to_py)
    }

    #[getter]
    fn net_delta<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.net_delta)
    }

    #[getter]
    fn dollar_delta<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.dollar_delta)
    }

    #[getter]
    fn beta_weighted_dollar_delta<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.beta_weighted_dollar_delta)
    }

    #[getter]
    fn net_gamma<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.net_gamma)
    }

    #[getter]
    fn one_pct_dollar_gamma<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.one_pct_dollar_gamma)
    }

    #[getter]
    fn vega<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.vega)
    }

    #[getter]
    fn theta<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.theta)
    }

    #[getter]
    fn rho<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.rho)
    }

    #[getter]
    fn vanna<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.vanna)
    }

    #[getter]
    fn volga<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.volga)
    }
}

#[pyclass(name = "GreeksLimits", module = "risk_rs._risk_rs", eq, from_py_object)]
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct PyGreeksLimits {
    pub(crate) inner: GreeksLimits,
}

#[pymethods]
impl PyGreeksLimits {
    #[new]
    #[pyo3(signature = (
        max_abs_delta = None,
        max_abs_dollar_delta = None,
        max_abs_beta_dollar_delta = None,
        max_abs_gamma = None,
        max_abs_dollar_gamma = None,
        max_abs_vega = None,
        max_abs_theta = None,
        bucket_limits = None,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        max_abs_delta: Option<&Bound<'_, PyAny>>,
        max_abs_dollar_delta: Option<&Bound<'_, PyAny>>,
        max_abs_beta_dollar_delta: Option<&Bound<'_, PyAny>>,
        max_abs_gamma: Option<&Bound<'_, PyAny>>,
        max_abs_dollar_gamma: Option<&Bound<'_, PyAny>>,
        max_abs_vega: Option<&Bound<'_, PyAny>>,
        max_abs_theta: Option<&Bound<'_, PyAny>>,
        bucket_limits: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let mut parsed_buckets = BTreeMap::new();
        if let Some(dict) = bucket_limits {
            for (k, v) in dict.iter() {
                let bucket: PyExpiryBucket = k.extract()?;
                let (g_obj, v_obj): (Option<Bound<'_, PyAny>>, Option<Bound<'_, PyAny>>) =
                    v.extract()?;
                let g_dec = opt_py_to_decimal(g_obj.as_ref())?;
                let v_dec = opt_py_to_decimal(v_obj.as_ref())?;
                parsed_buckets.insert(bucket.into(), (g_dec, v_dec));
            }
        }
        Ok(Self {
            inner: GreeksLimits {
                max_abs_delta: opt_py_to_decimal(max_abs_delta)?,
                max_abs_dollar_delta: opt_py_to_decimal(max_abs_dollar_delta)?,
                max_abs_beta_dollar_delta: opt_py_to_decimal(max_abs_beta_dollar_delta)?,
                max_abs_gamma: opt_py_to_decimal(max_abs_gamma)?,
                max_abs_dollar_gamma: opt_py_to_decimal(max_abs_dollar_gamma)?,
                max_abs_vega: opt_py_to_decimal(max_abs_vega)?,
                max_abs_theta: opt_py_to_decimal(max_abs_theta)?,
                bucket_limits: parsed_buckets,
            },
        })
    }
}

#[pyclass(name = "PortfolioGreeks", module = "risk_rs._risk_rs", eq)]
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct PyPortfolioGreeks {
    inner: PortfolioGreeks,
}

#[pymethods]
impl PyPortfolioGreeks {
    #[new]
    fn new() -> Self {
        Self {
            inner: PortfolioGreeks::default(),
        }
    }

    #[staticmethod]
    fn from_positions(positions: &Bound<'_, PyAny>) -> PyResult<Self> {
        let seq = positions.cast::<PySequence>()?;
        let mut raw = Vec::with_capacity(seq.len()?);
        for i in 0..seq.len()? {
            raw.push(seq.get_item(i)?.extract::<PyGreeksPosition>()?.inner);
        }
        PortfolioGreeks::from_positions(&raw)
            .map(|inner| Self { inner })
            .map_err(risk_error_to_py)
    }

    #[getter]
    fn totals(&self) -> PyGreeksTotals {
        PyGreeksTotals {
            inner: self.inner.totals,
        }
    }

    #[getter]
    fn by_bucket<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let d = PyDict::new(py);
        for (bucket, totals) in &self.inner.by_bucket {
            d.set_item(
                PyExpiryBucket::from(*bucket),
                PyGreeksTotals { inner: *totals },
            )?;
        }
        Ok(d)
    }

    #[getter]
    fn by_underlying_bucket<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let d = PyDict::new(py);
        for ((uid, bucket), totals) in &self.inner.by_underlying_bucket {
            d.set_item(
                (uid.0, PyExpiryBucket::from(*bucket)),
                PyGreeksTotals { inner: *totals },
            )?;
        }
        Ok(d)
    }

    fn apply_fill(
        &mut self,
        underlying_id: u64,
        bucket: PyExpiryBucket,
        delta: PyGreeksTotals,
    ) -> PyResult<()> {
        self.inner
            .apply_fill(UnderlyingId(underlying_id), bucket.into(), delta.inner)
            .map_err(risk_error_to_py)
    }

    #[pyo3(signature = (
        limits,
        underlying_id,
        bucket,
        side,
        qty_contracts,
        multiplier,
        underlying_price,
        beta,
        unit_greeks,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn evaluate_with_greeks(
        &self,
        limits: &PyGreeksLimits,
        underlying_id: u64,
        bucket: PyExpiryBucket,
        side: PySide,
        qty_contracts: &Bound<'_, PyAny>,
        multiplier: &Bound<'_, PyAny>,
        underlying_price: &Bound<'_, PyAny>,
        beta: &Bound<'_, PyAny>,
        unit_greeks: &PyUnitGreeks,
    ) -> PyResult<PyRiskVerdict> {
        let res = self.inner.evaluate_with_greeks(
            &limits.inner,
            UnderlyingId(underlying_id),
            bucket.into(),
            side.into(),
            py_to_decimal(qty_contracts)?,
            py_to_decimal(multiplier)?,
            py_to_decimal(underlying_price)?,
            py_to_decimal(beta)?,
            &unit_greeks.inner,
        );
        Ok(res.into())
    }

    fn underlying_totals(&self, underlying_id: u64) -> PyResult<PyGreeksTotals> {
        self.inner
            .underlying_totals(UnderlyingId(underlying_id))
            .map(|inner| PyGreeksTotals { inner })
            .map_err(risk_error_to_py)
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_with_underlying_limits(
        &self,
        limits: &PyGreeksLimits,
        underlying_limits: &PyPerUnderlyingGreeksLimits,
        underlying_id: u64,
        bucket: PyExpiryBucket,
        side: PySide,
        qty_contracts: &Bound<'_, PyAny>,
        multiplier: &Bound<'_, PyAny>,
        underlying_price: &Bound<'_, PyAny>,
        beta: &Bound<'_, PyAny>,
        unit_greeks: &PyUnitGreeks,
    ) -> PyResult<PyRiskVerdict> {
        let res = self.inner.evaluate_with_underlying_limits(
            &limits.inner,
            &underlying_limits.inner,
            UnderlyingId(underlying_id),
            bucket.into(),
            side.into(),
            py_to_decimal(qty_contracts)?,
            py_to_decimal(multiplier)?,
            py_to_decimal(underlying_price)?,
            py_to_decimal(beta)?,
            &unit_greeks.inner,
        );
        Ok(res.into())
    }
}

// ---------------------------------------------------------------------------
// StressEngine & Stress Types
// ---------------------------------------------------------------------------

#[pyclass(
    name = "UnderlyingShock",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(crate) struct PyUnderlyingShock {
    pub(crate) inner: UnderlyingShock,
}

#[pymethods]
impl PyUnderlyingShock {
    #[new]
    #[pyo3(signature = (spot_return, vol_point_shift = None))]
    fn new(
        spot_return: &Bound<'_, PyAny>,
        vol_point_shift: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        Ok(Self {
            inner: UnderlyingShock {
                spot_return: py_to_decimal(spot_return)?,
                vol_point_shift: opt_py_to_decimal(vol_point_shift)?.unwrap_or(Decimal::ZERO),
            },
        })
    }

    #[getter]
    fn spot_return<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.spot_return)
    }

    #[getter]
    fn vol_point_shift<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.vol_point_shift)
    }
}

#[pyclass(
    name = "StressScenario",
    module = "risk_rs._risk_rs",
    eq,
    from_py_object
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PyStressScenario {
    pub(crate) inner: StressScenario,
}

#[pymethods]
impl PyStressScenario {
    #[new]
    #[pyo3(signature = (scenario_id, underlying_shocks = None, full_repriced_values = None))]
    fn new(
        scenario_id: u64,
        underlying_shocks: Option<BTreeMap<u64, PyUnderlyingShock>>,
        full_repriced_values: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let mut shocks = BTreeMap::new();
        if let Some(m) = underlying_shocks {
            for (uid, shock) in m {
                shocks.insert(UnderlyingId(uid), shock.inner);
            }
        }
        let mut repriced = BTreeMap::new();
        if let Some(dict) = full_repriced_values {
            for (k, v) in dict.iter() {
                let iid: u64 = k.extract()?;
                let dec = py_to_decimal(&v)?;
                repriced.insert(InstrumentId(iid), dec);
            }
        }
        Ok(Self {
            inner: StressScenario {
                scenario_id,
                underlying_shocks: shocks,
                full_repriced_values: repriced,
            },
        })
    }

    #[getter]
    fn scenario_id(&self) -> u64 {
        self.inner.scenario_id
    }

    #[getter]
    fn underlying_shocks(&self) -> BTreeMap<u64, PyUnderlyingShock> {
        self.inner
            .underlying_shocks
            .iter()
            .map(|(uid, &inner)| (uid.0, PyUnderlyingShock { inner }))
            .collect()
    }

    #[getter]
    fn full_repriced_values<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let d = PyDict::new(py);
        for (iid, value) in &self.inner.full_repriced_values {
            d.set_item(iid.0, decimal_to_py(py, *value)?)?;
        }
        Ok(d)
    }

    #[staticmethod]
    fn joint_spot_vol_grid(
        first_scenario_id: u64,
        underlyings: Vec<u64>,
        spot_returns: Vec<Bound<'_, PyAny>>,
        vol_point_shifts: Vec<Bound<'_, PyAny>>,
    ) -> PyResult<Vec<Self>> {
        let ids: Vec<UnderlyingId> = underlyings.into_iter().map(UnderlyingId).collect();
        let spots: Vec<Decimal> = spot_returns
            .iter()
            .map(py_to_decimal)
            .collect::<PyResult<_>>()?;
        let vols: Vec<Decimal> = vol_point_shifts
            .iter()
            .map(py_to_decimal)
            .collect::<PyResult<_>>()?;
        StressScenario::joint_spot_vol_grid(first_scenario_id, &ids, &spots, &vols)
            .map(|grid| grid.into_iter().map(|inner| Self { inner }).collect())
            .map_err(risk_error_to_py)
    }
}

#[pyclass(
    name = "StressPosition",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyStressPosition {
    pub(crate) inner: StressPosition,
}

#[pymethods]
impl PyStressPosition {
    #[new]
    #[pyo3(signature = (
        instrument_id,
        underlying_id,
        contracts,
        multiplier,
        current_value,
        spot_price,
        unit_greeks = None,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        instrument_id: u64,
        underlying_id: u64,
        contracts: &Bound<'_, PyAny>,
        multiplier: &Bound<'_, PyAny>,
        current_value: &Bound<'_, PyAny>,
        spot_price: &Bound<'_, PyAny>,
        unit_greeks: Option<PyUnitGreeks>,
    ) -> PyResult<Self> {
        Ok(Self {
            inner: StressPosition {
                instrument_id: InstrumentId(instrument_id),
                underlying_id: UnderlyingId(underlying_id),
                contracts: py_to_decimal(contracts)?,
                multiplier: py_to_decimal(multiplier)?,
                current_value: py_to_decimal(current_value)?,
                spot_price: py_to_decimal(spot_price)?,
                unit_greeks: unit_greeks.map_or_else(UnitGreeks::default, |u| u.inner),
            },
        })
    }
}

#[pyclass(name = "StressReport", module = "risk_rs._risk_rs", eq)]
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct PyStressReport {
    pub(crate) inner: StressReport,
}

#[pymethods]
impl PyStressReport {
    #[getter]
    fn worst_case_loss<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.worst_case_loss)
    }

    #[getter]
    fn worst_scenario_id(&self) -> Option<u64> {
        self.inner.worst_scenario_id
    }

    #[getter]
    fn scenario_pnls<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let d = PyDict::new(py);
        for (sid, pnl) in &self.inner.scenario_pnls {
            d.set_item(*sid, decimal_to_py(py, *pnl)?)?;
        }
        Ok(d)
    }

    #[getter]
    fn worst_scenario_by_underlying<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let d = PyDict::new(py);
        for (uid, val) in &self.inner.worst_scenario_by_underlying {
            d.set_item(uid.0, decimal_to_py(py, *val)?)?;
        }
        Ok(d)
    }
}

#[pyclass(name = "StressEngine", module = "risk_rs._risk_rs")]
#[derive(Debug, Clone)]
pub(crate) struct PyStressEngine {
    inner: StressEngine,
}

#[pymethods]
impl PyStressEngine {
    #[new]
    fn new(scenarios: &Bound<'_, PyAny>) -> PyResult<Self> {
        let seq = scenarios.cast::<PySequence>()?;
        let mut raw = Vec::with_capacity(seq.len()?);
        for i in 0..seq.len()? {
            raw.push(seq.get_item(i)?.extract::<PyStressScenario>()?.inner);
        }
        Ok(Self {
            inner: StressEngine::new(raw),
        })
    }

    fn evaluate(&self, py: Python<'_>, positions: &Bound<'_, PyAny>) -> PyResult<PyStressReport> {
        let seq = positions.cast::<PySequence>()?;
        let mut raw = Vec::with_capacity(seq.len()?);
        for i in 0..seq.len()? {
            raw.push(seq.get_item(i)?.extract::<PyStressPosition>()?.inner);
        }
        let engine = &self.inner;
        let report = py
            .detach(|| engine.evaluate(&raw))
            .map_err(risk_error_to_py)?;
        Ok(PyStressReport { inner: report })
    }

    fn check_stress_budget(
        &self,
        py: Python<'_>,
        positions_with_candidate: &Bound<'_, PyAny>,
        stress_budget: &Bound<'_, PyAny>,
    ) -> PyResult<(PyRiskVerdict, Option<PyStressReport>)> {
        let seq = positions_with_candidate.cast::<PySequence>()?;
        let mut raw = Vec::with_capacity(seq.len()?);
        for i in 0..seq.len()? {
            raw.push(seq.get_item(i)?.extract::<PyStressPosition>()?.inner);
        }
        let budget = py_to_decimal(stress_budget)?;
        let engine = &self.inner;
        let res = py.detach(|| engine.check_stress_budget(&raw, budget));
        match res {
            Ok(report) => Ok((
                PyRiskVerdict::from(Ok(())),
                Some(PyStressReport { inner: report }),
            )),
            Err(reason) => Ok((PyRiskVerdict::from(Err(reason)), None)),
        }
    }

    /// Returns a copy of the engine that evaluates under `mode`.
    fn with_mode(&self, mode: PyStressMode) -> Self {
        Self {
            inner: self.inner.clone().with_mode(mode.into()),
        }
    }

    #[getter]
    fn mode(&self) -> PyStressMode {
        self.inner.mode().into()
    }

    fn missing_inputs(
        &self,
        py: Python<'_>,
        positions: Vec<PyStressPosition>,
    ) -> Vec<PyMissingStressInput> {
        let raw: Vec<StressPosition> = positions.into_iter().map(|p| p.inner).collect();
        let engine = &self.inner;
        py.detach(|| engine.missing_inputs(&raw))
            .into_iter()
            .map(|inner| PyMissingStressInput { inner })
            .collect()
    }

    fn check_stress_budget_allowing_reduction(
        &self,
        py: Python<'_>,
        current_positions: Vec<PyStressPosition>,
        positions_with_candidate: Vec<PyStressPosition>,
        stress_budget: &Bound<'_, PyAny>,
    ) -> PyResult<(PyRiskVerdict, Option<PyStressBudgetApproval>)> {
        let current: Vec<StressPosition> = current_positions.into_iter().map(|p| p.inner).collect();
        let candidate: Vec<StressPosition> = positions_with_candidate
            .into_iter()
            .map(|p| p.inner)
            .collect();
        let budget = py_to_decimal(stress_budget)?;
        let engine = &self.inner;
        let res = py
            .detach(|| engine.check_stress_budget_allowing_reduction(&current, &candidate, budget));
        match res {
            Ok(inner) => Ok((
                PyRiskVerdict::from(Ok(())),
                Some(PyStressBudgetApproval { inner }),
            )),
            Err(reason) => Ok((PyRiskVerdict::from(Err(reason)), None)),
        }
    }
}

// ---------------------------------------------------------------------------
// Concentration & Venue Checks
// ---------------------------------------------------------------------------

#[pyclass(
    name = "VenueExposure",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyVenueExposure {
    pub(crate) inner: VenueExposure,
}

#[pymethods]
impl PyVenueExposure {
    #[new]
    fn new(
        venue: u64,
        net_equity: &Bound<'_, PyAny>,
        margin_posted: &Bound<'_, PyAny>,
        gross_notional: &Bound<'_, PyAny>,
    ) -> PyResult<Self> {
        Ok(Self {
            inner: VenueExposure {
                venue: VenueId(venue),
                net_equity: py_to_decimal(net_equity)?,
                margin_posted: py_to_decimal(margin_posted)?,
                gross_notional: py_to_decimal(gross_notional)?,
            },
        })
    }

    #[getter]
    fn venue(&self) -> u64 {
        self.inner.venue.0
    }

    #[getter]
    fn net_equity<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.net_equity)
    }

    #[getter]
    fn margin_posted<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.margin_posted)
    }

    #[getter]
    fn gross_notional<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.gross_notional)
    }
}

#[pyclass(
    name = "VenueExposureLimits",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(crate) struct PyVenueExposureLimits {
    pub(crate) inner: VenueExposureLimits,
}

#[pymethods]
impl PyVenueExposureLimits {
    #[new]
    #[pyo3(signature = (max_net_equity = None, max_margin_posted = None, max_gross_notional = None))]
    fn new(
        max_net_equity: Option<&Bound<'_, PyAny>>,
        max_margin_posted: Option<&Bound<'_, PyAny>>,
        max_gross_notional: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        Ok(Self {
            inner: VenueExposureLimits {
                max_net_equity: opt_py_to_decimal(max_net_equity)?,
                max_margin_posted: opt_py_to_decimal(max_margin_posted)?,
                max_gross_notional: opt_py_to_decimal(max_gross_notional)?,
            },
        })
    }

    #[getter]
    fn max_net_equity<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyAny>>> {
        opt_decimal_to_py(py, self.inner.max_net_equity)
    }

    #[getter]
    fn max_margin_posted<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyAny>>> {
        opt_decimal_to_py(py, self.inner.max_margin_posted)
    }

    #[getter]
    fn max_gross_notional<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyAny>>> {
        opt_decimal_to_py(py, self.inner.max_gross_notional)
    }
}

#[pyfunction]
#[pyo3(name = "check_oi_concentration")]
fn py_check_oi_concentration(
    projected_abs_position: &Bound<'_, PyAny>,
    open_interest: &Bound<'_, PyAny>,
    max_oi_share: &Bound<'_, PyAny>,
) -> PyResult<PyRiskVerdict> {
    let res = check_oi_concentration(
        py_to_decimal(projected_abs_position)?,
        py_to_decimal(open_interest)?,
        py_to_decimal(max_oi_share)?,
    );
    Ok(res.into())
}

#[pyfunction]
#[pyo3(name = "check_days_to_liquidate")]
fn py_check_days_to_liquidate(
    abs_position: &Bound<'_, PyAny>,
    adv: &Bound<'_, PyAny>,
    participation_cap: &Bound<'_, PyAny>,
    max_dtl: &Bound<'_, PyAny>,
) -> PyResult<PyRiskVerdict> {
    let res = check_days_to_liquidate(
        py_to_decimal(abs_position)?,
        py_to_decimal(adv)?,
        py_to_decimal(participation_cap)?,
        py_to_decimal(max_dtl)?,
    );
    Ok(res.into())
}

#[pyfunction]
#[pyo3(name = "check_venue_exposure")]
fn py_check_venue_exposure(
    exposure: &PyVenueExposure,
    limits: &PyVenueExposureLimits,
) -> PyRiskVerdict {
    check_venue_exposure(&exposure.inner, &limits.inner).into()
}

// ---------------------------------------------------------------------------
// MarginRsOracle (feature = "margin")
// ---------------------------------------------------------------------------

#[cfg(feature = "margin")]
#[pyclass(name = "MarginRsOracle", module = "risk_rs._risk_rs", from_py_object)]
#[derive(Debug, Clone)]
pub(crate) struct PyMarginRsOracle {
    pub(crate) inner: MarginRsOracle,
}

#[cfg(feature = "margin")]
#[pymethods]
impl PyMarginRsOracle {
    #[new]
    #[pyo3(signature = (
        tiers,
        cash_dp = 0,
        semantics = PyFillSubsetSemantics::WorstCaseFillSubset,
        cash_quantum = None,
        pool = None,
        asset_code = "USDC",
    ))]
    fn new(
        tiers: Vec<PyLinearMarginTier>,
        cash_dp: u32,
        semantics: PyFillSubsetSemantics,
        cash_quantum: Option<u128>,
        pool: Option<PyCollateralPool>,
        asset_code: &str,
    ) -> PyResult<Self> {
        let raw_tiers: Vec<risk_core::LinearMarginTier> =
            tiers.into_iter().map(|t| t.inner).collect();
        let pool = match (pool, cash_quantum) {
            (Some(p), Some(cq)) if p.inner.cash_quantum != cq => {
                return Err(risk_error_to_py(risk_core::RiskError::InvalidConfig(
                    "cash_quantum differs from the quantum of the pool",
                )));
            }
            (Some(p), _) => p.inner,
            (None, cq) => CollateralPool {
                cash_quantum: cq.unwrap_or(1),
                ..CollateralPool::default()
            },
        };
        let inner =
            MarginRsOracle::new_for_pool(&raw_tiers, cash_dp, pool, asset_code, semantics.into())
                .map_err(risk_error_to_py)?;
        Ok(Self { inner })
    }

    #[staticmethod]
    #[pyo3(signature = (
        table,
        cash_dp = 0,
        semantics = PyFillSubsetSemantics::WorstCaseFillSubset,
        pool = None,
        asset_code = "USDC",
    ))]
    fn from_tier_table(
        table: PyLinearTierTable,
        cash_dp: u32,
        semantics: PyFillSubsetSemantics,
        pool: Option<PyCollateralPool>,
        asset_code: &str,
    ) -> PyResult<Self> {
        let pool = pool.map_or_else(
            || CollateralPool {
                cash_quantum: table.inner.cash_quantum(),
                ..CollateralPool::default()
            },
            |p| p.inner,
        );
        MarginRsOracle::from_tier_table_for_pool(
            &table.inner,
            cash_dp,
            pool,
            asset_code,
            semantics.into(),
        )
        .map(|inner| Self { inner })
        .map_err(risk_error_to_py)
    }

    fn fill_subset_semantics(&self) -> PyFillSubsetSemantics {
        self.inner.fill_subset_semantics().into()
    }

    #[getter]
    fn pool(&self) -> PyCollateralPool {
        PyCollateralPool {
            inner: self.inner.pool(),
        }
    }

    #[pyo3(signature = (
        account,
        collateral_quanta,
        fee_treatment,
        positions,
        resting_orders,
        candidate = None,
        leverages = None,
        pool = None,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn evaluate_margin(
        &self,
        account: u64,
        collateral_quanta: i128,
        fee_treatment: PyFeeTreatment,
        positions: Vec<PyPositionEntry>,
        resting_orders: Vec<PyRestingOrderExposure>,
        candidate: Option<PyNewOrderInput>,
        leverages: Option<Vec<(u64, PyLeverage)>>,
        pool: Option<PyCollateralPool>,
    ) -> PyResult<PyMarginResult> {
        let raw_pos: Vec<PositionEntry> = positions.into_iter().map(|p| p.inner).collect();
        let raw_rest: Vec<RestingOrderExposure> =
            resting_orders.into_iter().map(|r| r.inner).collect();
        let cand_raw = candidate.map(|c| c.inner);
        let mut chosen: Vec<InstrumentLeverage> = leverages
            .unwrap_or_default()
            .into_iter()
            .map(|(id, l)| InstrumentLeverage {
                instrument_id: InstrumentId(id),
                leverage: l.inner,
            })
            .collect();
        chosen.sort_by_key(|e| e.instrument_id);
        if chosen
            .windows(2)
            .any(|pair| pair[0].instrument_id == pair[1].instrument_id)
        {
            return Err(risk_error_to_py(RiskError::InvalidInput(
                "leverages must have at most one entry per instrument",
            )));
        }
        let query = MarginQuery {
            account: AccountId(account),
            collateral_quanta,
            fee_treatment: fee_treatment.into(),
            positions: &raw_pos,
            resting_orders: &raw_rest,
            candidate: cand_raw.as_ref(),
            leverages: &chosen,
            pool: pool.map(|p| p.inner).unwrap_or_default(),
        };
        self.inner
            .evaluate_margin(&query)
            .map(|inner| PyMarginResult { inner })
            .map_err(risk_error_to_py)
    }
}

/// Registers all `risk-portfolio` types and functions on the `_risk_rs` module.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("HAS_MARGIN_ORACLE", cfg!(feature = "margin"))?;

    m.add_class::<PyExpiryBucket>()?;
    m.add_class::<PyUnitGreeks>()?;
    m.add_class::<PyGreeksPosition>()?;
    m.add_class::<PyGreeksTotals>()?;
    m.add_class::<PyGreeksLimits>()?;
    m.add_class::<PyPortfolioGreeks>()?;

    m.add_class::<PyUnderlyingShock>()?;
    m.add_class::<PyStressScenario>()?;
    m.add_class::<PyStressPosition>()?;
    m.add_class::<PyStressReport>()?;
    m.add_class::<PyStressEngine>()?;

    m.add_class::<PyVenueExposure>()?;
    m.add_class::<PyVenueExposureLimits>()?;

    #[cfg(feature = "margin")]
    m.add_class::<PyMarginRsOracle>()?;

    m.add_function(wrap_pyfunction!(py_check_oi_concentration, m)?)?;
    m.add_function(wrap_pyfunction!(py_check_days_to_liquidate, m)?)?;
    m.add_function(wrap_pyfunction!(py_check_venue_exposure, m)?)?;
    Ok(())
}
