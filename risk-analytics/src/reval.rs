//! Historical and filtered historical VaR / ES with full repricing of every position.
//!
//! Each return row is a joint shock of all risk factors (spot returns, volatility changes, or any
//! other factor the pricer understands). Every position is repriced under every row, so the loss
//! of a non-linear position comes from its repriced value and not from a sensitivity.

use crate::error::AnalyticsError;
use crate::var::{FullRevalPricer, filtered_historical_returns, tail_count};

/// Prices each position of a portfolio under a risk-factor shock.
///
/// The portfolio loss of a scenario is the sum of its position losses, which is what makes the
/// component ES of [`FullRevalTailReport`] add up to the portfolio ES.
pub trait PositionRevalPricer {
    /// Number of positions written by [`position_losses`](Self::position_losses).
    fn position_count(&self) -> usize;

    /// Writes the **loss** of each position (positive = loss, negative = profit) under the shock
    /// vector `returns` into `losses`, whose length is [`position_count`](Self::position_count).
    ///
    /// # Errors
    /// Returns [`AnalyticsError`] if the shock length is invalid or repricing fails.
    fn position_losses(&self, returns: &[f64], losses: &mut [f64]) -> Result<(), AnalyticsError>;
}

/// Adapts a portfolio-level [`FullRevalPricer`] as a single position.
///
/// The report then has one component, equal to the portfolio ES.
#[derive(Clone, Copy)]
pub struct AggregateRevalPricer<'a>(
    /// Portfolio-level pricer.
    pub &'a dyn FullRevalPricer,
);

impl PositionRevalPricer for AggregateRevalPricer<'_> {
    fn position_count(&self) -> usize {
        1
    }

    fn position_losses(&self, returns: &[f64], losses: &mut [f64]) -> Result<(), AnalyticsError> {
        let [loss] = losses else {
            return Err(AnalyticsError::InvalidInput(
                "aggregate pricer requires a loss buffer of length 1",
            ));
        };
        *loss = self.0.scenario_loss(returns)?;
        Ok(())
    }
}

/// Position repriced by [`RevalPortfolio`].
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RevalPosition {
    /// Signed quantity (negative for a short position).
    pub quantity: f64,
    /// Contract multiplier (`> 0`).
    pub multiplier: f64,
    /// Current unit value.
    pub current_value: f64,
    /// Lowest unit value the instrument can take (`Some(0.0)` for an option, `None` when the value
    /// has no lower bound). Repriced values below it are raised to it, which caps the loss of a
    /// long position at `quantity * multiplier * (current_value - value_floor)`.
    pub value_floor: Option<f64>,
}

/// Portfolio whose unit values under a shock are supplied by a pricing function.
///
/// `unit_value(position_index, returns)` returns the repriced unit value of a position.
#[derive(Debug, Clone)]
pub struct RevalPortfolio<F> {
    positions: Vec<RevalPosition>,
    unit_value: F,
}

impl<F> RevalPortfolio<F>
where
    F: Fn(usize, &[f64]) -> Result<f64, AnalyticsError>,
{
    /// Builds a portfolio from its positions and a unit pricing function.
    ///
    /// # Errors
    /// Returns [`AnalyticsError::InvalidInput`] when a field is non-finite, a multiplier is not
    /// positive, or a current value lies below its floor.
    pub fn new(positions: Vec<RevalPosition>, unit_value: F) -> Result<Self, AnalyticsError> {
        for pos in &positions {
            if !pos.quantity.is_finite()
                || !pos.multiplier.is_finite()
                || pos.multiplier <= 0.0
                || !pos.current_value.is_finite()
            {
                return Err(AnalyticsError::InvalidInput(
                    "RevalPosition requires finite fields and multiplier > 0",
                ));
            }
            if let Some(floor) = pos.value_floor
                && (!floor.is_finite() || pos.current_value < floor)
            {
                return Err(AnalyticsError::InvalidInput(
                    "RevalPosition value_floor must be finite and not above current_value",
                ));
            }
        }
        Ok(Self {
            positions,
            unit_value,
        })
    }

    /// Positions in component order.
    #[must_use]
    pub fn positions(&self) -> &[RevalPosition] {
        &self.positions
    }

    fn loss(&self, index: usize, returns: &[f64]) -> Result<f64, AnalyticsError> {
        let pos = &self.positions[index];
        let repriced = (self.unit_value)(index, returns)?;
        if !repriced.is_finite() {
            return Err(AnalyticsError::NonFiniteResult(
                "repriced unit value is non-finite",
            ));
        }
        let value = match pos.value_floor {
            Some(floor) if repriced < floor => floor,
            _ => repriced,
        };
        let loss = pos.quantity * pos.multiplier * (pos.current_value - value);
        if !loss.is_finite() {
            return Err(AnalyticsError::NonFiniteResult(
                "repriced position loss is non-finite",
            ));
        }
        Ok(loss)
    }
}

impl<F> PositionRevalPricer for RevalPortfolio<F>
where
    F: Fn(usize, &[f64]) -> Result<f64, AnalyticsError>,
{
    fn position_count(&self) -> usize {
        self.positions.len()
    }

    fn position_losses(&self, returns: &[f64], losses: &mut [f64]) -> Result<(), AnalyticsError> {
        if losses.len() != self.positions.len() {
            return Err(AnalyticsError::InvalidInput(
                "loss buffer length must match the number of positions",
            ));
        }
        for (i, slot) in losses.iter_mut().enumerate() {
            *slot = self.loss(i, returns)?;
        }
        Ok(())
    }
}

/// Allows the same portfolio in [`monte_carlo_var_es`](crate::var::monte_carlo_var_es).
impl<F> FullRevalPricer for RevalPortfolio<F>
where
    F: Fn(usize, &[f64]) -> Result<f64, AnalyticsError>,
{
    fn scenario_loss(&self, returns: &[f64]) -> Result<f64, AnalyticsError> {
        let mut total = 0.0_f64;
        for i in 0..self.positions.len() {
            total += self.loss(i, returns)?;
        }
        if !total.is_finite() {
            return Err(AnalyticsError::NonFiniteResult(
                "repriced portfolio loss is non-finite",
            ));
        }
        Ok(total)
    }
}

/// Tail-risk report of a fully repriced portfolio.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FullRevalTailReport {
    /// Empirical quantile Value-at-Risk at confidence `alpha`.
    pub var: f64,
    /// Mean portfolio loss over the tail scenarios (`ES >= VaR`).
    pub expected_shortfall: f64,
    /// Mean loss of each position over the same tail scenarios (`sum == expected_shortfall`).
    /// A negative component is a hedge that gains in the tail.
    pub component_es: Vec<f64>,
    /// Rows of the input panel that form the tail, largest loss first (earliest row on a tie).
    pub tail_rows: Vec<usize>,
}

/// Mean loss of the tail. When the plain sum overflows, each loss is divided before it is added.
fn tail_mean(tail: &[(f64, usize)]) -> f64 {
    let count = tail.len() as f64;
    let sum: f64 = tail.iter().fold(0.0, |acc, &(loss, _)| acc + loss);
    if sum.is_finite() {
        sum / count
    } else {
        tail.iter().fold(0.0, |acc, &(loss, _)| acc + loss / count)
    }
}

/// Historical Simulation VaR, ES, and component ES with full repricing of every position.
///
/// The tail holds `max(1, floor((1 - alpha) * t_obs))` scenarios, as in
/// [`historical_var_es`](crate::var::historical_var_es).
///
/// # Errors
/// Returns [`AnalyticsError::InvalidInput`] on a dimension mismatch, `alpha` outside `(0, 1)`,
/// an empty portfolio, or a non-finite return; [`AnalyticsError::NonFiniteResult`] when a loss or
/// an aggregate is non-finite; and any error of `pricer`.
pub fn historical_full_reval_var_es(
    returns_row_major: &[f64],
    t_obs: usize,
    n_factors: usize,
    pricer: &dyn PositionRevalPricer,
    alpha: f64,
) -> Result<FullRevalTailReport, AnalyticsError> {
    if t_obs == 0 || n_factors == 0 || t_obs.checked_mul(n_factors) != Some(returns_row_major.len())
    {
        return Err(AnalyticsError::InvalidInput(
            "invalid historical return panel dimensions",
        ));
    }
    if !alpha.is_finite() || alpha <= 0.0 || alpha >= 1.0 {
        return Err(AnalyticsError::InvalidInput("alpha must lie in (0, 1)"));
    }
    if returns_row_major.iter().any(|x| !x.is_finite()) {
        return Err(AnalyticsError::InvalidInput("non-finite historical input"));
    }
    let n_pos = pricer.position_count();
    let Some(cells) = t_obs.checked_mul(n_pos).filter(|&c| c > 0) else {
        return Err(AnalyticsError::InvalidInput(
            "full revaluation requires at least one position",
        ));
    };

    let mut position_losses = vec![0.0_f64; cells];
    let mut losses = Vec::with_capacity(t_obs);
    for (t, (row, out)) in returns_row_major
        .chunks_exact(n_factors)
        .zip(position_losses.chunks_exact_mut(n_pos))
        .enumerate()
    {
        pricer.position_losses(row, out)?;
        let mut total = 0.0_f64;
        for &loss in out.iter() {
            total += loss;
        }
        if !total.is_finite() {
            return Err(AnalyticsError::NonFiniteResult(
                "repriced portfolio loss is non-finite",
            ));
        }
        losses.push((total, t));
    }

    let k_eff = tail_count(t_obs, alpha);
    losses.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    losses.truncate(k_eff);

    let var = losses[k_eff - 1].0;
    let k_f = k_eff as f64;
    let mut component_es = vec![0.0_f64; n_pos];
    for &(_, t) in &losses {
        for (acc, &l) in component_es
            .iter_mut()
            .zip(&position_losses[t * n_pos..(t + 1) * n_pos])
        {
            *acc += l / k_f;
        }
    }
    let raw_es = tail_mean(&losses);
    if !raw_es.is_finite() || component_es.iter().any(|x| !x.is_finite()) {
        return Err(AnalyticsError::NonFiniteResult(
            "full revaluation VaR/ES produced non-finite value",
        ));
    }
    Ok(FullRevalTailReport {
        var,
        expected_shortfall: if raw_es > var { raw_es } else { var },
        component_es,
        tail_rows: losses.into_iter().map(|(_, t)| t).collect(),
    })
}

/// Filtered Historical Simulation VaR, ES, and component ES with full repricing.
///
/// Filters every risk-factor column with
/// [`filtered_historical_returns`] and reprices the
/// portfolio under the filtered rows. `tail_rows` refers to rows of the original panel, so it
/// never contains one of the first `warmup_obs` rows.
///
/// # Errors
/// Same conditions as [`filtered_historical_returns`]
/// and [`historical_full_reval_var_es`].
pub fn filtered_historical_full_reval_var_es(
    returns_row_major: &[f64],
    t_obs: usize,
    n_factors: usize,
    pricer: &dyn PositionRevalPricer,
    alpha: f64,
    decay_lambda: f64,
    warmup_obs: usize,
) -> Result<FullRevalTailReport, AnalyticsError> {
    let filtered = filtered_historical_returns(
        returns_row_major,
        t_obs,
        n_factors,
        decay_lambda,
        warmup_obs,
    )?;
    let mut report =
        historical_full_reval_var_es(&filtered, t_obs - warmup_obs, n_factors, pricer, alpha)?;
    for row in &mut report.tail_rows {
        *row += warmup_obs;
    }
    Ok(report)
}
