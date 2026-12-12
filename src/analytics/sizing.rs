//! Portfolio sizing and risk budgeting: Fractional Kelly, Volatility Targeting, and
//! Equal Risk Contribution (Risk Parity) (ADR 0005 §4.4).

use crate::analytics::AnalyticsError;
use crate::analytics::cov::CovarianceMatrix;

/// Computes fractional Kelly optimal weights `w = fraction * Sigma^-1 * mu` via
/// deterministic Gaussian elimination with partial pivoting.
///
/// # Errors
/// Returns [`AnalyticsError`] when the covariance matrix is invalid or singular,
/// dimensions/fraction are invalid, or any resulting weight is non-finite.
pub fn kelly_weights(
    expected_returns: &[f64],
    cov: &CovarianceMatrix,
    fraction: f64,
) -> Result<Vec<f64>, AnalyticsError> {
    cov.validate_matrix()?;
    let n = cov.dim;
    if expected_returns.len() != n || !fraction.is_finite() || fraction <= 0.0 {
        return Err(AnalyticsError::InvalidInput(
            "Kelly sizing requires matching dimension and positive fraction",
        ));
    }
    let mut aug = vec![0.0_f64; n * (n + 1)];
    for i in 0..n {
        if !expected_returns[i].is_finite() {
            return Err(AnalyticsError::InvalidInput("non-finite expected return"));
        }
        for j in 0..n {
            aug[i * (n + 1) + j] = cov.get(i, j);
        }
        aug[i * (n + 1) + n] = expected_returns[i];
    }

    for col in 0..n {
        let mut pivot_row = col;
        let mut max_val = aug[col * (n + 1) + col].abs();
        for row in (col + 1)..n {
            let v = aug[row * (n + 1) + col].abs();
            if v > max_val {
                max_val = v;
                pivot_row = row;
            }
        }
        if !max_val.is_finite() {
            return Err(AnalyticsError::NonFiniteResult(
                "non-finite pivot in Kelly solver",
            ));
        }
        if max_val <= 1.0e-14 {
            return Err(AnalyticsError::NotPositiveDefinite(
                "covariance matrix is singular in Kelly solver",
            ));
        }
        if pivot_row != col {
            for k in col..=n {
                aug.swap(col * (n + 1) + k, pivot_row * (n + 1) + k);
            }
        }
        let piv = aug[col * (n + 1) + col];
        for row in (col + 1)..n {
            let factor = aug[row * (n + 1) + col] / piv;
            for k in col..=n {
                let top = aug[col * (n + 1) + k];
                aug[row * (n + 1) + k] -= factor * top;
            }
        }
    }

    let mut sol = vec![0.0_f64; n];
    for i in (0..n).rev() {
        let mut rhs = aug[i * (n + 1) + n];
        for j in (i + 1)..n {
            rhs -= aug[i * (n + 1) + j] * sol[j];
        }
        let w = (rhs / aug[i * (n + 1) + i]) * fraction;
        if !w.is_finite() {
            return Err(AnalyticsError::NonFiniteResult(
                "Kelly weights contain non-finite value",
            ));
        }
        sol[i] = w;
    }
    Ok(sol)
}

/// Computes leverage scaling multiplier `target_vol / realized_vol` capped at `max_scale`.
///
/// # Errors
/// Returns [`AnalyticsError::InvalidInput`] on non-positive inputs.
pub fn volatility_target_scale(
    realized_vol: f64,
    target_vol: f64,
    max_scale: f64,
) -> Result<f64, AnalyticsError> {
    if !realized_vol.is_finite()
        || !target_vol.is_finite()
        || !max_scale.is_finite()
        || realized_vol <= 0.0
        || target_vol <= 0.0
        || max_scale <= 0.0
    {
        return Err(AnalyticsError::InvalidInput(
            "volatility target scaling requires strictly positive finite inputs",
        ));
    }
    let raw = target_vol / realized_vol;
    Ok(if raw < max_scale { raw } else { max_scale })
}

/// Solves for Equal Risk Contribution (Risk Parity) simplex weights `sum(w_i) = 1.0`,
/// `w_i > 0`, where marginal risk contributions `RC_i = w_i * (Sigma * w)_i / sigma_p`
/// match within `tol` using deterministic Spinu (2013) Newton coordinate updates.
///
/// The covariance matrix `cov` must be symmetric positive semidefinite with strictly
/// positive diagonal variances. Positive definite inputs guarantee unique convergence;
/// indefinite matrices (including impossible pairwise correlations `|r_ij| > 1` or
/// negative-eigenvalue correlation structures) return
/// [`AnalyticsError::NotPositiveDefinite`], while degenerate positive semidefinite
/// inputs such as `[[1, -1], [-1, 1]]` that admit no strictly positive equal-risk
/// solution return [`AnalyticsError::ConvergenceFailed`].
///
/// # Errors
/// Returns [`AnalyticsError::InvalidInput`] on invalid parameters or storage,
/// [`AnalyticsError::NotPositiveDefinite`] on non-positive variances or indefinite
/// covariance structure, [`AnalyticsError::ConvergenceFailed`] if the solver fails to
/// converge within `max_iters`, or [`AnalyticsError::NonFiniteResult`] on numerical
/// overflow.
pub fn risk_parity_weights(
    cov: &CovarianceMatrix,
    max_iters: usize,
    tol: f64,
) -> Result<Vec<f64>, AnalyticsError> {
    cov.validate_matrix()?;
    let n = cov.dim;
    if max_iters == 0 || !tol.is_finite() || tol <= 0.0 {
        return Err(AnalyticsError::InvalidInput(
            "invalid risk parity parameters",
        ));
    }
    let mut s = vec![0.0_f64; n];
    let mut s_min = f64::INFINITY;
    for (i, si_slot) in s.iter_mut().enumerate() {
        let var_i = cov.get(i, i);
        if var_i <= 0.0 {
            return Err(AnalyticsError::NotPositiveDefinite(
                "risk parity requires strictly positive asset variances",
            ));
        }
        let s_i = libm::sqrt(var_i);
        if !s_i.is_finite() || s_i <= 0.0 {
            return Err(AnalyticsError::NotPositiveDefinite(
                "risk parity requires strictly positive finite asset standard deviations",
            ));
        }
        if s_i < s_min {
            s_min = s_i;
        }
        *si_slot = s_i;
    }

    // Precondition Sigma = D * R * D into correlation coordinates z = D * y so
    // z_i * (R * z)_i = y_i * (Sigma * y)_i = 1 / N with O(1) entries.
    const CORR_BOUND_TOL: f64 = 1.0e-12;
    const PSD_JITTER: f64 = 1.0e-12;
    let mut corr = vec![0.0_f64; n * n];
    for i in 0..n {
        corr[i * n + i] = 1.0;
        for j in (i + 1)..n {
            let r_ij = (cov.data[i * n + j] / s[i]) / s[j];
            let r_ji = (cov.data[j * n + i] / s[i]) / s[j];
            if !r_ij.is_finite() || !r_ji.is_finite() {
                return Err(AnalyticsError::NotPositiveDefinite(
                    "correlation entry exceeds [-1, 1] bounds",
                ));
            }
            if (r_ij - r_ji).abs() > CORR_BOUND_TOL {
                return Err(AnalyticsError::InvalidInput(
                    "covariance matrix must be symmetric",
                ));
            }
            let mut r = 0.5 * (r_ij + r_ji);
            if !r.is_finite() || r.abs() > 1.0 + CORR_BOUND_TOL {
                return Err(AnalyticsError::NotPositiveDefinite(
                    "correlation entry exceeds [-1, 1] bounds",
                ));
            }
            if r.abs() > 1.0 {
                r = r.clamp(-1.0, 1.0);
            }
            corr[i * n + j] = r;
            corr[j * n + i] = r;
        }
    }

    // For n == 2, |r_01| <= 1 already guarantees PSD. For n >= 3, check PSD on
    // R + 1e-12 * I via lower-triangular Cholesky so valid singular PSD and
    // high-correlation PD matrices pass while indefinite matrices fail.
    if n >= 3 {
        let mut l = vec![0.0_f64; n * n];
        for i in 0..n {
            let mut row_norm_sq = 0.0_f64;
            for j in 0..i {
                let mut sum = 0.0_f64;
                for k in 0..j {
                    sum += l[i * n + k] * l[j * n + k];
                }
                let l_ij = (corr[i * n + j] - sum) / l[j * n + j];
                l[i * n + j] = l_ij;
                row_norm_sq += l_ij * l_ij;
            }
            let diag = (1.0 + PSD_JITTER) - row_norm_sq;
            if !diag.is_finite() || diag <= 0.0 {
                return Err(AnalyticsError::NotPositiveDefinite(
                    "covariance matrix is not positive semidefinite",
                ));
            }
            l[i * n + i] = libm::sqrt(diag);
        }
    }

    // Solve z_i * (R z)_i = 1 / N in R_+^N via coordinate quadratic step in correlation space.
    let target = 1.0 / (n as f64);
    let mut z = vec![1.0 / libm::sqrt(n as f64); n];
    let mut converged = false;

    for _ in 0..max_iters {
        for i in 0..n {
            let mut off = 0.0_f64;
            for (j, &zj) in z.iter().enumerate() {
                if j != i {
                    off += corr[i * n + j] * zj;
                }
            }
            // Solve z_i^2 + off * z_i - target = 0 (positive root).
            let disc = off * off + 4.0 * target;
            if !disc.is_finite() || disc <= 0.0 {
                return Err(AnalyticsError::NotPositiveDefinite(
                    "invalid discriminant in risk parity update",
                ));
            }
            let sqrt_disc = libm::sqrt(disc);
            let z_new = if off >= 0.0 {
                (2.0 * target) / (off + sqrt_disc)
            } else {
                (-off + sqrt_disc) / 2.0
            };
            if !z_new.is_finite() || z_new <= 0.0 {
                return Err(AnalyticsError::NonFiniteResult(
                    "non-finite iterate in risk parity solver",
                ));
            }
            z[i] = z_new;
        }

        let mut max_err = 0.0_f64;
        for (i, &zi) in z.iter().enumerate() {
            let mut rz_i = 0.0_f64;
            for (j, &zj) in z.iter().enumerate() {
                rz_i += corr[i * n + j] * zj;
            }
            let rc_i = zi * rz_i;
            if !rc_i.is_finite() {
                return Err(AnalyticsError::NonFiniteResult(
                    "non-finite risk contribution in risk parity solver",
                ));
            }
            let err = (rc_i - target).abs();
            if err > max_err {
                max_err = err;
            }
        }
        if max_err <= tol {
            converged = true;
            break;
        }
    }
    if !converged {
        return Err(AnalyticsError::ConvergenceFailed(
            "risk parity coordinate solver exceeded max_iters",
        ));
    }

    let mut w = vec![0.0_f64; n];
    let mut sum_w = 0.0_f64;
    for ((wi_slot, &zi), &si) in w.iter_mut().zip(z.iter()).zip(s.iter()) {
        let wi = zi * (s_min / si);
        if !wi.is_finite() {
            return Err(AnalyticsError::NonFiniteResult(
                "non-finite risk parity weight",
            ));
        }
        *wi_slot = wi;
        sum_w += wi;
    }
    if sum_w <= 0.0 || !sum_w.is_finite() {
        return Err(AnalyticsError::NonFiniteResult(
            "degenerate risk parity weight sum",
        ));
    }
    for val in &mut w {
        *val /= sum_w;
        if !val.is_finite() {
            return Err(AnalyticsError::NonFiniteResult(
                "non-finite risk parity weight",
            ));
        }
    }
    Ok(w)
}
