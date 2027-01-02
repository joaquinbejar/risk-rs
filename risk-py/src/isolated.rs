//! Python bindings for margin modes and isolated positions.

use pyo3::IntoPyObjectExt;
use pyo3::prelude::*;
use risk_core::{
    BucketMargin, InstrumentId, IsolatedFill, IsolatedMargin, IsolatedSettlement, MarginBucket,
    MarginMode, PoolId, RejectReason, RiskVerdict,
};

use crate::core::{PyMarginResult, PyPositionEntry, PyRiskVerdict, PySide};

pub(crate) fn verdict(res: Result<(), RejectReason>) -> PyRiskVerdict {
    PyRiskVerdict {
        inner: res.map_or_else(RiskVerdict::Rejected, |()| RiskVerdict::Approved),
    }
}

/// The value, or the rejection as a `RiskVerdict`.
pub(crate) fn or_verdict<'py, T: IntoPyObject<'py>>(
    py: Python<'py>,
    res: Result<T, RejectReason>,
) -> PyResult<Bound<'py, PyAny>> {
    match res {
        Ok(value) => value.into_bound_py_any(py),
        Err(reason) => verdict(Err(reason)).into_bound_py_any(py),
    }
}

#[pyclass(
    name = "MarginMode",
    module = "risk_rs._risk_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum PyMarginMode {
    Cross = 0,
    Isolated = 1,
    IsolatedNoWithdrawal = 2,
}

impl From<PyMarginMode> for MarginMode {
    fn from(m: PyMarginMode) -> Self {
        match m {
            PyMarginMode::Cross => Self::Cross,
            PyMarginMode::Isolated => Self::Isolated,
            PyMarginMode::IsolatedNoWithdrawal => Self::IsolatedNoWithdrawal,
        }
    }
}

impl From<MarginMode> for PyMarginMode {
    fn from(m: MarginMode) -> Self {
        match m {
            MarginMode::Cross => Self::Cross,
            MarginMode::Isolated => Self::Isolated,
            MarginMode::IsolatedNoWithdrawal => Self::IsolatedNoWithdrawal,
        }
    }
}

#[pyclass(
    name = "MarginBucket",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyMarginBucket {
    pub(crate) inner: MarginBucket,
}

#[pymethods]
impl PyMarginBucket {
    #[staticmethod]
    fn pool(pool_id: u64) -> Self {
        Self {
            inner: MarginBucket::Pool(PoolId(pool_id)),
        }
    }

    #[staticmethod]
    fn isolated(instrument_id: u64) -> Self {
        Self {
            inner: MarginBucket::Isolated(InstrumentId(instrument_id)),
        }
    }

    #[getter]
    fn is_isolated(&self) -> bool {
        matches!(self.inner, MarginBucket::Isolated(_))
    }

    #[getter]
    fn id(&self) -> u64 {
        match self.inner {
            MarginBucket::Pool(pool) => pool.0,
            MarginBucket::Isolated(instrument) => instrument.0,
        }
    }

    fn __repr__(&self) -> String {
        let kind = if self.is_isolated() {
            "isolated"
        } else {
            "pool"
        };
        format!("MarginBucket.{kind}({})", self.id())
    }
}

#[pyclass(
    name = "IsolatedMargin",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyIsolatedMargin {
    pub(crate) inner: IsolatedMargin,
}

#[pymethods]
impl PyIsolatedMargin {
    #[new]
    #[pyo3(signature = (collateral_quanta = 0, position = None))]
    fn new(collateral_quanta: i128, position: Option<PyPositionEntry>) -> Self {
        Self {
            inner: IsolatedMargin {
                collateral_quanta,
                position: position.map(|p| p.inner),
            },
        }
    }

    #[getter]
    fn collateral_quanta(&self) -> i128 {
        self.inner.collateral_quanta
    }

    #[getter]
    fn position(&self) -> Option<PyPositionEntry> {
        self.inner.position.map(|inner| PyPositionEntry { inner })
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

#[pyclass(name = "BucketMargin", module = "risk_rs._risk_rs", eq, frozen)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PyBucketMargin {
    pub(crate) inner: BucketMargin,
}

#[pymethods]
impl PyBucketMargin {
    #[getter]
    fn bucket(&self) -> PyMarginBucket {
        PyMarginBucket {
            inner: self.inner.bucket,
        }
    }

    #[getter]
    fn pool_id(&self) -> u64 {
        self.inner.pool.0
    }

    #[getter]
    fn collateral_quanta(&self) -> i128 {
        self.inner.collateral_quanta
    }

    #[getter]
    fn reserved_quanta(&self) -> i128 {
        self.inner.reserved_quanta
    }

    #[getter]
    fn free_quanta(&self) -> i128 {
        self.inner.free_quanta
    }

    #[getter]
    fn margin(&self) -> PyMarginResult {
        PyMarginResult {
            inner: self.inner.margin,
        }
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

#[pyclass(name = "IsolatedFill", module = "risk_rs._risk_rs", eq, hash, frozen)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyIsolatedFill {
    pub(crate) inner: IsolatedFill,
}

#[pymethods]
impl PyIsolatedFill {
    #[new]
    #[pyo3(signature = (
        instrument_id,
        side,
        qty_lots,
        price_ticks,
        mark_price_ticks,
        position_lots = 0,
        margin_quanta = 0,
        realized_pnl_quanta = 0,
        fee_quanta = 0,
        lot_size = 1,
        contract_num = 1,
        contract_den = 1,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        instrument_id: u64,
        side: PySide,
        qty_lots: u64,
        price_ticks: u128,
        mark_price_ticks: u128,
        position_lots: i64,
        margin_quanta: i128,
        realized_pnl_quanta: i128,
        fee_quanta: i128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
    ) -> Self {
        Self {
            inner: IsolatedFill {
                instrument_id: InstrumentId(instrument_id),
                side: side.into(),
                qty_lots,
                price_ticks,
                mark_price_ticks,
                lot_size,
                contract_num,
                contract_den,
                position_lots,
                margin_quanta,
                realized_pnl_quanta,
                fee_quanta,
            },
        }
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

#[pyclass(
    name = "IsolatedSettlement",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyIsolatedSettlement {
    pub(crate) inner: IsolatedSettlement,
}

#[pymethods]
// The names are those of the fields.
#[allow(clippy::wrong_self_convention)]
impl PyIsolatedSettlement {
    #[getter]
    fn closed_lots(&self) -> u64 {
        self.inner.closed_lots
    }

    #[getter]
    fn opened_lots(&self) -> u64 {
        self.inner.opened_lots
    }

    #[getter]
    fn from_pool_quanta(&self) -> i128 {
        self.inner.from_pool_quanta
    }

    #[getter]
    fn to_pool_quanta(&self) -> i128 {
        self.inner.to_pool_quanta
    }

    #[getter]
    fn margin_quanta(&self) -> i128 {
        self.inner.margin_quanta
    }

    #[getter]
    fn shortfall_quanta(&self) -> i128 {
        self.inner.shortfall_quanta
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyMarginMode>()?;
    m.add_class::<PyMarginBucket>()?;
    m.add_class::<PyIsolatedMargin>()?;
    m.add_class::<PyBucketMargin>()?;
    m.add_class::<PyIsolatedFill>()?;
    m.add_class::<PyIsolatedSettlement>()?;
    Ok(())
}
