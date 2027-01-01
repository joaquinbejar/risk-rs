//! Stress budget check with an opt-in exemption for orders that reduce portfolio risk.

use risk_core::RejectReason;
use rust_decimal::Decimal;

use super::engine::StressEngine;
use super::scenario::{StressPosition, StressReport};

/// Approval returned by [`StressEngine::check_stress_budget_allowing_reduction`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct StressBudgetApproval {
    /// Stress report of the portfolio after the candidate order.
    pub report: StressReport,
    /// Worst-case loss before the order when it was approved **above** the budget because it
    /// lowers that loss; `None` when the portfolio is within budget.
    pub reduced_from: Option<Decimal>,
}

impl StressEngine {
    /// Like [`check_stress_budget`](StressEngine::check_stress_budget), but also approves an order
    /// that leaves the portfolio above `stress_budget` when its worst-case loss after the order is
    /// strictly lower than before it.
    ///
    /// Without this exemption, a portfolio over budget cannot be reduced in steps. The comparison
    /// is made on the worst case of the whole portfolio: a single scenario may still get worse as
    /// long as the worst one improves.
    ///
    /// # Errors
    /// Same as [`check_stress_budget`](StressEngine::check_stress_budget), applied to both
    /// portfolios. `current_positions` is only evaluated when the budget is exceeded.
    pub fn check_stress_budget_allowing_reduction(
        &self,
        current_positions: &[StressPosition],
        positions_with_candidate: &[StressPosition],
        stress_budget: Decimal,
    ) -> Result<StressBudgetApproval, RejectReason> {
        let report = self.evaluate_for_budget(positions_with_candidate)?;
        if report.worst_case_loss <= stress_budget {
            return Ok(StressBudgetApproval {
                report,
                reduced_from: None,
            });
        }
        let before = self.evaluate_for_budget(current_positions)?.worst_case_loss;
        if report.worst_case_loss < before {
            return Ok(StressBudgetApproval {
                report,
                reduced_from: Some(before),
            });
        }
        Err(RejectReason::StressBudgetExceeded)
    }
}
