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
/// match within `tol` using a deterministic damped Spinu (2013) log-barrier Newton solver
/// in correlation space.
///
/// The solver minimizes `f(z) = 0.5 * z^T * R * z - (1 / N) * sum_i ln(z_i)` over
/// `z > 0` in preconditioned correlation coordinates `R = D^-1 * Sigma * D^-1`, using
/// scale-free relative Newton steps `u_i = dz_i / z_i` with Armijo backtracking line
/// search, achieving superlinear/quadratic convergence (typically 10–30 iterations even
/// on ill-conditioned positive definite books).
///
/// The covariance matrix `cov` must be symmetric positive semidefinite with strictly
/// positive diagonal variances. Positive definite inputs guarantee unique convergence;
/// indefinite matrices (including impossible pairwise correlations `|r_ij| > 1` or
/// negative-eigenvalue correlation structures) return
/// [`AnalyticsError::NotPositiveDefinite`], while degenerate positive semidefinite
/// inputs such as `[[1, -1], [-1, 1]]` that admit no strictly positive equal-risk
/// solution fail early with [`AnalyticsError::ConvergenceFailed`].
///
/// # Errors
/// Returns [`AnalyticsError::InvalidInput`] on invalid parameters or storage,
/// [`AnalyticsError::NotPositiveDefinite`] on non-positive variances or indefinite
/// covariance structure, [`AnalyticsError::ConvergenceFailed`] if the solver fails to
/// converge within `max_iters` or detects a degenerate PSD covariance with no strictly
/// positive equal-risk solution, or [`AnalyticsError::NonFiniteResult`] on numerical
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
    let mut l = vec![0.0_f64; n * n];
    if n >= 3 {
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

    // Solve z_i * (R z)_i = 1 / N in R_+^N via damped Spinu (2013) log-barrier Newton.
    let target = 1.0 / (n as f64);
    let mut z = vec![1.0 / libm::sqrt(n as f64); n];
    let mut rz = vec![0.0_f64; n];
    let mut rc = vec![0.0_f64; n];
    let mut rhs = vec![0.0_f64; n];
    let mut m = vec![0.0_f64; n * n];
    let mut u = vec![0.0_f64; n];
    let mut z_cand = vec![0.0_f64; n];
    let mut rz_cand = vec![0.0_f64; n];
    let mut rc_cand = vec![0.0_f64; n];

    let (mut f_curr, mut max_err) = eval_barrier_state(n, &corr, &z, target, &mut rz, &mut rc)?;
    let mut converged = max_err <= tol;

    for _ in 0..max_iters {
        if converged {
            break;
        }

        // Guard against unbounded norm growth along a non-negative null vector on
        // degenerate PSD matrices where f(z) -> -infinity.
        let mut z_norm_sq = 0.0_f64;
        for &zi in &z {
            z_norm_sq += zi * zi;
        }
        if !z_norm_sq.is_finite() || z_norm_sq > 1.0e24 {
            return Err(AnalyticsError::ConvergenceFailed(
                "risk parity degenerate PSD covariance admits no strictly positive equal-risk solution",
            ));
        }

        // Scale-free relative system M u = target - rc, where
        // M = D_z R D_z + diag(rc) is the Jacobian of z * (R z) - target w.r.t. u = dz / z.
        for i in 0..n {
            rhs[i] = target - rc[i];
            for j in 0..i {
                let val = z[i] * corr[i * n + j] * z[j];
                m[i * n + j] = val;
                m[j * n + i] = val;
            }
            m[i * n + i] = rc[i] + z[i] * z[i];
        }

        let mut used_barrier_hessian = false;
        let mut solved = cholesky_solve_spd(n, &m, &rhs, &mut l, &mut u);
        let mut grad_dot_u = if solved { -dot_slice(&rhs, &u) } else { 0.0 };

        // If M is non-PD (e.g., negative rc_i or singular R z == 0) or fails to give a
        // strict descent direction for f(z), fall back to the strictly PD log-barrier
        // Hessian H_B = D_z R D_z + target * I (with PSD_JITTER * D_z^2 if needed).
        if !solved || !grad_dot_u.is_finite() || grad_dot_u >= 0.0 {
            used_barrier_hessian = true;
            for i in 0..n {
                m[i * n + i] = target + z[i] * z[i];
            }
            solved = cholesky_solve_spd(n, &m, &rhs, &mut l, &mut u);
            if !solved {
                for i in 0..n {
                    m[i * n + i] = target + (1.0 + PSD_JITTER) * z[i] * z[i];
                }
                solved = cholesky_solve_spd(n, &m, &rhs, &mut l, &mut u);
            }
            if !solved {
                return Err(AnalyticsError::ConvergenceFailed(
                    "risk parity Newton system is not positive definite",
                ));
            }
            grad_dot_u = -dot_slice(&rhs, &u);
            if !grad_dot_u.is_finite() || grad_dot_u >= 0.0 {
                return Err(AnalyticsError::ConvergenceFailed(
                    "risk parity Newton direction is not a descent direction",
                ));
            }
        }

        // Detect degenerate PSD matrices with a non-negative null direction dz >= 0
        // (R * dz ~ 0) along which f(z + alpha * dz) -> -infinity as alpha -> +infinity.
        if is_degenerate_null_direction(n, &corr, &z, &rz, &u, z_norm_sq, &mut z_cand, &mut rz_cand)
        {
            return Err(AnalyticsError::ConvergenceFailed(
                "risk parity degenerate PSD covariance admits no strictly positive equal-risk solution",
            ));
        }

        let mut accepted = backtrack_line_search(
            n,
            &corr,
            target,
            tol,
            &z,
            &u,
            f_curr,
            max_err,
            grad_dot_u,
            &mut z_cand,
            &mut rz_cand,
            &mut rc_cand,
        );

        // If the Jacobian step stalled due to ill-conditioning, retry once with H_B.
        if accepted.is_none() && !used_barrier_hessian {
            for i in 0..n {
                m[i * n + i] = target + z[i] * z[i];
            }
            let hb_solved = cholesky_solve_spd(n, &m, &rhs, &mut l, &mut u) || {
                for i in 0..n {
                    m[i * n + i] = target + (1.0 + PSD_JITTER) * z[i] * z[i];
                }
                cholesky_solve_spd(n, &m, &rhs, &mut l, &mut u)
            };
            if hb_solved {
                grad_dot_u = -dot_slice(&rhs, &u);
                if grad_dot_u.is_finite() && grad_dot_u < 0.0 {
                    if is_degenerate_null_direction(
                        n,
                        &corr,
                        &z,
                        &rz,
                        &u,
                        z_norm_sq,
                        &mut z_cand,
                        &mut rz_cand,
                    ) {
                        return Err(AnalyticsError::ConvergenceFailed(
                            "risk parity degenerate PSD covariance admits no strictly positive equal-risk solution",
                        ));
                    }
                    accepted = backtrack_line_search(
                        n,
                        &corr,
                        target,
                        tol,
                        &z,
                        &u,
                        f_curr,
                        max_err,
                        grad_dot_u,
                        &mut z_cand,
                        &mut rz_cand,
                        &mut rc_cand,
                    );
                }
            }
        }

        let Some((f_next, max_err_next)) = accepted else {
            return Err(AnalyticsError::ConvergenceFailed(
                "risk parity Newton line search failed to make progress",
            ));
        };

        z.copy_from_slice(&z_cand);
        rz.copy_from_slice(&rz_cand);
        rc.copy_from_slice(&rc_cand);
        f_curr = f_next;
        max_err = max_err_next;

        if max_err <= tol {
            converged = true;
            break;
        }
    }
    if !converged {
        return Err(AnalyticsError::ConvergenceFailed(
            "risk parity Newton solver exceeded max_iters",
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

#[inline]
fn dot_slice(a: &[f64], b: &[f64]) -> f64 {
    let mut acc = 0.0_f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        acc += x * y;
    }
    acc
}

fn eval_barrier_state(
    n: usize,
    corr: &[f64],
    z: &[f64],
    target: f64,
    rz: &mut [f64],
    rc: &mut [f64],
) -> Result<(f64, f64), AnalyticsError> {
    let mut quad = 0.0_f64;
    let mut log_sum = 0.0_f64;
    let mut max_err = 0.0_f64;
    for i in 0..n {
        let mut rz_i = 0.0_f64;
        let row = &corr[i * n..(i + 1) * n];
        for (&r_ij, &zj) in row.iter().zip(z.iter()) {
            rz_i += r_ij * zj;
        }
        let zi = z[i];
        let rc_i = zi * rz_i;
        let ln_z = libm::log(zi);
        if !rz_i.is_finite() || !rc_i.is_finite() || !ln_z.is_finite() {
            return Err(AnalyticsError::NonFiniteResult(
                "non-finite risk contribution in risk parity solver",
            ));
        }
        rz[i] = rz_i;
        rc[i] = rc_i;
        quad += rc_i;
        log_sum += ln_z;
        let err = (rc_i - target).abs();
        if err > max_err {
            max_err = err;
        }
    }
    let f_val = 0.5 * quad - target * log_sum;
    if !f_val.is_finite() {
        return Err(AnalyticsError::NonFiniteResult(
            "non-finite barrier objective in risk parity solver",
        ));
    }
    Ok((f_val, max_err))
}

fn cholesky_solve_spd(n: usize, mat: &[f64], rhs: &[f64], l: &mut [f64], sol: &mut [f64]) -> bool {
    for i in 0..n {
        let mut row_norm_sq = 0.0_f64;
        for j in 0..i {
            let mut sum = 0.0_f64;
            for k in 0..j {
                sum += l[i * n + k] * l[j * n + k];
            }
            let l_ij = (mat[i * n + j] - sum) / l[j * n + j];
            if !l_ij.is_finite() {
                return false;
            }
            l[i * n + j] = l_ij;
            row_norm_sq += l_ij * l_ij;
        }
        let diag = mat[i * n + i] - row_norm_sq;
        if !diag.is_finite() || diag <= 0.0 {
            return false;
        }
        l[i * n + i] = libm::sqrt(diag);
    }

    for i in 0..n {
        let mut sum = rhs[i];
        for j in 0..i {
            sum -= l[i * n + j] * sol[j];
        }
        let val = sum / l[i * n + i];
        if !val.is_finite() {
            return false;
        }
        sol[i] = val;
    }

    for i in (0..n).rev() {
        let mut sum = sol[i];
        for j in (i + 1)..n {
            sum -= l[j * n + i] * sol[j];
        }
        let val = sum / l[i * n + i];
        if !val.is_finite() {
            return false;
        }
        sol[i] = val;
    }

    true
}

#[allow(clippy::too_many_arguments)]
fn is_degenerate_null_direction(
    n: usize,
    corr: &[f64],
    z: &[f64],
    rz: &[f64],
    u: &[f64],
    z_norm_sq: f64,
    dz_buf: &mut [f64],
    r_dz_buf: &mut [f64],
) -> bool {
    let mut u_max = 0.0_f64;
    for &ui in u {
        if ui < 0.0 {
            return false;
        }
        if ui > u_max {
            u_max = ui;
        }
    }
    if u_max <= 0.0 {
        return false;
    }

    let mut dz_norm_sq = 0.0_f64;
    for i in 0..n {
        let dzi = z[i] * u[i];
        if !dzi.is_finite() {
            return false;
        }
        dz_buf[i] = dzi;
        dz_norm_sq += dzi * dzi;
    }
    if dz_norm_sq <= 0.0 || !dz_norm_sq.is_finite() {
        return false;
    }

    let mut q_dz = 0.0_f64;
    let mut rz_dot_dz = 0.0_f64;
    for i in 0..n {
        let row = &corr[i * n..(i + 1) * n];
        let mut r_dz_i = 0.0_f64;
        for (&r_ij, &dzj) in row.iter().zip(dz_buf.iter()) {
            r_dz_i += r_ij * dzj;
        }
        r_dz_buf[i] = r_dz_i;
        q_dz += dz_buf[i] * r_dz_i;
        rz_dot_dz += rz[i] * dz_buf[i];
    }

    let scale = libm::sqrt(z_norm_sq * dz_norm_sq);
    q_dz.is_finite()
        && rz_dot_dz.is_finite()
        && q_dz <= 1.0e-14 * dz_norm_sq
        && rz_dot_dz <= 1.0e-13 * scale
}

#[allow(clippy::too_many_arguments)]
fn backtrack_line_search(
    n: usize,
    corr: &[f64],
    target: f64,
    tol: f64,
    z: &[f64],
    u: &[f64],
    f_curr: f64,
    max_err: f64,
    grad_dot_u: f64,
    z_cand: &mut [f64],
    rz_cand: &mut [f64],
    rc_cand: &mut [f64],
) -> Option<(f64, f64)> {
    let mut alpha = 1.0_f64;
    let mut u_abs_max = 0.0_f64;
    for &ui in u {
        let abs_ui = ui.abs();
        if abs_ui > u_abs_max {
            u_abs_max = abs_ui;
        }
        if ui < 0.0 {
            let lim = -1.0 / ui;
            if 0.99 * lim < alpha {
                alpha = 0.99 * lim;
            }
        }
    }

    for _ in 0..80 {
        let mut valid_pos = true;
        for i in 0..n {
            let zi_next = z[i] * (1.0 + alpha * u[i]);
            if !zi_next.is_finite() || zi_next <= 0.0 {
                valid_pos = false;
                break;
            }
            z_cand[i] = zi_next;
        }
        if valid_pos
            && let Ok((f_cand, max_err_cand)) =
                eval_barrier_state(n, corr, z_cand, target, rz_cand, rc_cand)
        {
            let near_f_tol = f_curr + 1.0e-12 * (f_curr.abs() + 1.0);
            if f_cand <= f_curr + 1.0e-4 * alpha * grad_dot_u
                || ((max_err_cand <= tol || max_err_cand < 0.5 * max_err) && f_cand <= near_f_tol)
            {
                return Some((f_cand, max_err_cand));
            }
        }
        if alpha * u_abs_max < 1.0e-16 {
            break;
        }
        alpha *= 0.5;
    }

    None
}
