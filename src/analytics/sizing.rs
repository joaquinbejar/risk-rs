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
/// # Errors
/// Returns [`AnalyticsError::ConvergenceFailed`] or [`AnalyticsError::NotPositiveDefinite`].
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
    for i in 0..n {
        if cov.get(i, i) <= 0.0 {
            return Err(AnalyticsError::NotPositiveDefinite(
                "risk parity requires strictly positive asset variances",
            ));
        }
    }

    // Solve y_i * (Sigma y)_i = 1 / N in R_+^N via coordinate quadratic step, then normalize!
    let target = 1.0 / (n as f64);
    let mut y = vec![1.0 / libm::sqrt(n as f64); n];
    let mut converged = false;

    for _ in 0..max_iters {
        for i in 0..n {
            let a_ii = cov.get(i, i);
            let mut off = 0.0_f64;
            for (j, &yj) in y.iter().enumerate() {
                if j != i {
                    off += cov.get(i, j) * yj;
                }
            }
            // Solve a_ii * y_i^2 + off * y_i - target = 0 (positive root)
            let disc = off * off + 4.0 * a_ii * target;
            if disc <= 0.0 {
                return Err(AnalyticsError::NotPositiveDefinite(
                    "negative discriminant in risk parity update",
                ));
            }
            y[i] = (-off + libm::sqrt(disc)) / (2.0 * a_ii);
        }

        let sy = cov.mat_vec_mul(&y)?;
        let mut max_err = 0.0_f64;
        for i in 0..n {
            let rc_i = y[i] * sy[i];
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

    let sum_y: f64 = y.iter().sum();
    if sum_y <= 0.0 || !sum_y.is_finite() {
        return Err(AnalyticsError::NonFiniteResult(
            "degenerate risk parity weight sum",
        ));
    }
    for val in &mut y {
        *val /= sum_y;
        if !val.is_finite() {
            return Err(AnalyticsError::NonFiniteResult(
                "non-finite risk parity weight",
            ));
        }
    }
    Ok(y)
}
