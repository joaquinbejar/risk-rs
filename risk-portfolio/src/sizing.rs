//! Deterministic search of the largest tradable quantity that respects a set of budgets.

use risk_core::RiskError;
use rust_decimal::Decimal;

/// Tradable quantities `min, min + step, min + 2 * step, ...` up to `max`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct QuantityGrid {
    /// Smallest tradable quantity (`> 0`).
    pub min: Decimal,
    /// Distance between consecutive quantities (`> 0`).
    pub step: Decimal,
    /// Largest quantity wanted. It is rounded down to the grid.
    pub max: Decimal,
}

/// Budget that a quantity must respect: it holds when `usage(quantity) <= limit`.
///
/// `usage` receives the exact quantity under test and must revalue the risk of trading it, such as
/// the worst-case loss of the portfolio including the order. It is never interpolated or scaled.
#[derive(Clone, Copy)]
pub struct SizingBudget<'a> {
    /// Name reported when the budget binds.
    pub name: &'a str,
    /// Largest allowed usage.
    pub limit: Decimal,
    /// Usage of the budget at a given quantity.
    pub usage: &'a dyn Fn(Decimal) -> Result<Decimal, RiskError>,
}

/// Usage of one budget at a tested quantity.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BudgetUsage {
    /// Position of the budget in the caller's list.
    pub index: usize,
    /// Name of the budget.
    pub name: String,
    /// Usage at the tested quantity.
    pub usage: Decimal,
    /// Limit of the budget.
    pub limit: Decimal,
}

/// Why a larger quantity was not chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SizingBinding {
    /// The largest quantity of the grid respects every budget.
    MaxQuantity,
    /// `max` is below the smallest tradable quantity.
    BelowMinQuantity,
    /// These budgets, in the caller's order, are exceeded at the next larger tradable quantity.
    Budgets {
        /// Next larger tradable quantity, where the budgets fail.
        at_quantity: Decimal,
        /// Every budget exceeded there.
        exceeded: Vec<BudgetUsage>,
    },
}

/// Result of [`largest_tradable_quantity`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SizingDecision {
    /// Chosen quantity, or zero when no tradable quantity respects every budget.
    pub quantity: Decimal,
    /// Usage of every budget at `quantity` (empty when it is zero).
    pub usages: Vec<BudgetUsage>,
    /// What prevents a larger quantity.
    pub binding: SizingBinding,
}

fn all_usages(
    budgets: &[SizingBudget<'_>],
    quantity: Decimal,
) -> Result<Vec<BudgetUsage>, RiskError> {
    budgets
        .iter()
        .enumerate()
        .map(|(index, budget)| {
            Ok(BudgetUsage {
                index,
                name: budget.name.to_owned(),
                usage: (budget.usage)(quantity)?,
                limit: budget.limit,
            })
        })
        .collect()
}

fn respects_all(budgets: &[SizingBudget<'_>], quantity: Decimal) -> Result<bool, RiskError> {
    for budget in budgets {
        if (budget.usage)(quantity)? > budget.limit {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Returns the largest quantity of `grid` at which every budget holds.
///
/// Quantities are tested one by one from the largest down, and each test revalues the budgets at
/// that quantity. Risk is **not** assumed to grow with quantity: an order that hedges the
/// portfolio can break a budget when it is small and respect it when it is larger, so a bisection
/// would be wrong. For the same reason, quantities below the result may break a budget, and a
/// partial fill needs its own check.
///
/// `max_candidates` bounds the number of quantities tested. Reaching it is an error, because a
/// larger valid quantity cannot be told apart from none.
///
/// # Errors
/// Returns [`RiskError::InvalidInput`] when `min` or `step` is not positive, `budgets` is empty, or
/// `max_candidates` is reached without an answer; [`RiskError::ArithmeticOverflow`] when the grid
/// cannot be represented; and any error returned by a budget.
pub fn largest_tradable_quantity(
    grid: &QuantityGrid,
    budgets: &[SizingBudget<'_>],
    max_candidates: u32,
) -> Result<SizingDecision, RiskError> {
    if grid.min <= Decimal::ZERO || grid.step <= Decimal::ZERO {
        return Err(RiskError::InvalidInput(
            "quantity grid requires positive min and step",
        ));
    }
    if budgets.is_empty() {
        return Err(RiskError::InvalidInput(
            "sizing requires at least one budget",
        ));
    }
    if grid.max < grid.min {
        return Ok(SizingDecision {
            quantity: Decimal::ZERO,
            usages: Vec::new(),
            binding: SizingBinding::BelowMinQuantity,
        });
    }

    let remainder = grid
        .max
        .checked_sub(grid.min)
        .and_then(|span| span.checked_rem(grid.step))
        .ok_or(RiskError::ArithmeticOverflow)?;
    let mut quantity = grid
        .max
        .checked_sub(remainder)
        .ok_or(RiskError::ArithmeticOverflow)?;
    let mut rejected: Option<Decimal> = None;

    for _ in 0..max_candidates {
        let fits = respects_all(budgets, quantity)?;
        if !fits {
            rejected = Some(quantity);
            quantity = quantity
                .checked_sub(grid.step)
                .ok_or(RiskError::ArithmeticOverflow)?;
        }
        if fits || quantity < grid.min {
            let binding = match rejected {
                None => SizingBinding::MaxQuantity,
                Some(at_quantity) => SizingBinding::Budgets {
                    at_quantity,
                    exceeded: all_usages(budgets, at_quantity)?
                        .into_iter()
                        .filter(|u| u.usage > u.limit)
                        .collect(),
                },
            };
            return Ok(if fits {
                SizingDecision {
                    quantity,
                    usages: all_usages(budgets, quantity)?,
                    binding,
                }
            } else {
                SizingDecision {
                    quantity: Decimal::ZERO,
                    usages: Vec::new(),
                    binding,
                }
            });
        }
    }
    Err(RiskError::InvalidInput(
        "sizing reached max_candidates without a valid quantity",
    ))
}
