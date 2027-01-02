//! Python bindings for the cumulative action quota.

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use risk_core::{
    ActionQuota, ActionQuotaConfig, ActionQuotaReport, ActionQuotaStatus, QuotaAction,
    QuotaActionClass, ReportedCredit, TimestampNs,
};

use crate::core::PyRiskVerdict;
use crate::errors::risk_error_to_py;

#[pyclass(
    name = "QuotaActionClass",
    module = "risk_rs._risk_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum PyQuotaActionClass {
    Ordinary = 0,
    RiskReducing = 1,
    Cancel = 2,
}

impl From<PyQuotaActionClass> for QuotaActionClass {
    fn from(c: PyQuotaActionClass) -> Self {
        match c {
            PyQuotaActionClass::Ordinary => Self::Ordinary,
            PyQuotaActionClass::RiskReducing => Self::RiskReducing,
            PyQuotaActionClass::Cancel => Self::Cancel,
        }
    }
}

#[pyclass(
    name = "ActionQuotaStatus",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyActionQuotaStatus {
    inner: ActionQuotaStatus,
}

#[pymethods]
impl PyActionQuotaStatus {
    #[getter]
    fn used(&self) -> u64 {
        self.inner.used
    }

    #[getter]
    fn limit(&self) -> u64 {
        self.inner.limit
    }

    #[getter]
    fn remaining_ordinary(&self) -> u64 {
        self.inner.remaining_ordinary
    }

    #[getter]
    fn remaining_risk_reducing(&self) -> u64 {
        self.inner.remaining_risk_reducing
    }

    #[getter]
    fn remaining_cancel(&self) -> u64 {
        self.inner.remaining_cancel
    }

    #[getter]
    fn recovery_at(&self) -> Option<u64> {
        self.inner.recovery_at.map(|ts| ts.0)
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

#[pyclass(name = "ActionQuota", module = "risk_rs._risk_rs")]
#[derive(Debug, Clone)]
pub(crate) struct PyActionQuota {
    inner: ActionQuota,
}

fn batch(actions: Vec<(PyQuotaActionClass, u64)>) -> Vec<QuotaAction> {
    actions
        .into_iter()
        .map(|(class, weight)| QuotaAction {
            class: class.into(),
            weight,
        })
        .collect()
}

#[pymethods]
impl PyActionQuota {
    #[new]
    #[pyo3(signature = (
        initial_allowance,
        credit_actions,
        credit_notional,
        *,
        cancel_extra = 0,
        cancel_multiplier = 1,
        reserve = 0,
        report_lag_ns = 0,
        recovery_interval_ns = None,
        initial_ts = 0
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        initial_allowance: u64,
        credit_actions: u64,
        credit_notional: u128,
        cancel_extra: u64,
        cancel_multiplier: u32,
        reserve: u64,
        report_lag_ns: u64,
        recovery_interval_ns: Option<u64>,
        initial_ts: u64,
    ) -> PyResult<Self> {
        ActionQuota::new(
            ActionQuotaConfig {
                initial_allowance,
                credit_actions,
                credit_notional,
                cancel_extra,
                cancel_multiplier,
                reserve,
                report_lag_ns,
                recovery_interval_ns,
            },
            TimestampNs(initial_ts),
        )
        .map(|inner| Self { inner })
        .map_err(risk_error_to_py)
    }

    fn check(&self, now: u64, actions: Vec<(PyQuotaActionClass, u64)>) -> PyResult<PyRiskVerdict> {
        self.inner
            .check(TimestampNs(now), &batch(actions))
            .map(Into::into)
            .map_err(risk_error_to_py)
    }

    fn try_consume(
        &mut self,
        now: u64,
        actions: Vec<(PyQuotaActionClass, u64)>,
    ) -> PyResult<PyRiskVerdict> {
        self.inner
            .try_consume(TimestampNs(now), &batch(actions))
            .map(Into::into)
            .map_err(risk_error_to_py)
    }

    fn record_fill(&mut self, now: u64, fill_ts: u64, notional: u128) -> PyResult<bool> {
        self.inner
            .record_fill(TimestampNs(now), TimestampNs(fill_ts), notional)
            .map_err(risk_error_to_py)
    }

    #[pyo3(signature = (now, timestamp, used, *, traded_notional = None, limit = None))]
    fn resync(
        &mut self,
        now: u64,
        timestamp: u64,
        used: u64,
        traded_notional: Option<u128>,
        limit: Option<u64>,
    ) -> PyResult<bool> {
        let credit = match (traded_notional, limit) {
            (Some(total), None) => ReportedCredit::TradedNotional(total),
            (None, Some(limit)) => ReportedCredit::Limit(limit),
            _ => {
                return Err(PyValueError::new_err(
                    "pass exactly one of traded_notional and limit",
                ));
            }
        };
        self.inner
            .resync(
                TimestampNs(now),
                &ActionQuotaReport {
                    timestamp: TimestampNs(timestamp),
                    used,
                    credit,
                },
            )
            .map_err(risk_error_to_py)
    }

    fn remaining(&self, action_class: PyQuotaActionClass) -> u64 {
        self.inner.remaining(action_class.into())
    }

    fn status(&self) -> PyActionQuotaStatus {
        PyActionQuotaStatus {
            inner: self.inner.status(),
        }
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyQuotaActionClass>()?;
    m.add_class::<PyActionQuotaStatus>()?;
    m.add_class::<PyActionQuota>()?;
    Ok(())
}
