//! Python bindings for `largest_tradable_quantity` (`risk-portfolio`).

use std::cell::RefCell;

use pyo3::PyTraverseError;
use pyo3::exceptions::PyTypeError;
use pyo3::gc::PyVisit;
use pyo3::prelude::*;
use pyo3::types::PyAny;
use risk_core::RiskError;
use risk_portfolio::{
    BudgetUsage, QuantityGrid, SizingBinding, SizingBudget, SizingDecision,
    largest_tradable_quantity,
};
use rust_decimal::Decimal;

use crate::errors::risk_error_to_py;
use crate::portfolio::{decimal_to_py, py_to_decimal};

type UsageFn<'a> = Box<dyn Fn(Decimal) -> Result<Decimal, RiskError> + 'a>;

#[pyclass(name = "QuantityGrid", module = "risk_rs._risk_rs", eq, hash, frozen)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyQuantityGrid {
    inner: QuantityGrid,
}

#[pymethods]
impl PyQuantityGrid {
    #[new]
    fn new(
        min: &Bound<'_, PyAny>,
        step: &Bound<'_, PyAny>,
        max: &Bound<'_, PyAny>,
    ) -> PyResult<Self> {
        Ok(Self {
            inner: QuantityGrid {
                min: py_to_decimal(min)?,
                step: py_to_decimal(step)?,
                max: py_to_decimal(max)?,
            },
        })
    }

    #[getter]
    fn min<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.min)
    }

    #[getter]
    fn step<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.step)
    }

    #[getter]
    fn max<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.max)
    }
}

/// Budget whose usage is the Python callable `usage(quantity: Decimal) -> Decimal`.
#[pyclass(name = "SizingBudget", module = "risk_rs._risk_rs", frozen)]
pub(crate) struct PySizingBudget {
    name: String,
    limit: Decimal,
    usage: Py<PyAny>,
}

#[pymethods]
impl PySizingBudget {
    #[new]
    fn new(
        py: Python<'_>,
        name: String,
        limit: &Bound<'_, PyAny>,
        usage: Py<PyAny>,
    ) -> PyResult<Self> {
        if !usage.bind(py).is_callable() {
            return Err(PyTypeError::new_err("usage must be callable"));
        }
        Ok(Self {
            name,
            limit: py_to_decimal(limit)?,
            usage,
        })
    }

    #[getter]
    fn name(&self) -> &str {
        &self.name
    }

    #[getter]
    fn limit<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.limit)
    }

    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        visit.call(&self.usage)
    }
}

#[pyclass(name = "BudgetUsage", module = "risk_rs._risk_rs", eq, frozen)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PyBudgetUsage {
    inner: BudgetUsage,
}

#[pymethods]
impl PyBudgetUsage {
    #[getter]
    fn index(&self) -> usize {
        self.inner.index
    }

    #[getter]
    fn name(&self) -> &str {
        &self.inner.name
    }

    #[getter]
    fn usage<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.usage)
    }

    #[getter]
    fn limit<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.limit)
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

fn usages_to_py(usages: &[BudgetUsage]) -> Vec<PyBudgetUsage> {
    usages
        .iter()
        .map(|u| PyBudgetUsage { inner: u.clone() })
        .collect()
}

#[pyclass(name = "SizingBinding", module = "risk_rs._risk_rs", eq, frozen)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PySizingBinding {
    inner: SizingBinding,
}

#[pymethods]
impl PySizingBinding {
    #[getter]
    fn kind(&self) -> &'static str {
        match self.inner {
            SizingBinding::MaxQuantity => "MaxQuantity",
            SizingBinding::BelowMinQuantity => "BelowMinQuantity",
            SizingBinding::Budgets { .. } => "Budgets",
        }
    }

    #[getter]
    fn at_quantity<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyAny>>> {
        match self.inner {
            SizingBinding::Budgets { at_quantity, .. } => decimal_to_py(py, at_quantity).map(Some),
            SizingBinding::MaxQuantity | SizingBinding::BelowMinQuantity => Ok(None),
        }
    }

    #[getter]
    fn exceeded(&self) -> Vec<PyBudgetUsage> {
        match &self.inner {
            SizingBinding::Budgets { exceeded, .. } => usages_to_py(exceeded),
            SizingBinding::MaxQuantity | SizingBinding::BelowMinQuantity => Vec::new(),
        }
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

#[pyclass(name = "SizingDecision", module = "risk_rs._risk_rs", eq, frozen)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PySizingDecision {
    inner: SizingDecision,
}

#[pymethods]
impl PySizingDecision {
    #[getter]
    fn quantity<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        decimal_to_py(py, self.inner.quantity)
    }

    #[getter]
    fn usages(&self) -> Vec<PyBudgetUsage> {
        usages_to_py(&self.inner.usages)
    }

    #[getter]
    fn binding(&self) -> PySizingBinding {
        PySizingBinding {
            inner: self.inner.binding.clone(),
        }
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// An exception raised by a `usage` callable is returned as it is.
#[pyfunction]
#[pyo3(name = "largest_tradable_quantity")]
fn py_largest_tradable_quantity(
    py: Python<'_>,
    grid: &PyQuantityGrid,
    budgets: Vec<Py<PySizingBudget>>,
    max_candidates: u32,
) -> PyResult<PySizingDecision> {
    let raised: RefCell<Option<PyErr>> = RefCell::new(None);
    let usages: Vec<UsageFn<'_>> = budgets
        .iter()
        .map(|budget| -> UsageFn<'_> {
            Box::new(|quantity| {
                decimal_to_py(py, quantity)
                    .and_then(|q| budget.get().usage.bind(py).call1((q,)))
                    .and_then(|used| py_to_decimal(&used))
                    .map_err(|err| {
                        raised.replace(Some(err));
                        RiskError::InvalidInput("Python usage callback failed")
                    })
            })
        })
        .collect();
    let rust_budgets: Vec<SizingBudget<'_>> = budgets
        .iter()
        .zip(&usages)
        .map(|(budget, usage)| SizingBudget {
            name: &budget.get().name,
            limit: budget.get().limit,
            usage: usage.as_ref(),
        })
        .collect();
    let result = largest_tradable_quantity(&grid.inner, &rust_budgets, max_candidates);
    match raised.take() {
        Some(err) => Err(err),
        None => result
            .map(|inner| PySizingDecision { inner })
            .map_err(risk_error_to_py),
    }
}

/// Registers the sizing classes and function.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyQuantityGrid>()?;
    m.add_class::<PySizingBudget>()?;
    m.add_class::<PyBudgetUsage>()?;
    m.add_class::<PySizingBinding>()?;
    m.add_class::<PySizingDecision>()?;
    m.add_function(wrap_pyfunction!(py_largest_tradable_quantity, m)?)?;
    Ok(())
}
