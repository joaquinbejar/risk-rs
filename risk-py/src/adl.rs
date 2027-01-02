//! Python bindings for the auto-deleveraging (ADL) exposure indicator and its alert.

use pyo3::prelude::*;
use risk_core::{
    AccountId, AdlExposure, AdlFormula, AdlIndex, AdlIndicator, AdlMonitor, AdlMonitorConfig,
    AdlRaisedPosition, AdlThreshold, AdlThresholds, AdlUpdate, InstrumentId, PoolId,
};

use crate::core::{PyPositionEntry, PySide};
use crate::errors::risk_error_to_py;

#[pyclass(
    name = "AdlFormula",
    module = "risk_rs._risk_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum PyAdlFormula {
    MarkToEntry = 0,
    ProfitToEntry = 1,
}

impl From<PyAdlFormula> for AdlFormula {
    fn from(f: PyAdlFormula) -> Self {
        match f {
            PyAdlFormula::MarkToEntry => Self::MarkToEntry,
            PyAdlFormula::ProfitToEntry => Self::ProfitToEntry,
        }
    }
}

#[pyclass(
    name = "AdlIndicatorKind",
    module = "risk_rs._risk_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum PyAdlIndicatorKind {
    Flat = 0,
    ZeroEntryPrice = 1,
    NotDefined = 2,
    NotInProfit = 3,
    NonPositiveAccountValue = 4,
    Index = 5,
}

#[pyclass(name = "AdlIndicator", module = "risk_rs._risk_rs", eq, hash, frozen)]
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct PyAdlIndicator {
    inner: AdlIndicator,
}

impl PyAdlIndicator {
    const fn index(&self) -> Option<&AdlIndex> {
        match &self.inner {
            AdlIndicator::Index(index) => Some(index),
            _ => None,
        }
    }
}

#[pymethods]
impl PyAdlIndicator {
    #[getter]
    fn kind(&self) -> PyAdlIndicatorKind {
        match self.inner {
            AdlIndicator::Flat => PyAdlIndicatorKind::Flat,
            AdlIndicator::ZeroEntryPrice => PyAdlIndicatorKind::ZeroEntryPrice,
            AdlIndicator::NotDefined => PyAdlIndicatorKind::NotDefined,
            AdlIndicator::NotInProfit => PyAdlIndicatorKind::NotInProfit,
            AdlIndicator::NonPositiveAccountValue => PyAdlIndicatorKind::NonPositiveAccountValue,
            AdlIndicator::Index(_) => PyAdlIndicatorKind::Index,
        }
    }

    #[getter]
    fn price_factor(&self) -> Option<(u128, u128)> {
        self.index().map(AdlIndex::price_factor)
    }

    #[getter]
    fn leverage_factor(&self) -> Option<(u128, u128)> {
        self.index().map(AdlIndex::leverage_factor)
    }

    fn to_fraction(&self) -> PyResult<Option<(u128, u128)>> {
        self.index()
            .map(|index| index.to_fraction())
            .transpose()
            .map_err(risk_error_to_py)
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

#[pyclass(
    name = "AdlThresholds",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyAdlThresholds {
    inner: AdlThresholds,
}

#[pymethods]
impl PyAdlThresholds {
    #[new]
    fn new(raise_at: (u64, u64), clear_at: (u64, u64)) -> PyResult<Self> {
        AdlThreshold::new(raise_at.0, raise_at.1)
            .and_then(|raise| AdlThresholds::new(raise, AdlThreshold::new(clear_at.0, clear_at.1)?))
            .map(|inner| Self { inner })
            .map_err(risk_error_to_py)
    }

    #[getter]
    fn raise_at(&self) -> (u64, u64) {
        let t = self.inner.raise();
        (t.num(), t.den())
    }

    #[getter]
    fn clear_at(&self) -> (u64, u64) {
        let t = self.inner.clear();
        (t.num(), t.den())
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

#[pyclass(
    name = "AdlRaisedPosition",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyAdlRaisedPosition {
    inner: AdlRaisedPosition,
}

#[pymethods]
impl PyAdlRaisedPosition {
    #[new]
    #[pyo3(signature = (account, instrument, side, pool = 0))]
    fn new(account: u64, instrument: u64, side: PySide, pool: u64) -> Self {
        Self {
            inner: AdlRaisedPosition {
                account: AccountId(account),
                pool: PoolId(pool),
                instrument: InstrumentId(instrument),
                side: side.into(),
            },
        }
    }

    #[getter]
    fn account(&self) -> u64 {
        self.inner.account.0
    }

    #[getter]
    fn instrument(&self) -> u64 {
        self.inner.instrument.0
    }

    #[getter]
    fn side(&self) -> PySide {
        self.inner.side.into()
    }

    #[getter]
    fn pool(&self) -> u64 {
        self.inner.pool.0
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

#[pyclass(name = "AdlUpdate", module = "risk_rs._risk_rs", eq, hash, frozen)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyAdlUpdate {
    inner: AdlUpdate,
}

#[pymethods]
impl PyAdlUpdate {
    #[getter]
    fn indicator(&self) -> PyAdlIndicator {
        PyAdlIndicator {
            inner: self.inner.indicator,
        }
    }

    #[getter]
    fn raised(&self) -> bool {
        self.inner.raised
    }

    #[getter]
    fn alert(&self) -> Option<PyAdlRaisedPosition> {
        self.inner
            .alert
            .map(|a| PyAdlRaisedPosition { inner: a.position })
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

#[pyclass(name = "AdlMonitor", module = "risk_rs._risk_rs")]
#[derive(Debug, Clone)]
pub(crate) struct PyAdlMonitor {
    inner: AdlMonitor,
}

#[pymethods]
impl PyAdlMonitor {
    #[new]
    fn new(formula: PyAdlFormula, thresholds: PyAdlThresholds, max_raised: u32) -> PyResult<Self> {
        let config = AdlMonitorConfig {
            formula: formula.into(),
            thresholds: thresholds.inner,
        };
        AdlMonitor::new(config, max_raised)
            .map(|inner| Self { inner })
            .map_err(risk_error_to_py)
    }

    #[pyo3(signature = (account, position, account_value, *, pool = 0, thresholds = None))]
    fn observe(
        &mut self,
        account: u64,
        position: PyPositionEntry,
        account_value: i128,
        pool: u64,
        thresholds: Option<PyAdlThresholds>,
    ) -> PyResult<PyAdlUpdate> {
        let thresholds = thresholds.map_or(self.inner.config().thresholds, |t| t.inner);
        self.inner
            .observe_with(
                &AdlExposure {
                    account: AccountId(account),
                    pool: PoolId(pool),
                    position: position.inner,
                    account_value_quanta: account_value,
                },
                thresholds,
            )
            .map(|inner| PyAdlUpdate { inner })
            .map_err(risk_error_to_py)
    }

    #[pyo3(signature = (account, instrument, pool = 0))]
    fn is_raised(&self, account: u64, instrument: u64, pool: u64) -> bool {
        self.inner
            .is_raised(AccountId(account), PoolId(pool), InstrumentId(instrument))
    }

    #[pyo3(signature = (account, instrument, pool = 0))]
    fn reset(&mut self, account: u64, instrument: u64, pool: u64) -> bool {
        self.inner
            .reset(AccountId(account), PoolId(pool), InstrumentId(instrument))
    }

    fn raised(&self) -> Vec<PyAdlRaisedPosition> {
        self.inner
            .raised()
            .iter()
            .map(|&inner| PyAdlRaisedPosition { inner })
            .collect()
    }

    fn restore(&mut self, position: PyAdlRaisedPosition) -> PyResult<()> {
        self.inner.restore(position.inner).map_err(risk_error_to_py)
    }
}

#[pyfunction]
fn adl_indicator(
    formula: PyAdlFormula,
    position: PyPositionEntry,
    account_value: i128,
) -> PyResult<PyAdlIndicator> {
    risk_core::adl_indicator(formula.into(), &position.inner, account_value)
        .map(|inner| PyAdlIndicator { inner })
        .map_err(risk_error_to_py)
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyAdlFormula>()?;
    m.add_class::<PyAdlIndicatorKind>()?;
    m.add_class::<PyAdlIndicator>()?;
    m.add_class::<PyAdlThresholds>()?;
    m.add_class::<PyAdlRaisedPosition>()?;
    m.add_class::<PyAdlUpdate>()?;
    m.add_class::<PyAdlMonitor>()?;
    m.add_function(wrap_pyfunction!(adl_indicator, m)?)?;
    Ok(())
}
