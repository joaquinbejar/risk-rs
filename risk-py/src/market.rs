//! Python bindings for per-market reduce-only causes and the exposure query of `risk-core`.

use std::collections::BTreeMap;

use pyo3::prelude::*;
use risk_core::{
    AccountExposureView, AccountId, ExposureAddingOrder, HierarchicalGate, InstrumentId,
    PositionEntry, ReduceOnlyCause, ReduceOnlyCauses, RiskError, TimestampNs,
};

use crate::core::PySide;
use crate::errors::risk_error_to_py;

#[pyclass(
    name = "ReduceOnlyCause",
    module = "risk_rs._risk_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum PyReduceOnlyCause {
    SessionClosed = 1,
    VenueNotice = 2,
    RulesExpired = 4,
    HostDefined = 8,
}

impl From<PyReduceOnlyCause> for ReduceOnlyCause {
    fn from(v: PyReduceOnlyCause) -> Self {
        match v {
            PyReduceOnlyCause::SessionClosed => Self::SessionClosed,
            PyReduceOnlyCause::VenueNotice => Self::VenueNotice,
            PyReduceOnlyCause::RulesExpired => Self::RulesExpired,
            PyReduceOnlyCause::HostDefined => Self::HostDefined,
        }
    }
}

impl From<ReduceOnlyCause> for PyReduceOnlyCause {
    fn from(v: ReduceOnlyCause) -> Self {
        match v {
            ReduceOnlyCause::SessionClosed => Self::SessionClosed,
            ReduceOnlyCause::VenueNotice => Self::VenueNotice,
            ReduceOnlyCause::RulesExpired => Self::RulesExpired,
            ReduceOnlyCause::HostDefined => Self::HostDefined,
        }
    }
}

#[pymethods]
impl PyReduceOnlyCause {
    fn __repr__(&self) -> String {
        format!("ReduceOnlyCause.{:?}", ReduceOnlyCause::from(*self))
    }

    fn __str__(&self) -> String {
        self.__repr__()
    }
}

/// Resting order that adds exposure.
#[pyclass(
    name = "ExposureAddingOrder",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyExposureAddingOrder {
    inner: ExposureAddingOrder,
}

#[pymethods]
impl PyExposureAddingOrder {
    #[getter]
    fn order_id(&self) -> u64 {
        self.inner.order_id.0
    }

    #[getter]
    fn account(&self) -> u64 {
        self.inner.account.0
    }

    #[getter]
    fn side(&self) -> PySide {
        self.inner.side.into()
    }

    #[getter]
    fn remaining_lots(&self) -> u64 {
        self.inner.remaining_lots
    }

    #[getter]
    fn pending_cancel(&self) -> bool {
        self.inner.pending_cancel
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// Position of the queried instrument by account. A missing account is an error.
struct AccountPositions<'a>(&'a BTreeMap<u64, i64>);

fn only_positions<T>() -> Result<T, RiskError> {
    Err(RiskError::InvalidInput("only positions are available"))
}

impl AccountExposureView for AccountPositions<'_> {
    fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        only_positions()
    }

    fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        only_positions()
    }

    fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
        only_positions()
    }

    fn position_lots(&self, account: AccountId, _: InstrumentId) -> Result<i64, RiskError> {
        self.0
            .get(&account.0)
            .copied()
            .ok_or(RiskError::InvalidInput(
                "positions must cover every account with resting orders",
            ))
    }

    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        only_positions()
    }

    fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> {
        only_positions()
    }
}

pub(crate) fn set_cause(
    gate: &mut HierarchicalGate,
    instrument_id: u64,
    cause: PyReduceOnlyCause,
    active: bool,
) -> PyResult<bool> {
    let instrument = InstrumentId(instrument_id);
    if active {
        gate.set_reduce_only_cause(instrument, cause.into())
    } else {
        gate.clear_reduce_only_cause(instrument, cause.into())
    }
    .map_err(risk_error_to_py)
}

pub(crate) fn set_expiry(
    gate: &mut HierarchicalGate,
    instrument_id: u64,
    expires_at: Option<u64>,
) -> bool {
    gate.set_market_rules_expiry(InstrumentId(instrument_id), expires_at.map(TimestampNs))
}

pub(crate) fn causes(
    gate: &HierarchicalGate,
    instrument_id: u64,
    now: u64,
) -> Vec<PyReduceOnlyCause> {
    let active: ReduceOnlyCauses =
        gate.reduce_only_causes(InstrumentId(instrument_id), TimestampNs(now));
    active.iter().map(Into::into).collect()
}

pub(crate) fn exposure_adding_orders(
    gate: &risk_core::AdmissionGate,
    instrument_id: u64,
    positions: &BTreeMap<u64, i64>,
) -> PyResult<Vec<PyExposureAddingOrder>> {
    let mut out = Vec::new();
    gate.visit_exposure_adding_orders(
        InstrumentId(instrument_id),
        &AccountPositions(positions),
        |order| out.push(PyExposureAddingOrder { inner: *order }),
    )
    .map_err(risk_error_to_py)?;
    Ok(out)
}

/// Registers the types of this module.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyReduceOnlyCause>()?;
    m.add_class::<PyExposureAddingOrder>()?;
    Ok(())
}
