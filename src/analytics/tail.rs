//! Extreme Value Theory (Peaks-Over-Threshold Generalized Pareto Distribution) and
//! drawdown / Ulcer / Calmar / Sterling tail-risk analytics (ADR 0005 §4.3).

use crate::analytics::AnalyticsError;

/// Fitted Generalized Pareto Distribution parameters over threshold `threshold`.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct GpdFit {
    /// Tail shape parameter `xi`.
    pub xi: f64,
    /// Positive scale parameter `beta > 0`.
    pub beta: f64,
    /// Peaks-over-threshold cutoff `u`.
    pub threshold: f64,
    /// Empirical exceedance probability `N_u / N`.
    pub exceedance_prob: f64,
}

/// Summary drawdown and risk-adjusted path metrics over an equity curve.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DrawdownMetrics {
    /// Maximum peak-to-trough fractional drawdown in `[0.0, 1.0]`.
    pub max_drawdown: f64,
    /// Longest underwater duration in observation steps.
    pub max_drawdown_duration: usize,
    /// Root-mean-square percentage drawdown (`Ulcer Index`).
    pub ulcer_index: f64,
    /// Annualized return divided by `max_drawdown` (`None` if zero drawdown).
    pub calmar_ratio: Option<f64>,
    /// Annualized return divided by `ulcer_index` / average drawdown (`None` if zero).
    pub sterling_ratio: Option<f64>,
}

/// Fits a Generalized Pareto Distribution (GPD) to excesses `(L_i - threshold)` for
/// `L_i > threshold` using Hosking & Wallis Probability-Weighted Moments (PWM).
///
/// # Errors
/// Returns [`AnalyticsError::InvalidInput`] if fewer than 5 exceedances exist or data is non-finite.
pub fn fit_gpd_pot(losses: &[f64], threshold: f64) -> Result<GpdFit, AnalyticsError> {
    if losses.is_empty() || !threshold.is_finite() {
        return Err(AnalyticsError::InvalidInput(
            "GPD POT requires non-empty losses and finite threshold",
        ));
    }
    let mut exceedances = Vec::new();
    for &l in losses {
        if !l.is_finite() {
            return Err(AnalyticsError::InvalidInput("non-finite loss in GPD POT"));
        }
        if l > threshold {
            exceedances.push(l - threshold);
        }
    }
    let nu = exceedances.len();
    if nu < 5 {
        return Err(AnalyticsError::InvalidInput(
            "GPD POT requires at least 5 threshold exceedances",
        ));
    }
    exceedances.sort_by(|a, b| a.total_cmp(b));

    let nu_f = nu as f64;
    let mut alpha0 = 0.0_f64;
    let mut alpha1 = 0.0_f64;
    for (i, &x) in exceedances.iter().enumerate() {
        let p_i = ((i as f64) + 0.65) / nu_f;
        alpha0 += x;
        alpha1 += (1.0 - p_i) * x;
    }
    alpha0 /= nu_f;
    alpha1 /= nu_f;

    let denom = alpha0 - 2.0 * alpha1;
    if denom.abs() <= 1.0e-15 || alpha0 <= 0.0 {
        return Err(AnalyticsError::ConvergenceFailed(
            "degenerate GPD moments on tail exceedances",
        ));
    }
    let xi = 2.0 - alpha0 / denom;
    let beta = (2.0 * alpha0 * alpha1) / denom;
    if !xi.is_finite() || !beta.is_finite() || beta <= 0.0 || xi >= 1.0 {
        return Err(AnalyticsError::InvalidInput(
            "fitted GPD parameters outside beta > 0 and xi < 1.0 finite-mean domain",
        ));
    }

    Ok(GpdFit {
        xi,
        beta,
        threshold,
        exceedance_prob: nu_f / (losses.len() as f64),
    })
}

/// Computes EVT Value-at-Risk and Expected Shortfall at confidence `alpha > 1 - exceedance_prob`.
///
/// # Errors
/// Returns [`AnalyticsError::InvalidInput`] on invalid `alpha`, `beta <= 0`, or `xi >= 1`.
pub fn evt_var_es(fit: &GpdFit, alpha: f64) -> Result<(f64, f64), AnalyticsError> {
    if !alpha.is_finite()
        || alpha <= 0.0
        || alpha >= 1.0
        || !fit.xi.is_finite()
        || !fit.beta.is_finite()
        || !fit.threshold.is_finite()
        || !fit.exceedance_prob.is_finite()
        || fit.beta <= 0.0
        || fit.xi >= 1.0
        || fit.exceedance_prob <= 0.0
        || fit.exceedance_prob > 1.0
        || alpha <= 1.0 - fit.exceedance_prob
        || (1.0 - alpha) >= fit.exceedance_prob
    {
        return Err(AnalyticsError::InvalidInput(
            "invalid GPD fit or alpha <= 1 - exceedance_prob for EVT VaR/ES",
        ));
    }
    let tail_ratio = (1.0 - alpha) / fit.exceedance_prob;
    let var = if fit.xi.abs() < 1.0e-10 {
        fit.threshold - fit.beta * libm::log(tail_ratio)
    } else {
        fit.threshold + (fit.beta / fit.xi) * (libm::pow(tail_ratio, -fit.xi) - 1.0)
    };
    let es = (var + fit.beta - fit.xi * fit.threshold) / (1.0 - fit.xi);
    if !var.is_finite() || !es.is_finite() {
        return Err(AnalyticsError::NonFiniteResult(
            "EVT VaR/ES became non-finite",
        ));
    }
    Ok((var, if es > var { es } else { var }))
}

/// Computes pathwise drawdown metrics (`max_drawdown`, duration, `ulcer_index`, Calmar, Sterling)
/// over an equity curve with strictly positive points.
///
/// # Errors
/// Returns [`AnalyticsError::InvalidInput`] for `< 2` observations, non-positive/non-finite
/// equity values, or non-finite / `<= 0.0` `periods_per_year`.
/// Returns [`AnalyticsError::NonFiniteResult`] when annualization or a reported metric
/// (`total_ratio`, `cagr`, `max_drawdown`, `ulcer_index`, `calmar_ratio`, or `sterling_ratio`)
/// is non-finite.
pub fn compute_drawdown_metrics(
    equity_curve: &[f64],
    periods_per_year: f64,
) -> Result<DrawdownMetrics, AnalyticsError> {
    if equity_curve.len() < 2 || !periods_per_year.is_finite() || periods_per_year <= 0.0 {
        return Err(AnalyticsError::InvalidInput(
            "drawdown metrics require at least 2 equity points and periods_per_year > 0",
        ));
    }
    for &eq in equity_curve {
        if !eq.is_finite() || eq <= 0.0 {
            return Err(AnalyticsError::InvalidInput(
                "equity curve points must be finite and strictly positive",
            ));
        }
    }

    let mut peak = equity_curve[0];
    let mut max_dd = 0.0_f64;
    let mut cur_dur = 0_usize;
    let mut max_dur = 0_usize;
    let mut sq_dd_sum = 0.0_f64;

    for &eq in equity_curve {
        if eq >= peak {
            peak = eq;
            cur_dur = 0;
        } else {
            cur_dur += 1;
            if cur_dur > max_dur {
                max_dur = cur_dur;
            }
        }
        let dd = (peak - eq) / peak;
        if dd > max_dd {
            max_dd = dd;
        }
        sq_dd_sum += dd * dd;
    }

    let n_f = equity_curve.len() as f64;
    let ulcer_index = libm::sqrt(sq_dd_sum / n_f);
    if !max_dd.is_finite() || !ulcer_index.is_finite() {
        return Err(AnalyticsError::NonFiniteResult(
            "drawdown magnitude or ulcer index is non-finite",
        ));
    }

    let total_ratio = equity_curve[equity_curve.len() - 1] / equity_curve[0];
    if !total_ratio.is_finite() {
        return Err(AnalyticsError::NonFiniteResult(
            "drawdown total return ratio is non-finite",
        ));
    }

    let inv_ann_years = periods_per_year / ((equity_curve.len() - 1) as f64);
    if !inv_ann_years.is_finite() {
        return Err(AnalyticsError::NonFiniteResult(
            "annualization exponent is non-finite",
        ));
    }

    let cagr = libm::pow(total_ratio, inv_ann_years) - 1.0;
    if !cagr.is_finite() {
        return Err(AnalyticsError::NonFiniteResult(
            "annualized return (CAGR) is non-finite",
        ));
    }

    let calmar_ratio = if max_dd > 0.0 {
        let ratio = cagr / max_dd;
        if !ratio.is_finite() {
            return Err(AnalyticsError::NonFiniteResult(
                "Calmar ratio is non-finite",
            ));
        }
        Some(ratio)
    } else {
        None
    };
    let sterling_ratio = if ulcer_index > 0.0 {
        let ratio = cagr / ulcer_index;
        if !ratio.is_finite() {
            return Err(AnalyticsError::NonFiniteResult(
                "Sterling ratio is non-finite",
            ));
        }
        Some(ratio)
    } else {
        None
    };

    Ok(DrawdownMetrics {
        max_drawdown: max_dd,
        max_drawdown_duration: max_dur,
        ulcer_index,
        calmar_ratio,
        sterling_ratio,
    })
}
