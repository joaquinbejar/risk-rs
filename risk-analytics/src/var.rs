//! Value-at-Risk (VaR), Expected Shortfall (ES / CVaR), Euler risk attribution,
//! Maillard-guarded Cornish-Fisher expansion, Historical / Filtered Historical Simulation,
//! and seeded antithetic Monte Carlo with full-revaluation callbacks (ADR 0005 §4.2).

use crate::cov::{CovarianceMatrix, cholesky_lower_unchecked};
use crate::error::AnalyticsError;
use crate::rng::Xoshiro256PlusPlus;

const TWO_PI: f64 = 2.0 * core::f64::consts::PI;

/// Exact Euler VaR / ES decomposition for positively homogeneous Delta-Normal portfolios.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ParametricVarReport {
    /// Portfolio Value-at-Risk at confidence `alpha` (positive loss number).
    pub var: f64,
    /// Portfolio Expected Shortfall (`ES >= VaR`).
    pub expected_shortfall: f64,
    /// Portfolio expected return `w^T mu`.
    pub portfolio_mean: f64,
    /// Portfolio return standard deviation `sqrt(w^T Sigma w)`.
    pub portfolio_vol: f64,
    /// Exact Euler marginal VaR (`dVaR / dw_i`).
    pub marginal_var: Vec<f64>,
    /// Exact Euler component VaR (`w_i * marginal_var[i]`; `sum == var`).
    pub component_var: Vec<f64>,
    /// Standalone incremental VaR upon removing each asset (`VaR(w) - VaR(w without i)`).
    pub incremental_var: Vec<f64>,
}

/// Empirical tail-risk report returned by Historical, FHS, and Monte Carlo estimators.
///
/// Attribution fields are explicitly typed as empirical tail-expectation / finite-difference
/// estimators rather than exact Euler derivatives (ADR 0005 §4.2 / Claude R14).
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct EmpiricalTailReport {
    /// Empirical quantile Value-at-Risk at confidence `alpha`.
    pub var: f64,
    /// Empirical conditional tail-expectation Expected Shortfall (`ES >= VaR`).
    pub expected_shortfall: f64,
    /// Empirical Component Expected Shortfall (`w_i * E[-r_i | L >= VaR]`) when linear asset paths are known.
    pub empirical_component_es: Vec<f64>,
    /// Empirical finite-difference Marginal VaR estimator across asset perturbations.
    pub empirical_marginal_var_fd: Vec<f64>,
}

/// Caller-supplied non-linear portfolio pricing callback for Monte Carlo full revaluation
/// inside `analytics` (ADR 0005 §4.2).
pub trait FullRevalPricer {
    /// Returns simulated portfolio **loss** (positive = loss, negative = profit) given simulated
    /// asset return shock vector `returns` of length `N`.
    ///
    /// # Errors
    /// Returns [`AnalyticsError`] if shock length is invalid or repricing fails numerically.
    fn scenario_loss(&self, returns: &[f64]) -> Result<f64, AnalyticsError>;
}

/// Standard normal probability density function `phi(z)` computed via `libm`.
#[inline]
#[must_use]
pub fn norm_pdf(z: f64) -> f64 {
    libm::exp(-0.5 * z * z) / libm::sqrt(TWO_PI)
}

/// Standard normal inverse cumulative distribution function `Phi^-1(p)` for
/// `0.0 < p < 1.0` using Peter Acklam's minimax rational approximation and `libm`.
///
/// # Errors
/// Returns [`AnalyticsError::InvalidInput`] if `p` is outside `(0.0, 1.0)` or non-finite.
pub fn norm_inv_cdf(p: f64) -> Result<f64, AnalyticsError> {
    if !p.is_finite() || p <= 0.0 || p >= 1.0 {
        return Err(AnalyticsError::InvalidInput(
            "quantile alpha must lie strictly inside (0.0, 1.0)",
        ));
    }

    const A: [f64; 6] = [
        -3.969_683_028_665_376e1,
        2.209_460_984_245_205e2,
        -2.759_285_104_469_687e2,
        1.383_577_518_672_69e2,
        -3.066_479_806_614_716e1,
        2.506_628_277_459_239e0,
    ];
    const B: [f64; 5] = [
        -5.447_609_879_822_406e1,
        1.615_858_368_580_409e2,
        -1.556_989_798_598_866e2,
        6.680_131_188_771_972e1,
        -1.328_068_155_288_572e1,
    ];
    const C: [f64; 6] = [
        -7.784_894_002_430_293e-3,
        -3.223_964_580_411_365e-1,
        -2.400_758_277_161_838e0,
        -2.549_732_539_343_734e0,
        4.374_664_141_464_968e0,
        2.938_163_982_698_783e0,
    ];
    const D: [f64; 4] = [
        7.784_695_709_041_462e-3,
        3.224_671_290_700_398e-1,
        2.445_134_137_142_996e0,
        3.754_408_661_907_416e0,
    ];

    let p_low = 0.02425_f64;
    let p_high = 1.0 - p_low;

    let z = if p < p_low {
        let q = libm::sqrt(-2.0 * libm::log(p));
        let num = ((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5];
        let den = (((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0;
        num / den
    } else if p <= p_high {
        let q = p - 0.5;
        let r = q * q;
        let num = (((((A[0] * r + A[1]) * r + A[2]) * r + A[3]) * r + A[4]) * r + A[5]) * q;
        let den = ((((B[0] * r + B[1]) * r + B[2]) * r + B[3]) * r + B[4]) * r + 1.0;
        num / den
    } else {
        let q = libm::sqrt(-2.0 * libm::log(1.0 - p));
        let num = ((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5];
        let den = (((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0;
        -(num / den)
    };
    if !z.is_finite() {
        return Err(AnalyticsError::NonFiniteResult(
            "inverse normal quantile overflowed",
        ));
    }
    Ok(z)
}

/// Computes Delta-Normal VaR, Expected Shortfall, and **exact** Euler Marginal, Component,
/// and Incremental VaR (`sum(component_var) == var`).
///
/// # Errors
/// Returns [`AnalyticsError`] when `alpha` is not in `(0.5, 1.0)`, dimensions mismatch,
/// portfolio variance is non-positive, or a figure of the report overflows.
pub fn parametric_var_es(
    mean_returns: &[f64],
    cov: &CovarianceMatrix,
    weights: &[f64],
    alpha: f64,
) -> Result<ParametricVarReport, AnalyticsError> {
    let n = cov.dim;
    if n == 0 || n.checked_mul(n) != Some(cov.data.len()) {
        return Err(AnalyticsError::InvalidInput(
            "covariance matrix dimensions do not match backing storage",
        ));
    }
    if mean_returns.len() != n || weights.len() != n {
        return Err(AnalyticsError::InvalidInput(
            "mean_returns and weights length must match covariance dimension",
        ));
    }
    if !alpha.is_finite() || alpha <= 0.5 || alpha >= 1.0 {
        return Err(AnalyticsError::InvalidInput(
            "parametric VaR confidence alpha must lie in (0.5, 1.0)",
        ));
    }

    let mut portfolio_mean = 0.0_f64;
    for i in 0..n {
        if !mean_returns[i].is_finite() || !weights[i].is_finite() {
            return Err(AnalyticsError::InvalidInput("non-finite return or weight"));
        }
        portfolio_mean += weights[i] * mean_returns[i];
    }

    let mut sigma_w_stack = [0.0_f64; 256];
    let mut sigma_w_heap = Vec::new();
    let sigma_w: &mut [f64] = if n <= sigma_w_stack.len() {
        &mut sigma_w_stack[..n]
    } else {
        sigma_w_heap.resize(n, 0.0);
        &mut sigma_w_heap[..n]
    };
    let port_var = cov.mat_vec_mul_and_quad_into(weights, sigma_w)?;
    if port_var <= 0.0 {
        return Err(AnalyticsError::NotPositiveDefinite(
            "portfolio variance must be strictly positive for Euler VaR attribution",
        ));
    }
    // IEEE-754 hardware sqrt (`sqrtsd` / `fsqrt`) is exact 0.5-ULP rounded, matching `libm::sqrt`
    // bit-for-bit on finite x >= 0 while avoiding ~65-80 ns/call software sqrt overhead.
    let portfolio_vol = port_var.sqrt();
    let z = norm_inv_cdf(alpha)?;

    let var = -portfolio_mean + z * portfolio_vol;
    let expected_shortfall = -portfolio_mean + (norm_pdf(z) / (1.0 - alpha)) * portfolio_vol;

    let mut marginal_var = Vec::with_capacity(n);
    let mut component_var = Vec::with_capacity(n);
    let mut incremental_var = Vec::with_capacity(n);

    for i in 0..n {
        let w_i = weights[i];
        let mvar = -mean_returns[i] + z * (sigma_w[i] / portfolio_vol);
        marginal_var.push(mvar);
        component_var.push(w_i * mvar);

        let sub_mean = portfolio_mean - w_i * mean_returns[i];
        let sub_v = if n == 1 {
            0.0
        } else {
            (port_var - 2.0 * w_i * sigma_w[i] + w_i * w_i * cov.data[i * n + i]).max(0.0)
        };
        if !sub_v.is_finite() {
            return Err(AnalyticsError::NonFiniteResult(
                "incremental portfolio variance is non-finite",
            ));
        }
        let sub_vol = if sub_v > 0.0 { sub_v.sqrt() } else { 0.0 };
        let sub_var = -sub_mean + z * sub_vol;
        incremental_var.push(var - sub_var);
    }
    if [var, expected_shortfall, portfolio_mean, portfolio_vol]
        .iter()
        .chain(&marginal_var)
        .chain(&component_var)
        .chain(&incremental_var)
        .any(|x| !x.is_finite())
    {
        return Err(AnalyticsError::NonFiniteResult(
            "parametric VaR/ES produced non-finite value",
        ));
    }

    Ok(ParametricVarReport {
        var,
        expected_shortfall,
        portfolio_mean,
        portfolio_vol,
        marginal_var,
        component_var,
        incremental_var,
    })
}

/// Computes Delta-Gamma Cornish-Fisher VaR enforcing **Maillard (2018)** strict quantile
/// monotonicity across all `z in R` (**Err(NonMonotoneExpansion)** when violated).
///
/// `mean`, `std_dev`, `skew`, and `excess_kurtosis` are moments of the portfolio **return**
/// distribution (`skew` is standardized return skewness; `excess_kurtosis` is return kurtosis
/// minus `3.0`). Negative return skewness (`skew < 0`) thickens the left return / right loss
/// tail and therefore increases VaR at confidence `alpha > 0.5`.
///
/// # Errors
/// Returns [`AnalyticsError::NonMonotoneExpansion`] outside the monotone region or
/// [`AnalyticsError::InvalidInput`] on invalid domain inputs.
pub fn cornish_fisher_var(
    mean: f64,
    std_dev: f64,
    skew: f64,
    excess_kurtosis: f64,
    alpha: f64,
) -> Result<f64, AnalyticsError> {
    if !mean.is_finite()
        || !std_dev.is_finite()
        || std_dev <= 0.0
        || !skew.is_finite()
        || !excess_kurtosis.is_finite()
    {
        return Err(AnalyticsError::InvalidInput(
            "Cornish-Fisher requires finite inputs and std_dev > 0.0",
        ));
    }
    let z = norm_inv_cdf(alpha)?;

    let a = skew / 6.0;
    let b = excess_kurtosis / 24.0;
    let c = (skew * skew) / 36.0;

    // For return moments, L = -R flips the sign of odd cumulants at alpha (z_loss = -z_{1-alpha}):
    // z_cf = z - a*(z^2 - 1) + b*(z^3 - 3*z) - c*(2*z^3 - 5*z).
    // Derivative dz_cf/dz = coeff_z2 * z^2 + coeff_z1 * z + coeff_z0 >= 0 across all real z.
    let coeff_z2 = 3.0 * (b - 2.0 * c);
    let coeff_z1 = -2.0 * a;
    let coeff_z0 = 1.0 - 3.0 * b + 5.0 * c;

    if coeff_z2 < 0.0 {
        return Err(AnalyticsError::NonMonotoneExpansion);
    }
    if coeff_z2 == 0.0 {
        if coeff_z1 != 0.0 || coeff_z0 <= 0.0 {
            return Err(AnalyticsError::NonMonotoneExpansion);
        }
    } else {
        let disc = coeff_z1 * coeff_z1 - 4.0 * coeff_z2 * coeff_z0;
        if disc > 0.0 {
            return Err(AnalyticsError::NonMonotoneExpansion);
        }
    }

    let z2 = z * z;
    let z3 = z2 * z;
    let z_cf = z - a * (z2 - 1.0) + b * (z3 - 3.0 * z) - c * (2.0 * z3 - 5.0 * z);
    let var = -mean + z_cf * std_dev;
    if !var.is_finite() {
        return Err(AnalyticsError::NonFiniteResult(
            "Cornish-Fisher VaR is non-finite",
        ));
    }
    Ok(var)
}

#[inline]
pub(crate) fn tail_count(m: usize, alpha: f64) -> usize {
    let tail_exact = (1.0 - alpha) * (m as f64);
    let k = libm::floor(tail_exact + 1.0e-12) as usize;
    k.clamp(1, m)
}

/// Historical Simulation VaR, ES, empirical Component ES, and finite-difference Marginal VaR.
///
/// # Errors
/// Returns [`AnalyticsError::InvalidInput`] on dimension mismatch, invalid `alpha`/`fd_eps`,
/// non-finite inputs, or zero obs, and [`AnalyticsError::NonFiniteResult`] if portfolio losses,
/// tail aggregations, or finite-difference marginals overflow to non-finite values.
pub fn historical_var_es(
    returns_row_major: &[f64],
    t_obs: usize,
    n_assets: usize,
    weights: &[f64],
    alpha: f64,
    fd_eps: f64,
) -> Result<EmpiricalTailReport, AnalyticsError> {
    if t_obs == 0
        || n_assets == 0
        || t_obs.checked_mul(n_assets) != Some(returns_row_major.len())
        || weights.len() != n_assets
    {
        return Err(AnalyticsError::InvalidInput(
            "invalid historical return panel dimensions or weight length",
        ));
    }
    if !alpha.is_finite() || alpha <= 0.0 || alpha >= 1.0 || !fd_eps.is_finite() || fd_eps <= 0.0 {
        return Err(AnalyticsError::InvalidInput(
            "alpha must be in (0, 1) and fd_eps > 0",
        ));
    }
    for &x in returns_row_major.iter().chain(weights.iter()) {
        if !x.is_finite() {
            return Err(AnalyticsError::InvalidInput("non-finite historical input"));
        }
    }

    let k_eff = tail_count(t_obs, alpha);
    let mut losses_with_idx = Vec::with_capacity(t_obs);
    for t in 0..t_obs {
        let row = &returns_row_major[t * n_assets..(t + 1) * n_assets];
        let mut rp = 0.0_f64;
        for (j, &r) in row.iter().enumerate() {
            rp += weights[j] * r;
        }
        if !rp.is_finite() {
            return Err(AnalyticsError::NonFiniteResult(
                "historical portfolio loss overflowed to non-finite value",
            ));
        }
        losses_with_idx.push((-rp, t));
    }

    // O(T) selection around top k_eff losses, sorting only the small tail for determinism.
    losses_with_idx.select_nth_unstable_by(k_eff - 1, |a, b| {
        b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1))
    });
    losses_with_idx[..k_eff].sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let var = losses_with_idx[k_eff - 1].0;
    let mut tail_sum = 0.0_f64;
    let mut empirical_component_es = vec![0.0_f64; n_assets];
    for &(l, t) in &losses_with_idx[..k_eff] {
        tail_sum += l;
        let row = &returns_row_major[t * n_assets..(t + 1) * n_assets];
        for j in 0..n_assets {
            empirical_component_es[j] += (-weights[j] * row[j]) / (k_eff as f64);
        }
    }
    let raw_es = tail_sum / (k_eff as f64);
    let expected_shortfall = if raw_es > var { raw_es } else { var };
    if !var.is_finite()
        || !tail_sum.is_finite()
        || !raw_es.is_finite()
        || !expected_shortfall.is_finite()
        || empirical_component_es.iter().any(|x| !x.is_finite())
    {
        return Err(AnalyticsError::NonFiniteResult(
            "historical VaR/ES calculation produced non-finite value",
        ));
    }

    let mut empirical_marginal_var_fd = vec![0.0_f64; n_assets];
    let mut pert_losses = vec![0.0_f64; t_obs];
    for j in 0..n_assets {
        for (dst, &(base_loss, orig_t)) in pert_losses.iter_mut().zip(losses_with_idx.iter()) {
            let r_tj = returns_row_major[orig_t * n_assets + j];
            *dst = base_loss + fd_eps * (-r_tj);
            if !dst.is_finite() {
                return Err(AnalyticsError::NonFiniteResult(
                    "historical perturbed loss overflowed to non-finite value",
                ));
            }
        }
        let (_, mid, _) = pert_losses.select_nth_unstable_by(k_eff - 1, |a, b| b.total_cmp(a));
        let var_pert = *mid;
        let mv = (var_pert - var) / fd_eps;
        if !var_pert.is_finite() || !mv.is_finite() {
            return Err(AnalyticsError::NonFiniteResult(
                "historical marginal VaR finite difference overflowed to non-finite value",
            ));
        }
        empirical_marginal_var_fd[j] = mv;
    }

    Ok(EmpiricalTailReport {
        var,
        expected_shortfall,
        empirical_component_es,
        empirical_marginal_var_fd,
    })
}

/// Default number of leading observations that seed the EWMA variance in
/// [`filtered_historical_var_es`] (capped at half of the available history).
pub const FHS_DEFAULT_WARMUP_OBS: usize = 20;

/// Smallest EWMA variance used to standardize a return.
const FHS_VARIANCE_FLOOR: f64 = 1.0e-12;

fn mean_square_column(
    returns_row_major: &[f64],
    n_assets: usize,
    col: usize,
    rows: usize,
) -> Result<f64, AnalyticsError> {
    let mut sum = 0.0_f64;
    for t in 0..rows {
        let r = returns_row_major[t * n_assets + col];
        sum += r * r;
    }
    let mean_sq = sum / (rows as f64);
    if !mean_sq.is_finite() {
        return Err(AnalyticsError::NonFiniteResult(
            "FHS initial EWMA variance overflowed to non-finite value",
        ));
    }
    Ok(mean_sq)
}

/// Rescales each return column to its current EWMA volatility and returns the filtered panel of
/// `(t_obs - warmup_obs) * n_assets` row-major values, oldest row first.
///
/// For every column:
///
/// - The variance is seeded with the mean squared return of the first `warmup_obs` rows. Those
///   rows only seed the filter and are **not** part of the output. If that seed is below `1e-12`
///   (for example, a column that did not move during the warm-up), the mean squared return of the
///   whole history is used instead, so that the first ordinary move is not scaled by the floor.
/// - Each remaining return is divided by the volatility forecast made from earlier rows only.
/// - The current volatility includes the latest return.
///
/// Combine it with [`historical_full_reval_var_es`](crate::reval::historical_full_reval_var_es)
/// or use [`filtered_historical_full_reval_var_es`](crate::reval::filtered_historical_full_reval_var_es)
/// for non-linear portfolios.
///
/// # Errors
/// Returns [`AnalyticsError::InvalidInput`] when dimensions mismatch, `decay_lambda` is outside
/// `(0.0, 1.0)`, `warmup_obs` is `0` or leaves no observation, or an input is non-finite, and
/// [`AnalyticsError::NonFiniteResult`] when a variance or a rescaled return overflows.
pub fn filtered_historical_returns(
    returns_row_major: &[f64],
    t_obs: usize,
    n_assets: usize,
    decay_lambda: f64,
    warmup_obs: usize,
) -> Result<Vec<f64>, AnalyticsError> {
    if t_obs < 2 || n_assets == 0 || t_obs.checked_mul(n_assets) != Some(returns_row_major.len()) {
        return Err(AnalyticsError::InvalidInput(
            "FHS requires T >= 2 and matching dimensions",
        ));
    }
    if !decay_lambda.is_finite() || decay_lambda <= 0.0 || decay_lambda >= 1.0 {
        return Err(AnalyticsError::InvalidInput(
            "FHS EWMA decay_lambda must lie in (0.0, 1.0)",
        ));
    }
    if warmup_obs == 0 || warmup_obs >= t_obs {
        return Err(AnalyticsError::InvalidInput(
            "FHS warmup_obs must satisfy 1 <= warmup_obs < t_obs",
        ));
    }
    for &x in returns_row_major {
        if !x.is_finite() {
            return Err(AnalyticsError::InvalidInput("non-finite FHS input"));
        }
    }

    let one_minus_l = 1.0 - decay_lambda;
    let out_rows = t_obs - warmup_obs;
    let mut filtered = vec![0.0_f64; out_rows * n_assets];
    for j in 0..n_assets {
        let mut seed = mean_square_column(returns_row_major, n_assets, j, warmup_obs)?;
        if seed < FHS_VARIANCE_FLOOR {
            seed = mean_square_column(returns_row_major, n_assets, j, t_obs)?;
        }
        let mut variance = seed.max(FHS_VARIANCE_FLOOR);
        for k in 0..out_rows {
            let r = returns_row_major[(warmup_obs + k) * n_assets + j];
            filtered[k * n_assets + j] = r / libm::sqrt(variance);
            variance = (decay_lambda * variance + one_minus_l * (r * r)).max(FHS_VARIANCE_FLOOR);
            if !variance.is_finite() {
                return Err(AnalyticsError::NonFiniteResult(
                    "FHS EWMA variance overflowed to non-finite value",
                ));
            }
        }
        let current_vol = libm::sqrt(variance);
        for k in 0..out_rows {
            let val = filtered[k * n_assets + j] * current_vol;
            if !val.is_finite() {
                return Err(AnalyticsError::NonFiniteResult(
                    "FHS rescaled return overflowed to non-finite value",
                ));
            }
            filtered[k * n_assets + j] = val;
        }
    }
    Ok(filtered)
}

/// Filtered Historical Simulation (FHS): rescales historical standardized innovations by
/// current EWMA volatility ratio before computing Historical Simulation VaR/ES.
///
/// Uses a warm-up of `min(FHS_DEFAULT_WARMUP_OBS, t_obs / 2)` observations; use
/// [`filtered_historical_var_es_with_warmup`] to choose it. See [`filtered_historical_returns`]
/// for the filter.
///
/// # Errors
/// Returns [`AnalyticsError`] when EWMA decay `lambda`, return history, or weights are invalid,
/// or when intermediate volatility/rescaling calculations overflow to non-finite values.
pub fn filtered_historical_var_es(
    returns_row_major: &[f64],
    t_obs: usize,
    n_assets: usize,
    weights: &[f64],
    alpha: f64,
    decay_lambda: f64,
    fd_eps: f64,
) -> Result<EmpiricalTailReport, AnalyticsError> {
    filtered_historical_var_es_with_warmup(
        returns_row_major,
        t_obs,
        n_assets,
        weights,
        alpha,
        decay_lambda,
        FHS_DEFAULT_WARMUP_OBS.min(t_obs / 2),
        fd_eps,
    )
}

/// [`filtered_historical_var_es`] with an explicit warm-up of `warmup_obs` observations.
///
/// The warm-up rows only seed the variance: VaR and ES are computed over the remaining
/// `t_obs - warmup_obs` rows.
///
/// # Errors
/// Same conditions as [`filtered_historical_returns`] and [`historical_var_es`].
#[allow(clippy::too_many_arguments)]
pub fn filtered_historical_var_es_with_warmup(
    returns_row_major: &[f64],
    t_obs: usize,
    n_assets: usize,
    weights: &[f64],
    alpha: f64,
    decay_lambda: f64,
    warmup_obs: usize,
    fd_eps: f64,
) -> Result<EmpiricalTailReport, AnalyticsError> {
    let filtered =
        filtered_historical_returns(returns_row_major, t_obs, n_assets, decay_lambda, warmup_obs)?;
    historical_var_es(
        &filtered,
        t_obs - warmup_obs,
        n_assets,
        weights,
        alpha,
        fd_eps,
    )
}

/// Seeded antithetic Monte Carlo VaR & ES supporting either linear covariance paths or
/// caller-supplied [`FullRevalPricer`] non-linear option revaluation (ADR 0005 §4.2).
///
/// Guarantee: deterministic bit-exact repeatability for a given `seed`.
///
/// # Errors
/// Returns [`AnalyticsError`] when inputs are invalid or Cholesky fails.
pub fn monte_carlo_var_es(
    mean_returns: &[f64],
    cov: &CovarianceMatrix,
    weights: &[f64],
    num_paths: usize,
    alpha: f64,
    seed: u64,
    pricer: Option<&dyn FullRevalPricer>,
) -> Result<EmpiricalTailReport, AnalyticsError> {
    cov.validate_matrix()?;
    let n = cov.dim;
    if num_paths < 2 || mean_returns.len() != n || weights.len() != n {
        return Err(AnalyticsError::InvalidInput(
            "Monte Carlo requires num_paths >= 2 and matching dimension",
        ));
    }
    if !alpha.is_finite() || alpha <= 0.0 || alpha >= 1.0 {
        return Err(AnalyticsError::InvalidInput("alpha must lie in (0, 1)"));
    }
    for &x in mean_returns.iter().chain(weights.iter()) {
        if !x.is_finite() {
            return Err(AnalyticsError::InvalidInput(
                "non-finite mean return or weight in Monte Carlo VaR",
            ));
        }
    }
    let lower = cholesky_lower_unchecked(cov)?;
    let pairs = num_paths / 2;
    let total_paths = pairs * 2;

    let mut rng = Xoshiro256PlusPlus::from_seed(seed);
    let mut z_vec = vec![0.0_f64; n];
    let mut shock_pos = vec![0.0_f64; n];
    let mut shock_neg = vec![0.0_f64; n];
    let mut losses = Vec::with_capacity(total_paths);
    let mut path_returns = if pricer.is_none() {
        vec![0.0_f64; total_paths * n]
    } else {
        Vec::new()
    };

    for p in 0..pairs {
        let mut i = 0_usize;
        while i < n {
            let (z0, z1) = rng.next_normal_pair()?;
            z_vec[i] = z0;
            if i + 1 < n {
                z_vec[i + 1] = z1;
            }
            i += 2;
        }

        for row in 0..n {
            let mut lx = 0.0_f64;
            for col in 0..=row {
                lx += lower[row * n + col] * z_vec[col];
            }
            shock_pos[row] = mean_returns[row] + lx;
            shock_neg[row] = mean_returns[row] - lx;
        }

        let (loss_pos, loss_neg) = if let Some(callback) = pricer {
            (
                callback.scenario_loss(&shock_pos)?,
                callback.scenario_loss(&shock_neg)?,
            )
        } else {
            let mut lp = 0.0_f64;
            let mut ln = 0.0_f64;
            let off_a = (2 * p) * n;
            let off_b = (2 * p + 1) * n;
            for j in 0..n {
                path_returns[off_a + j] = shock_pos[j];
                path_returns[off_b + j] = shock_neg[j];
                lp -= weights[j] * shock_pos[j];
                ln -= weights[j] * shock_neg[j];
            }
            (lp, ln)
        };
        if !loss_pos.is_finite() || !loss_neg.is_finite() {
            return Err(AnalyticsError::NonFiniteResult(
                "Monte Carlo scenario loss became non-finite",
            ));
        }
        losses.push((loss_pos, 2 * p));
        losses.push((loss_neg, 2 * p + 1));
    }

    let k_eff = tail_count(total_paths, alpha);
    // O(M) selection around top k_eff losses, sorting only the tail slice for bit-exact determinism.
    losses.select_nth_unstable_by(k_eff - 1, |a, b| {
        b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1))
    });
    losses[..k_eff].sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let var = losses[k_eff - 1].0;
    let mut tail_sum = 0.0_f64;
    let mut empirical_component_es = if pricer.is_none() {
        vec![0.0_f64; n]
    } else {
        Vec::new()
    };
    for &(l, idx) in &losses[..k_eff] {
        tail_sum += l;
        if pricer.is_none() {
            let r_row = &path_returns[idx * n..(idx + 1) * n];
            for j in 0..n {
                empirical_component_es[j] += (-weights[j] * r_row[j]) / (k_eff as f64);
            }
        }
    }
    let raw_es = tail_sum / (k_eff as f64);
    let expected_shortfall = if raw_es > var { raw_es } else { var };
    let empirical_marginal_var_fd: Vec<f64> = Vec::new();
    if !var.is_finite()
        || !tail_sum.is_finite()
        || !raw_es.is_finite()
        || !expected_shortfall.is_finite()
        || empirical_component_es.iter().any(|x| !x.is_finite())
        || empirical_marginal_var_fd.iter().any(|x| !x.is_finite())
    {
        return Err(AnalyticsError::NonFiniteResult(
            "Monte Carlo VaR/ES became non-finite",
        ));
    }

    Ok(EmpiricalTailReport {
        var,
        expected_shortfall,
        empirical_component_es,
        empirical_marginal_var_fd,
    })
}
