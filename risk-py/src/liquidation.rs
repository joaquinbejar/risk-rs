//! Liquidation prices that a Python callable gives to the admission gate.

use std::sync::Arc;

use pyo3::prelude::*;
use risk_core::{
    AccountId, CollateralPool, FeeTreatment, InstrumentLeverage, LiquidationPrice,
    LiquidationPriceSource, LiquidationQuery, MarginBucket, PositionEntry, RestingOrderExposure,
    RiskError,
};

use crate::core::{
    PyCollateralPool, PyFeeTreatment, PyLeverage, PyPositionEntry, PyRestingOrderExposure,
};
use crate::isolated::PyMarginBucket;

#[pyclass(
    name = "LiquidationPrice",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyLiquidationPrice {
    inner: LiquidationPrice,
}

#[pymethods]
impl PyLiquidationPrice {
    #[staticmethod]
    fn at(price_ticks: u128) -> Self {
        Self {
            inner: LiquidationPrice::At(price_ticks),
        }
    }

    #[staticmethod]
    fn not_liquidatable() -> Self {
        Self {
            inner: LiquidationPrice::NotLiquidatable,
        }
    }

    #[staticmethod]
    fn unknown() -> Self {
        Self {
            inner: LiquidationPrice::Unknown,
        }
    }

    #[getter]
    fn price_ticks(&self) -> Option<u128> {
        match self.inner {
            LiquidationPrice::At(price) => Some(price),
            _ => None,
        }
    }

    #[getter]
    fn is_not_liquidatable(&self) -> bool {
        self.inner == LiquidationPrice::NotLiquidatable
    }

    #[getter]
    fn is_unknown(&self) -> bool {
        self.inner == LiquidationPrice::Unknown
    }

    fn __repr__(&self) -> String {
        match self.inner {
            LiquidationPrice::At(price) => format!("LiquidationPrice.at({price})"),
            LiquidationPrice::NotLiquidatable => "LiquidationPrice.not_liquidatable()".into(),
            LiquidationPrice::Unknown => "LiquidationPrice.unknown()".into(),
        }
    }
}

/// Copy of a query, which Python can keep.
#[pyclass(name = "LiquidationQuery", module = "risk_rs._risk_rs", frozen)]
pub(crate) struct PyLiquidationQuery {
    account: AccountId,
    bucket: MarginBucket,
    pool: CollateralPool,
    collateral_quanta: i128,
    order_cost_quanta: i128,
    fee_treatment: FeeTreatment,
    positions: Vec<PositionEntry>,
    target: usize,
    resting_orders: Vec<RestingOrderExposure>,
    leverages: Vec<InstrumentLeverage>,
}

#[pymethods]
impl PyLiquidationQuery {
    #[getter]
    fn account(&self) -> u64 {
        self.account.0
    }

    #[getter]
    fn bucket(&self) -> PyMarginBucket {
        PyMarginBucket { inner: self.bucket }
    }

    #[getter]
    fn pool(&self) -> PyCollateralPool {
        PyCollateralPool { inner: self.pool }
    }

    #[getter]
    fn collateral_quanta(&self) -> i128 {
        self.collateral_quanta
    }

    #[getter]
    fn order_cost_quanta(&self) -> i128 {
        self.order_cost_quanta
    }

    #[getter]
    fn fee_treatment(&self) -> PyFeeTreatment {
        self.fee_treatment.into()
    }

    #[getter]
    fn positions(&self) -> Vec<PyPositionEntry> {
        self.positions
            .iter()
            .map(|&inner| PyPositionEntry { inner })
            .collect()
    }

    #[getter]
    fn target(&self) -> usize {
        self.target
    }

    #[getter]
    fn target_position(&self) -> PyPositionEntry {
        PyPositionEntry {
            inner: self.positions[self.target],
        }
    }

    #[getter]
    fn resting_orders(&self) -> Vec<PyRestingOrderExposure> {
        self.resting_orders
            .iter()
            .map(|&inner| PyRestingOrderExposure { inner })
            .collect()
    }

    #[getter]
    fn leverages(&self) -> Vec<(u64, PyLeverage)> {
        self.leverages
            .iter()
            .map(|l| (l.instrument_id.0, PyLeverage { inner: l.leverage }))
            .collect()
    }
}

/// A callable that takes a `LiquidationQuery` and returns a `LiquidationPrice`.
///
/// An exception goes to `sys.unraisablehook` and counts as an error of the source: the gate has
/// to finish, because a reduction can still be approved.
#[derive(Debug, Clone)]
pub(crate) struct PyPrices(Arc<Py<PyAny>>);

impl PyPrices {
    pub(crate) fn new(callable: Bound<'_, PyAny>) -> Self {
        Self(Arc::new(callable.unbind()))
    }
}

impl LiquidationPriceSource for PyPrices {
    fn liquidation_price(&self, q: &LiquidationQuery<'_>) -> Result<LiquidationPrice, RiskError> {
        let query = PyLiquidationQuery {
            account: q.account,
            bucket: q.bucket,
            pool: q.pool,
            collateral_quanta: q.collateral_quanta,
            order_cost_quanta: q.order_cost_quanta,
            fee_treatment: q.fee_treatment,
            positions: q.positions.to_vec(),
            target: q.target,
            resting_orders: q.resting_orders.to_vec(),
            leverages: q.leverages.to_vec(),
        };
        Python::attach(|py| {
            let callable = self.0.bind(py);
            callable
                .call1((query,))
                .and_then(|answer| Ok(answer.extract::<PyLiquidationPrice>()?.inner))
                .map_err(|err| {
                    let message = err.to_string();
                    err.write_unraisable(py, Some(callable));
                    RiskError::HostView(message)
                })
        })
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyLiquidationPrice>()?;
    m.add_class::<PyLiquidationQuery>()?;
    Ok(())
}
