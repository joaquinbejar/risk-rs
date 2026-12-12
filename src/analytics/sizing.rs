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
/// `w_i > 0`, where relative marginal risk contributions
/// `RC_i / (w^T Sigma w) = w_i * (Sigma * w)_i / (w^T Sigma w)` match `1 / N` within `tol`
/// in preconditioned correlation coordinates `R = D^-1 * Sigma * D^-1`.
///
/// The solver first runs cheap `O(n^2)` cyclical coordinate descent (CCD) sweeps while the
/// scale-invariant relative risk-contribution error makes rapid progress, so well-conditioned
/// large portfolios solve without per-iteration `O(n^3)` Cholesky factorizations. If CCD does
/// not converge or stalls, it switches to damped Spinu (2013) log-barrier Newton minimizing
/// the strictly convex objective `f(z) = 0.5 * z^T * R * z - (1 / N) * sum_i ln(z_i)` in
/// log-step coordinates `u = dz / z`: primary exact Jacobian `M = D_z * R * D_z + diag(rc)`
/// falling back to the strictly SPD log-barrier Hessian `H_B = D_z * R * D_z + (1 / N) * I`
/// (with adaptive diagonal ridge sweep if Cholesky fails numerically), backtracking line search,
/// and stagnation exit.
///
/// The covariance matrix `cov` must be symmetric (within [`CovarianceMatrix`] `1e-10` relative
/// tolerance) positive semidefinite with strictly positive diagonal variances. Well-conditioned
/// positive definite inputs converge reliably; positive definite inputs near the singular
/// boundary (`lambda_min` below ~`1e-8`) may hit `f64` cancellation limits and fail fast with
/// [`AnalyticsError::ConvergenceFailed`] rather than exhausting `max_iters`. Indefinite matrices
/// (including impossible pairwise correlations `|r_ij| > 1` or negative-eigenvalue correlation
/// structures) return [`AnalyticsError::NotPositiveDefinite`], while degenerate positive
/// semidefinite inputs such as `[[1, -1], [-1, 1]]` that admit no strictly positive equal-risk
/// solution fail early with [`AnalyticsError::ConvergenceFailed`].
///
/// # Errors
/// Returns [`AnalyticsError::InvalidInput`] on invalid parameters or storage,
/// [`AnalyticsError::NotPositiveDefinite`] on non-positive variances or indefinite
/// covariance structure, [`AnalyticsError::ConvergenceFailed`] if the solver stalls, fails
/// line search, exceeds `max_iters`, or detects a numerically singular covariance with no strictly
/// positive equal-risk solution, or [`AnalyticsError::NonFiniteResult`] on numerical overflow.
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
    if n == 1 {
        let var_0 = cov.data[0];
        if var_0 <= 0.0 {
            return Err(AnalyticsError::NotPositiveDefinite(
                "risk parity requires strictly positive asset variances",
            ));
        }
        let s_0 = libm::sqrt(var_0);
        if !s_0.is_finite() || s_0 <= 0.0 {
            return Err(AnalyticsError::NotPositiveDefinite(
                "risk parity requires strictly positive finite asset standard deviations",
            ));
        }
        return Ok(vec![1.0]);
    }
    const SMALL_N_STACK_CAP: usize = 12;
    const SMALL_N_SCRATCH_LEN: usize =
        2 * SMALL_N_STACK_CAP * SMALL_N_STACK_CAP + 3 * SMALL_N_STACK_CAP;
    let scratch_len = 2 * n * n + 3 * n;
    let mut stack_scratch = [0.0_f64; SMALL_N_SCRATCH_LEN];
    let mut heap_scratch = if n <= SMALL_N_STACK_CAP {
        Vec::new()
    } else {
        vec![0.0_f64; scratch_len]
    };
    let scratch = if n <= SMALL_N_STACK_CAP {
        &mut stack_scratch[..scratch_len]
    } else {
        &mut heap_scratch[..]
    };

    let (s, rest) = scratch.split_at_mut(n);
    let (z, rest) = rest.split_at_mut(n);
    let (rz, rest) = rest.split_at_mut(n);
    let (corr, l_slice) = rest.split_at_mut(n * n);

    let mut s_min = f64::INFINITY;
    for (i, si_slot) in s.iter_mut().enumerate() {
        let var_i = cov.data[i * n + i];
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
    // Symmetry is validated by `cov.validate_matrix()` (1e-10 relative tolerance);
    // symmetrize off-diagonals cleanly for transpose invariance.
    const CORR_BOUND_TOL: f64 = 1.0e-12;
    const PSD_JITTER: f64 = 1.0e-12;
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
            let mut r = 0.5 * r_ij + 0.5 * r_ji;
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

    if n == 2 {
        let r = corr[1];
        if 1.0 + r <= 0.0 {
            return Err(AnalyticsError::ConvergenceFailed(
                "risk parity numerically singular covariance admits no strictly positive equal-risk solution",
            ));
        }
        // Closed form for any 2x2 PD covariance: w_i proportional to 1 / sigma_i.
        // Scale by s_min to avoid underflow/overflow across extreme variance scales.
        let w0 = s_min / s[0];
        let w1 = s_min / s[1];
        let sum_w = w0 + w1;
        if !sum_w.is_finite() || sum_w <= 0.0 {
            return Err(AnalyticsError::NonFiniteResult(
                "degenerate risk parity weight sum",
            ));
        }
        return Ok(vec![w0 / sum_w, w1 / sum_w]);
    }

    // For n >= 3, check PSD on R + 1e-12 * I via lower-triangular Cholesky so valid singular PSD and
    // high-correlation PD matrices pass while indefinite matrices fail.
    for i in 0..n {
        let (prev_rows, tail_rows) = l_slice.split_at_mut(i * n);
        let row_i = &mut tail_rows[..n];
        let corr_row = &corr[i * n..(i + 1) * n];
        let mut row_norm_sq = 0.0_f64;
        for j in 0..i {
            let sum = dot_slice(&row_i[..j], &prev_rows[j * n..j * n + j]);
            let l_ij = (corr_row[j] - sum) / prev_rows[j * n + j];
            row_i[j] = l_ij;
            row_norm_sq += l_ij * l_ij;
        }
        let diag = (1.0 + PSD_JITTER) - row_norm_sq;
        if !diag.is_finite() || diag <= 0.0 {
            return Err(AnalyticsError::NotPositiveDefinite(
                "covariance matrix is not positive semidefinite",
            ));
        }
        row_i[i] = libm::sqrt(diag);
    }

    // Phase 1: cheap O(n^2)-per-sweep cyclical coordinate descent (CCD) in correlation space.
    let target = 1.0 / (n as f64);
    let z_init = 1.0 / libm::sqrt(n as f64);
    z.fill(z_init);
    mat_vec_corr(n, corr, z, rz);

    let ccd_cap = if max_iters <= 3 {
        max_iters
    } else {
        (max_iters / 2).min(60)
    };
    let mut iters_used = 0_usize;
    let mut err_hist = [f64::INFINITY; 6];
    let mut converged = false;

    for sweep in 0..ccd_cap {
        iters_used += 1;
        let mut ccd_valid = true;
        for i in 0..n {
            let zi_old = z[i];
            let off = rz[i] - zi_old;
            let disc = off * off + 4.0 * target;
            if !disc.is_finite() || disc <= 0.0 {
                ccd_valid = false;
                break;
            }
            let sqrt_disc = libm::sqrt(disc);
            let z_new = if off >= 0.0 {
                (2.0 * target) / (off + sqrt_disc)
            } else {
                (-off + sqrt_disc) / 2.0
            };
            if !z_new.is_finite() || z_new <= 0.0 || z_new > 1.0e12 {
                ccd_valid = false;
                break;
            }
            let delta = z_new - zi_old;
            z[i] = z_new;
            let row = &corr[i * n..(i + 1) * n];
            for (rz_j, &r_ij) in rz.iter_mut().zip(row.iter()) {
                *rz_j += r_ij * delta;
            }
        }
        if !ccd_valid {
            break;
        }
        if (sweep + 1) % 32 == 0 {
            mat_vec_corr(n, corr, z, rz);
        }

        let mut total_rc = 0.0_f64;
        let mut z_norm_sq = 0.0_f64;
        for (&zi, &rzi) in z.iter().zip(rz.iter()) {
            total_rc += zi * rzi;
            z_norm_sq += zi * zi;
        }
        if !total_rc.is_finite() || !z_norm_sq.is_finite() || total_rc <= 0.0 || z_norm_sq > 1.0e16
        {
            break;
        }

        let mut max_rel_err = 0.0_f64;
        for (&zi, &rzi) in z.iter().zip(rz.iter()) {
            let err = ((zi * rzi) / total_rc - target).abs();
            if err > max_rel_err {
                max_rel_err = err;
            }
        }
        if !max_rel_err.is_finite() {
            break;
        }

        if max_rel_err <= tol {
            // Recompute exact R*z once to rule out incremental update drift.
            mat_vec_corr(n, corr, z, rz);
            let mut exact_total = 0.0_f64;
            for (&zi, &rzi) in z.iter().zip(rz.iter()) {
                exact_total += zi * rzi;
            }
            if exact_total.is_finite() && exact_total > 0.0 {
                let mut exact_err = 0.0_f64;
                for (&zi, &rzi) in z.iter().zip(rz.iter()) {
                    let err = ((zi * rzi) / exact_total - target).abs();
                    if err > exact_err {
                        exact_err = err;
                    }
                }
                if exact_err <= tol {
                    converged = true;
                    break;
                }
                max_rel_err = exact_err;
            } else {
                break;
            }
        }

        // Wait until 8 sweeps have completed (`sweep >= 7`) and judge progress on the best
        // error over a 3-sweep window (`0.80^3 = 0.512`) so early non-monotone sweeps on
        // multi-factor books do not trigger premature Newton handoff, while slowly-contracting
        // negatively correlated books hand off quickly to Newton.
        err_hist[sweep % 6] = max_rel_err;
        if sweep >= 7 {
            let recent_best = err_hist[sweep % 6]
                .min(err_hist[(sweep - 1) % 6])
                .min(err_hist[(sweep - 2) % 6]);
            let prior_best = err_hist[(sweep - 3) % 6]
                .min(err_hist[(sweep - 4) % 6])
                .min(err_hist[(sweep - 5) % 6]);
            if recent_best > 0.512 * prior_best {
                break;
            }
        }
    }

    // Phase 2: damped Spinu (2013) log-barrier Newton on f(z) with exact SPD Hessian H_u.
    if !converged && iters_used < max_iters {
        let mut rc = vec![0.0_f64; n];
        let z_0 = vec![z_init; n];
        let mut rz_0 = vec![0.0_f64; n];
        let mut rc_0 = vec![0.0_f64; n];
        let (f_0, err_0) = eval_barrier_state(n, corr, &z_0, target, &mut rz_0, &mut rc_0)?;

        let (mut f_curr, mut rel_rc_err_curr) =
            match eval_barrier_state(n, corr, z, target, rz, &mut rc) {
                Ok((f_ccd, err_ccd)) if f_ccd < f_0 => {
                    if err_ccd <= tol {
                        converged = true;
                    }
                    (f_ccd, err_ccd)
                }
                _ => {
                    z.copy_from_slice(&z_0);
                    rz.copy_from_slice(&rz_0);
                    core::mem::swap(&mut rc, &mut rc_0);
                    if err_0 <= tol {
                        converged = true;
                    }
                    (f_0, err_0)
                }
            };

        if !converged {
            let mut rhs = vec![0.0_f64; n];
            let mut h = vec![0.0_f64; n * n];
            let mut u = vec![0.0_f64; n];
            let mut z_cand = vec![0.0_f64; n];
            let mut rz_cand = vec![0.0_f64; n];
            let mut rc_cand = vec![0.0_f64; n];
            let mut stall_count = 0_usize;

            for _ in iters_used..max_iters {
                // Guard against unbounded norm growth along a non-negative null vector on
                // degenerate PSD matrices where f(z) -> -infinity.
                let mut z_norm_sq = 0.0_f64;
                for &zi in z.iter() {
                    z_norm_sq += zi * zi;
                }
                if !z_norm_sq.is_finite() || z_norm_sq > 1.0e24 {
                    return Err(AnalyticsError::ConvergenceFailed(
                        "risk parity numerically singular covariance admits no strictly positive equal-risk solution",
                    ));
                }

                // Scale-free relative system M u = target - rc, where
                // M = D_z R D_z + diag(rc) is the Jacobian of z * (R z) - target w.r.t. u = dz / z.
                for i in 0..n {
                    rhs[i] = target - rc[i];
                    let zi = z[i];
                    let row_corr = &corr[i * n..(i + 1) * n];
                    for j in 0..i {
                        let val = zi * row_corr[j] * z[j];
                        h[i * n + j] = val;
                        h[j * n + i] = val;
                    }
                    h[i * n + i] = rc[i] + zi * zi;
                }

                let mut used_barrier_hessian = false;
                let mut solved = cholesky_solve_spd(n, &h, &rhs, l_slice, &mut u);
                let mut grad_dot_u = if solved { -dot_slice(&rhs, &u) } else { 0.0 };

                // If M is non-PD (e.g., negative rc_i or singular R z == 0) or fails to give a
                // strict descent direction for f(z), fall back to the strictly PD log-barrier
                // Hessian H_B = D_z R D_z + target * I with adaptive ridge sweep if needed.
                if !solved || !grad_dot_u.is_finite() || grad_dot_u >= 0.0 {
                    used_barrier_hessian = true;
                    solved = solve_barrier_hessian(n, z, target, &rhs, &mut h, l_slice, &mut u);
                    if !solved {
                        return Err(AnalyticsError::ConvergenceFailed(
                            "risk parity Newton system is not positive definite",
                        ));
                    }
                    grad_dot_u = -dot_slice(&rhs, &u);
                    if !grad_dot_u.is_finite() {
                        return Err(AnalyticsError::ConvergenceFailed(
                            "risk parity Newton direction is not a descent direction",
                        ));
                    }
                    if grad_dot_u >= 0.0 {
                        return Err(AnalyticsError::ConvergenceFailed(
                            "risk parity solver stalled",
                        ));
                    }
                }

                // Detect degenerate PSD matrices with a non-negative null direction dz >= 0
                // (R * dz ~ 0) along which f(z + alpha * dz) -> -infinity as alpha -> +infinity.
                if is_degenerate_null_direction(
                    n,
                    corr,
                    z,
                    rz,
                    &u,
                    z_norm_sq,
                    &mut z_cand,
                    &mut rz_cand,
                ) {
                    return Err(AnalyticsError::ConvergenceFailed(
                        "risk parity numerically singular covariance admits no strictly positive equal-risk solution",
                    ));
                }

                let mut u_abs_max = abs_max(&u);
                let mut accepted = backtrack_line_search(
                    n,
                    corr,
                    target,
                    tol,
                    z,
                    &u,
                    u_abs_max,
                    f_curr,
                    rel_rc_err_curr,
                    grad_dot_u,
                    &mut z_cand,
                    &mut rz_cand,
                    &mut rc_cand,
                );

                // If the Jacobian step stalled due to ill-conditioning, retry once with H_B.
                if accepted.is_none()
                    && !used_barrier_hessian
                    && solve_barrier_hessian(n, z, target, &rhs, &mut h, l_slice, &mut u)
                {
                    grad_dot_u = -dot_slice(&rhs, &u);
                    if grad_dot_u.is_finite() && grad_dot_u < 0.0 {
                        if is_degenerate_null_direction(
                            n,
                            corr,
                            z,
                            rz,
                            &u,
                            z_norm_sq,
                            &mut z_cand,
                            &mut rz_cand,
                        ) {
                            return Err(AnalyticsError::ConvergenceFailed(
                                "risk parity numerically singular covariance admits no strictly positive equal-risk solution",
                            ));
                        }
                        u_abs_max = abs_max(&u);
                        accepted = backtrack_line_search(
                            n,
                            corr,
                            target,
                            tol,
                            z,
                            &u,
                            u_abs_max,
                            f_curr,
                            rel_rc_err_curr,
                            grad_dot_u,
                            &mut z_cand,
                            &mut rz_cand,
                            &mut rc_cand,
                        );
                    }
                }

                let Some((f_next, rel_rc_err_next)) = accepted else {
                    return Err(AnalyticsError::ConvergenceFailed(
                        "risk parity Newton line search failed to make progress",
                    ));
                };

                z.copy_from_slice(&z_cand);
                rz.copy_from_slice(&rz_cand);
                rc.copy_from_slice(&rc_cand);

                if rel_rc_err_next <= tol {
                    converged = true;
                    break;
                }

                let f_scale = f_curr.abs().max(1.0);
                if rel_rc_err_next > 0.99 * rel_rc_err_curr && (f_curr - f_next) < 1.0e-14 * f_scale
                {
                    stall_count += 1;
                    if stall_count >= 10 {
                        return Err(AnalyticsError::ConvergenceFailed(
                            "risk parity solver stalled",
                        ));
                    }
                } else {
                    stall_count = 0;
                }
                f_curr = f_next;
                rel_rc_err_curr = rel_rc_err_next;
            }
        }
    }
    if !converged {
        return Err(AnalyticsError::ConvergenceFailed(
            "risk parity solver exceeded max_iters",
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
fn mat_vec_corr(n: usize, corr: &[f64], z: &[f64], rz: &mut [f64]) {
    for (i, dst) in rz.iter_mut().enumerate() {
        *dst = dot_slice(&corr[i * n..(i + 1) * n], z);
    }
}

#[inline]
fn dot_slice(a: &[f64], b: &[f64]) -> f64 {
    let mut acc0 = 0.0_f64;
    let mut acc1 = 0.0_f64;
    let mut acc2 = 0.0_f64;
    let mut acc3 = 0.0_f64;
    let (chunks_a, rem_a) = a.as_chunks::<4>();
    let (chunks_b, rem_b) = b.as_chunks::<4>();
    for (xa, xb) in chunks_a.iter().zip(chunks_b.iter()) {
        acc0 += xa[0] * xb[0];
        acc1 += xa[1] * xb[1];
        acc2 += xa[2] * xb[2];
        acc3 += xa[3] * xb[3];
    }
    let mut tail = 0.0_f64;
    for (&x, &y) in rem_a.iter().zip(rem_b.iter()) {
        tail += x * y;
    }
    (acc0 + acc1) + (acc2 + acc3) + tail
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
    for i in 0..n {
        let rz_i = dot_slice(&corr[i * n..(i + 1) * n], z);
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
    }
    let f_val = 0.5 * quad - target * log_sum;
    if !f_val.is_finite() {
        return Err(AnalyticsError::NonFiniteResult(
            "non-finite barrier objective in risk parity solver",
        ));
    }
    let rel_rc_err = if quad > 0.0 {
        let mut max_err = 0.0_f64;
        for &rc_i in rc.iter() {
            let err = (rc_i / quad - target).abs();
            if err > max_err {
                max_err = err;
            }
        }
        max_err
    } else {
        f64::INFINITY
    };
    Ok((f_val, rel_rc_err))
}

fn cholesky_solve_spd(n: usize, mat: &[f64], rhs: &[f64], l: &mut [f64], sol: &mut [f64]) -> bool {
    for i in 0..n {
        let (prev_rows, tail_rows) = l.split_at_mut(i * n);
        let row_i = &mut tail_rows[..n];
        let mat_row = &mat[i * n..(i + 1) * n];
        let mut row_norm_sq = 0.0_f64;
        for j in 0..i {
            let sum = dot_slice(&row_i[..j], &prev_rows[j * n..j * n + j]);
            let l_ij = (mat_row[j] - sum) / prev_rows[j * n + j];
            if !l_ij.is_finite() {
                return false;
            }
            row_i[j] = l_ij;
            row_norm_sq += l_ij * l_ij;
        }
        let diag = mat_row[i] - row_norm_sq;
        if !diag.is_finite() || diag <= 0.0 {
            return false;
        }
        row_i[i] = libm::sqrt(diag);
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
        let r_dz_i = dot_slice(&corr[i * n..(i + 1) * n], dz_buf);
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

#[inline]
fn abs_max(v: &[f64]) -> f64 {
    let mut max_val = 0.0_f64;
    for &x in v {
        let abs_x = x.abs();
        if abs_x > max_val {
            max_val = abs_x;
        }
    }
    max_val
}

/// Replaces the diagonal of `h` (whose off-diagonals already hold `D_z R D_z`) with the
/// strictly positive definite log-barrier Hessian `H_B = D_z R D_z + target * I` and falls
/// back through an adaptive diagonal ridge sweep if Cholesky encounters rounding loss.
fn solve_barrier_hessian(
    n: usize,
    z: &[f64],
    target: f64,
    rhs: &[f64],
    h: &mut [f64],
    l: &mut [f64],
    u: &mut [f64],
) -> bool {
    for i in 0..n {
        h[i * n + i] = target + z[i] * z[i];
    }
    if cholesky_solve_spd(n, h, rhs, l, u) {
        return true;
    }
    for ridge in [1.0e-12_f64, 1.0e-10, 1.0e-8, 1.0e-6, 1.0e-4] {
        for i in 0..n {
            h[i * n + i] = target + (1.0 + ridge) * z[i] * z[i];
        }
        if cholesky_solve_spd(n, h, rhs, l, u) {
            return true;
        }
    }
    false
}

fn barrier_noise_floor(n: usize, corr: &[f64], z: &[f64], target: f64) -> f64 {
    let mut abs_quad = 0.0_f64;
    let mut abs_log_sum = 0.0_f64;
    for i in 0..n {
        let row = &corr[i * n..(i + 1) * n];
        let mut abs_rz_i = 0.0_f64;
        for (&r_ij, &zj) in row.iter().zip(z.iter()) {
            abs_rz_i += r_ij.abs() * zj;
        }
        abs_quad += z[i] * abs_rz_i;
        let ln_z = libm::log(z[i]);
        if ln_z.is_finite() {
            abs_log_sum += ln_z.abs();
        }
    }
    let mag = (0.5 * abs_quad + target * abs_log_sum + 1.0).max(1.0);
    if mag.is_finite() {
        f64::EPSILON * mag
    } else {
        0.0
    }
}

#[allow(clippy::too_many_arguments)]
fn backtrack_line_search(
    n: usize,
    corr: &[f64],
    target: f64,
    tol: f64,
    z: &[f64],
    u: &[f64],
    u_abs_max: f64,
    f_curr: f64,
    rel_rc_err_curr: f64,
    grad_dot_u: f64,
    z_cand: &mut [f64],
    rz_cand: &mut [f64],
    rc_cand: &mut [f64],
) -> Option<(f64, f64)> {
    let mut alpha = 1.0_f64;
    for &ui in u {
        if ui < 0.0 {
            let lim = -1.0 / ui;
            if 0.99 * lim < alpha {
                alpha = 0.99 * lim;
            }
        }
    }
    let f_scale = f_curr.abs().max(1.0);
    let f_noise = barrier_noise_floor(n, corr, z, target);
    let f_slack = (1.0e-12 * f_scale).max(8.0 * f_noise);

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
            && let Ok((f_cand, rel_rc_err)) =
                eval_barrier_state(n, corr, z_cand, target, rz_cand, rc_cand)
            && (rel_rc_err <= tol
                || f_cand <= f_curr + 1.0e-4 * alpha * grad_dot_u
                || (f_cand <= f_curr + f_slack && rel_rc_err < rel_rc_err_curr))
        {
            return Some((f_cand, rel_rc_err));
        }
        if alpha * u_abs_max < 1.0e-16 {
            break;
        }
        alpha *= 0.5;
    }

    None
}
