//! Python types for the funding reserve and the funding limits of `AdmissionGate`.

use pyo3::prelude::*;
use risk_core::{
    FundingConfig, FundingData, FundingPaid, FundingPaidLimit, FundingPaidMode, FundingPayment,
    FundingRate, FundingTerms, TimestampNs,
};

use crate::core::PyTimedPrice;
use crate::errors::risk_error_to_py;

#[pyclass(
    name = "FundingRate",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyFundingRate {
    inner: FundingRate,
}

#[pymethods]
impl PyFundingRate {
    #[new]
    fn new(num: i64, den: u64) -> PyResult<Self> {
        FundingRate::new(num, den)
            .map(|inner| Self { inner })
            .map_err(risk_error_to_py)
    }

    #[getter]
    fn num(&self) -> i64 {
        self.inner.num()
    }

    #[getter]
    fn den(&self) -> u64 {
        self.inner.den()
    }

    fn __repr__(&self) -> String {
        format!("FundingRate({}, {})", self.inner.num(), self.inner.den())
    }
}

#[pyclass(
    name = "FundingPaidMode",
    module = "risk_rs._risk_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum PyFundingPaidMode {
    Net = 0,
    Gross = 1,
}

#[pyclass(
    name = "FundingPaidLimit",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyFundingPaidLimit {
    inner: FundingPaidLimit,
}

#[pymethods]
impl PyFundingPaidLimit {
    #[new]
    #[pyo3(signature = (max_quanta, mode = PyFundingPaidMode::Net))]
    fn new(max_quanta: u128, mode: PyFundingPaidMode) -> Self {
        Self {
            inner: FundingPaidLimit {
                mode: match mode {
                    PyFundingPaidMode::Net => FundingPaidMode::Net,
                    PyFundingPaidMode::Gross => FundingPaidMode::Gross,
                },
                max_quanta,
            },
        }
    }

    #[getter]
    fn max_quanta(&self) -> u128 {
        self.inner.max_quanta
    }

    #[getter]
    fn mode(&self) -> PyFundingPaidMode {
        match self.inner.mode {
            FundingPaidMode::Net => PyFundingPaidMode::Net,
            FundingPaidMode::Gross => PyFundingPaidMode::Gross,
        }
    }
}

#[pyclass(
    name = "FundingConfig",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyFundingConfig {
    pub(crate) inner: FundingConfig,
}

#[pymethods]
impl PyFundingConfig {
    #[new]
    #[pyo3(signature = (
        reserve_payments = 0,
        payment_interval_ns = 0,
        max_rate = None,
        max_paid = None,
        max_rate_age_ns = 0,
        max_index_age_ns = 0,
    ))]
    fn new(
        reserve_payments: u32,
        payment_interval_ns: u64,
        max_rate: Option<PyFundingRate>,
        max_paid: Option<PyFundingPaidLimit>,
        max_rate_age_ns: u64,
        max_index_age_ns: u64,
    ) -> Self {
        Self {
            inner: FundingConfig {
                reserve_payments,
                payment_interval_ns,
                max_rate: max_rate.map(|r| r.inner),
                max_paid: max_paid.map(|l| l.inner),
                max_rate_age_ns,
                max_index_age_ns,
            },
        }
    }

    #[getter]
    fn reserve_payments(&self) -> u32 {
        self.inner.reserve_payments
    }

    #[getter]
    fn payment_interval_ns(&self) -> u64 {
        self.inner.payment_interval_ns
    }

    #[getter]
    fn max_rate(&self) -> Option<PyFundingRate> {
        self.inner.max_rate.map(|inner| PyFundingRate { inner })
    }

    #[getter]
    fn max_paid(&self) -> Option<PyFundingPaidLimit> {
        self.inner
            .max_paid
            .map(|inner| PyFundingPaidLimit { inner })
    }

    #[getter]
    fn max_rate_age_ns(&self) -> u64 {
        self.inner.max_rate_age_ns
    }

    #[getter]
    fn max_index_age_ns(&self) -> u64 {
        self.inner.max_index_age_ns
    }
}

#[pyclass(
    name = "FundingData",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyFundingData {
    pub(crate) inner: FundingData,
}

#[pymethods]
impl PyFundingData {
    #[new]
    fn new(
        rate: PyFundingRate,
        timestamp: u64,
        next_payment: u64,
        index_price: PyTimedPrice,
    ) -> Self {
        Self {
            inner: FundingData {
                rate: rate.inner,
                timestamp: TimestampNs(timestamp),
                next_payment: TimestampNs(next_payment),
                index_price: index_price.inner,
            },
        }
    }

    #[getter]
    fn rate(&self) -> PyFundingRate {
        PyFundingRate {
            inner: self.inner.rate,
        }
    }

    #[getter]
    fn timestamp(&self) -> u64 {
        self.inner.timestamp.0
    }

    #[getter]
    fn next_payment(&self) -> u64 {
        self.inner.next_payment.0
    }

    #[getter]
    fn index_price(&self) -> PyTimedPrice {
        PyTimedPrice {
            inner: self.inner.index_price,
        }
    }
}

#[pyclass(
    name = "FundingPayment",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyFundingPayment {
    pub(crate) inner: FundingPayment,
}

#[pymethods]
impl PyFundingPayment {
    #[new]
    fn new(id: u64, timestamp: u64, position_lots: i64, amount_quanta: i128) -> Self {
        Self {
            inner: FundingPayment {
                id,
                timestamp: TimestampNs(timestamp),
                position_lots,
                amount_quanta,
            },
        }
    }

    #[getter]
    fn id(&self) -> u64 {
        self.inner.id
    }

    #[getter]
    fn timestamp(&self) -> u64 {
        self.inner.timestamp.0
    }

    #[getter]
    fn position_lots(&self) -> i64 {
        self.inner.position_lots
    }

    #[getter]
    fn amount_quanta(&self) -> i128 {
        self.inner.amount_quanta
    }
}

#[pyclass(name = "FundingPaid", module = "risk_rs._risk_rs", eq, hash, frozen)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyFundingPaid {
    pub(crate) inner: FundingPaid,
}

#[pymethods]
impl PyFundingPaid {
    #[getter]
    fn paid_quanta(&self) -> u128 {
        self.inner.paid_quanta
    }

    #[getter]
    fn received_quanta(&self) -> u128 {
        self.inner.received_quanta
    }

    #[getter]
    fn last_payment_id(&self) -> Option<u64> {
        self.inner.last_payment_id
    }

    fn __repr__(&self) -> String {
        format!(
            "FundingPaid(paid_quanta={}, received_quanta={})",
            self.inner.paid_quanta, self.inner.received_quanta
        )
    }
}

#[pyclass(name = "FundingTerms", module = "risk_rs._risk_rs", eq, hash, frozen)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyFundingTerms {
    pub(crate) inner: FundingTerms,
}

#[pymethods]
impl PyFundingTerms {
    #[getter]
    fn rate(&self) -> PyFundingRate {
        PyFundingRate {
            inner: self.inner.rate,
        }
    }

    #[getter]
    fn payments(&self) -> u32 {
        self.inner.payments
    }

    #[getter]
    fn index_price_ticks(&self) -> u128 {
        self.inner.index_price_ticks
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyFundingRate>()?;
    m.add_class::<PyFundingPaidMode>()?;
    m.add_class::<PyFundingPaidLimit>()?;
    m.add_class::<PyFundingConfig>()?;
    m.add_class::<PyFundingData>()?;
    m.add_class::<PyFundingPayment>()?;
    m.add_class::<PyFundingPaid>()?;
    m.add_class::<PyFundingTerms>()?;
    Ok(())
}
