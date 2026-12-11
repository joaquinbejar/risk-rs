//! Covariance estimators (Sample, EWMA, Ledoit-Wolf shrinkage) and flat Jacobi
//! positive-semidefinite (PSD) projection (ADR 0005 §4.1).

use crate::analytics::AnalyticsError;

/// Row-major `dim x dim` symmetric covariance matrix over flat `Vec<f64>` storage.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CovarianceMatrix {
    /// Dimension `N` (number of assets/factors).
    pub dim: usize,
    /// Flat row-major `dim * dim` matrix entries.
    pub data: Vec<f64>,
}

impl CovarianceMatrix {
    /// Constructs a [`CovarianceMatrix`] verifying dimensions, finiteness, and symmetry.
    ///
    /// # Errors
    /// Returns [`AnalyticsError::InvalidInput`] on dimension mismatch or non-finite/asymmetric inputs.
    pub fn from_flat(dim: usize, data: Vec<f64>) -> Result<Self, AnalyticsError> {
        if dim == 0 || data.len() != dim * dim {
            return Err(AnalyticsError::InvalidInput(
                "covariance matrix must be non-empty square N x N",
            ));
        }
        for &x in &data {
            if !x.is_finite() {
                return Err(AnalyticsError::InvalidInput(
                    "covariance matrix contains non-finite values",
                ));
            }
        }
        for i in 0..dim {
            if data[i * dim + i] < 0.0 {
                return Err(AnalyticsError::NotPositiveDefinite(
                    "negative diagonal variance",
                ));
            }
            for j in (i + 1)..dim {
                let diff = (data[i * dim + j] - data[j * dim + i]).abs();
                let scale = 1.0 + data[i * dim + j].abs() + data[j * dim + i].abs();
                if diff > 1.0e-10 * scale {
                    return Err(AnalyticsError::InvalidInput(
                        "covariance matrix must be symmetric",
                    ));
                }
            }
        }
        Ok(Self { dim, data })
    }

    /// Reads matrix entry `(i, j)`.
    #[inline]
    #[must_use]
    pub fn get(&self, i: usize, j: usize) -> f64 {
        self.data[i * self.dim + j]
    }

    /// Computes quadratic form `w^T * Sigma * w` in fixed row/column order.
    ///
    /// # Errors
    /// Returns [`AnalyticsError::InvalidInput`] if `weights.len() != self.dim`.
    pub fn portfolio_variance(&self, weights: &[f64]) -> Result<f64, AnalyticsError> {
        if weights.len() != self.dim {
            return Err(AnalyticsError::InvalidInput(
                "weight vector length must match covariance dimension",
            ));
        }
        let mut total = 0.0_f64;
        for (i, &wi) in weights.iter().enumerate() {
            if !wi.is_finite() {
                return Err(AnalyticsError::InvalidInput("non-finite weight"));
            }
            let mut row_dot = 0.0_f64;
            for (j, &wj) in weights.iter().enumerate() {
                row_dot += self.get(i, j) * wj;
            }
            total += wi * row_dot;
        }
        if !total.is_finite() {
            return Err(AnalyticsError::NonFiniteResult(
                "portfolio variance is non-finite",
            ));
        }
        Ok(total)
    }

    /// Computes `Sigma * v` in fixed deterministic order.
    ///
    /// # Errors
    /// Returns [`AnalyticsError::InvalidInput`] on length mismatch or non-finite values.
    pub fn mat_vec_mul(&self, v: &[f64]) -> Result<Vec<f64>, AnalyticsError> {
        if v.len() != self.dim {
            return Err(AnalyticsError::InvalidInput(
                "vector length must match covariance dimension",
            ));
        }
        let mut out = vec![0.0_f64; self.dim];
        for (i, dst) in out.iter_mut().enumerate() {
            let mut acc = 0.0_f64;
            for (j, &vj) in v.iter().enumerate() {
                if !vj.is_finite() {
                    return Err(AnalyticsError::InvalidInput("non-finite vector entry"));
                }
                acc += self.get(i, j) * vj;
            }
            *dst = acc;
        }
        Ok(out)
    }
}

fn validate_returns(
    returns_row_major: &[f64],
    t_obs: usize,
    n_assets: usize,
    min_obs: usize,
) -> Result<(), AnalyticsError> {
    if t_obs < min_obs || n_assets == 0 || returns_row_major.len() != t_obs * n_assets {
        return Err(AnalyticsError::InvalidInput(
            "invalid return panel dimensions or insufficient observations",
        ));
    }
    for &r in returns_row_major {
        if !r.is_finite() {
            return Err(AnalyticsError::InvalidInput(
                "return panel contains non-finite observations",
            ));
        }
    }
    Ok(())
}

fn column_means(returns_row_major: &[f64], t_obs: usize, n_assets: usize) -> Vec<f64> {
    let mut means = vec![0.0_f64; n_assets];
    for t in 0..t_obs {
        let row = &returns_row_major[t * n_assets..(t + 1) * n_assets];
        for (j, &r) in row.iter().enumerate() {
            means[j] += r;
        }
    }
    let inv_t = 1.0 / (t_obs as f64);
    for m in &mut means {
        *m *= inv_t;
    }
    means
}

/// Computes sample covariance (`unbiased = true` divides by `T - 1`, `false` by `T`).
///
/// # Errors
/// Returns [`AnalyticsError::InvalidInput`] on insufficient or non-finite inputs.
pub fn sample_covariance(
    returns_row_major: &[f64],
    t_obs: usize,
    n_assets: usize,
    unbiased: bool,
) -> Result<CovarianceMatrix, AnalyticsError> {
    let min_obs = if unbiased { 2 } else { 1 };
    validate_returns(returns_row_major, t_obs, n_assets, min_obs)?;
    let means = column_means(returns_row_major, t_obs, n_assets);
    let denom = if unbiased {
        (t_obs - 1) as f64
    } else {
        t_obs as f64
    };
    let mut data = vec![0.0_f64; n_assets * n_assets];
    for t in 0..t_obs {
        let row = &returns_row_major[t * n_assets..(t + 1) * n_assets];
        for i in 0..n_assets {
            let di = row[i] - means[i];
            for j in i..n_assets {
                let dj = row[j] - means[j];
                data[i * n_assets + j] += di * dj;
            }
        }
    }
    for i in 0..n_assets {
        for j in i..n_assets {
            let v = data[i * n_assets + j] / denom;
            data[i * n_assets + j] = v;
            data[j * n_assets + i] = v;
        }
    }
    CovarianceMatrix::from_flat(n_assets, data)
}

/// Computes RiskMetrics exponentially weighted moving-average (EWMA) covariance with
/// decay factor `lambda in (0.0, 1.0)`.
///
/// # Errors
/// Returns [`AnalyticsError::InvalidInput`] when `lambda` is outside `(0.0, 1.0)` or data invalid.
pub fn ewma_covariance(
    returns_row_major: &[f64],
    t_obs: usize,
    n_assets: usize,
    lambda: f64,
) -> Result<CovarianceMatrix, AnalyticsError> {
    validate_returns(returns_row_major, t_obs, n_assets, 2)?;
    if !lambda.is_finite() || lambda <= 0.0 || lambda >= 1.0 {
        return Err(AnalyticsError::InvalidInput(
            "EWMA decay lambda must satisfy 0.0 < lambda < 1.0",
        ));
    }
    let one_minus_l = 1.0 - lambda;
    let mut cov = vec![0.0_f64; n_assets * n_assets];
    let first = &returns_row_major[..n_assets];
    for i in 0..n_assets {
        for j in i..n_assets {
            let v = first[i] * first[j];
            cov[i * n_assets + j] = v;
            cov[j * n_assets + i] = v;
        }
    }
    for t in 1..t_obs {
        let row = &returns_row_major[t * n_assets..(t + 1) * n_assets];
        for i in 0..n_assets {
            for j in i..n_assets {
                let v = lambda * cov[i * n_assets + j] + one_minus_l * (row[i] * row[j]);
                cov[i * n_assets + j] = v;
                cov[j * n_assets + i] = v;
            }
        }
    }
    CovarianceMatrix::from_flat(n_assets, cov)
}

/// Ledoit-Wolf shrinkage toward scaled identity target `mu * I` (guaranteed PD when `mu > 0`
/// and shrinkage intensity `delta > 0`).
///
/// Returns `(shrunk_covariance, delta_shrinkage)`.
///
/// # Errors
/// Returns [`AnalyticsError`] when return inputs are invalid or degenerate zero-variance.
pub fn ledoit_wolf_scaled_identity(
    returns_row_major: &[f64],
    t_obs: usize,
    n_assets: usize,
) -> Result<(CovarianceMatrix, f64), AnalyticsError> {
    validate_returns(returns_row_major, t_obs, n_assets, 2)?;
    let means = column_means(returns_row_major, t_obs, n_assets);
    let sample_mle = sample_covariance(returns_row_major, t_obs, n_assets, false)?;
    let n = n_assets as f64;
    let t = t_obs as f64;

    let mut trace_s = 0.0_f64;
    for i in 0..n_assets {
        trace_s += sample_mle.get(i, i);
    }
    let mu = trace_s / n;
    if mu <= 0.0 {
        return Err(AnalyticsError::NotPositiveDefinite(
            "zero total variance cannot shrink toward scaled identity",
        ));
    }

    // Frobenius squared distance ||S - mu I||_F^2
    let mut gamma_hat = 0.0_f64;
    for i in 0..n_assets {
        for j in 0..n_assets {
            let target = if i == j { mu } else { 0.0 };
            let diff = sample_mle.get(i, j) - target;
            gamma_hat += diff * diff;
        }
    }

    // Asymptotic variance estimator pi_hat = (1/T^2) * sum_t ||y_t y_t^T - S||_F^2
    let mut pi_sum = 0.0_f64;
    for obs in 0..t_obs {
        let row = &returns_row_major[obs * n_assets..(obs + 1) * n_assets];
        for i in 0..n_assets {
            let di = row[i] - means[i];
            for j in 0..n_assets {
                let dj = row[j] - means[j];
                let d = di * dj - sample_mle.get(i, j);
                pi_sum += d * d;
            }
        }
    }
    let pi_hat = pi_sum / (t * t);

    let raw_delta = if gamma_hat <= 0.0 {
        1.0
    } else {
        pi_hat / gamma_hat
    };
    let delta = raw_delta.clamp(0.0, 1.0);

    let mut shrunk = vec![0.0_f64; n_assets * n_assets];
    for i in 0..n_assets {
        for j in 0..n_assets {
            let target = if i == j { mu } else { 0.0 };
            shrunk[i * n_assets + j] = (1.0 - delta) * sample_mle.get(i, j) + delta * target;
        }
    }
    let mat = CovarianceMatrix::from_flat(n_assets, shrunk)?;
    Ok((mat, delta))
}

/// Ledoit-Wolf shrinkage toward the constant-correlation target matrix `F` (ADR 0005 §4.1).
///
/// Verifies average correlation `r_bar` lies in the PD region `(-1/(N-1), 1)`; if outside
/// or numerically ill-conditioned, applies [`project_psd_jacobi`] so output is guaranteed PSD/PD.
///
/// Returns `(covariance, delta_shrinkage, target_was_strictly_pd)`.
///
/// # Errors
/// Returns [`AnalyticsError`] on invalid inputs or degenerate zero variance on any asset.
pub fn ledoit_wolf_constant_correlation(
    returns_row_major: &[f64],
    t_obs: usize,
    n_assets: usize,
) -> Result<(CovarianceMatrix, f64, bool), AnalyticsError> {
    if n_assets < 2 {
        let (mat, delta) = ledoit_wolf_scaled_identity(returns_row_major, t_obs, n_assets)?;
        return Ok((mat, delta, true));
    }
    let sample_mle = sample_covariance(returns_row_major, t_obs, n_assets, false)?;
    let means = column_means(returns_row_major, t_obs, n_assets);
    let mut vols = Vec::with_capacity(n_assets);
    for i in 0..n_assets {
        let v = sample_mle.get(i, i);
        if v <= 0.0 {
            return Err(AnalyticsError::NotPositiveDefinite(
                "asset has zero variance in constant-correlation shrinkage",
            ));
        }
        vols.push(libm::sqrt(v));
    }

    let mut corr_sum = 0.0_f64;
    let mut pair_count = 0_usize;
    for i in 0..n_assets {
        for j in (i + 1)..n_assets {
            corr_sum += sample_mle.get(i, j) / (vols[i] * vols[j]);
            pair_count += 1;
        }
    }
    let r_bar = corr_sum / (pair_count as f64);
    let min_pd_corr = -1.0 / ((n_assets - 1) as f64);
    let target_pd = r_bar > min_pd_corr && r_bar < 1.0;

    let mut target = vec![0.0_f64; n_assets * n_assets];
    for i in 0..n_assets {
        for j in 0..n_assets {
            target[i * n_assets + j] = if i == j {
                sample_mle.get(i, i)
            } else {
                r_bar * vols[i] * vols[j]
            };
        }
    }

    let mut gamma_hat = 0.0_f64;
    for i in 0..n_assets {
        for j in 0..n_assets {
            let d = sample_mle.get(i, j) - target[i * n_assets + j];
            gamma_hat += d * d;
        }
    }

    let t = t_obs as f64;
    let mut pi_sum = 0.0_f64;
    for obs in 0..t_obs {
        let row = &returns_row_major[obs * n_assets..(obs + 1) * n_assets];
        for i in 0..n_assets {
            let di = row[i] - means[i];
            for j in 0..n_assets {
                let dj = row[j] - means[j];
                let d = di * dj - sample_mle.get(i, j);
                pi_sum += d * d;
            }
        }
    }
    let pi_hat = pi_sum / (t * t);
    let delta = if gamma_hat <= 0.0 {
        1.0
    } else {
        (pi_hat / gamma_hat).clamp(0.0, 1.0)
    };

    let mut shrunk = vec![0.0_f64; n_assets * n_assets];
    for i in 0..n_assets {
        for j in 0..n_assets {
            shrunk[i * n_assets + j] =
                (1.0 - delta) * sample_mle.get(i, j) + delta * target[i * n_assets + j];
        }
    }
    let raw = CovarianceMatrix::from_flat(n_assets, shrunk)?;
    if target_pd && cholesky_lower(&raw).is_ok() {
        Ok((raw, delta, true))
    } else {
        let proj = project_psd_jacobi(&raw, 1.0e-10)?;
        Ok((proj, delta, false))
    }
}

/// Projects a symmetric matrix onto the positive-semidefinite cone using deterministic
/// Jacobi eigendecomposition, flooring eigenvalues at `floor_eig >= 0.0` (ADR 0005 §4.1).
///
/// # Errors
/// Returns [`AnalyticsError`] when `floor_eig < 0.0` or Jacobi sweeps fail to converge.
pub fn project_psd_jacobi(
    mat: &CovarianceMatrix,
    floor_eig: f64,
) -> Result<CovarianceMatrix, AnalyticsError> {
    if !floor_eig.is_finite() || floor_eig < 0.0 {
        return Err(AnalyticsError::InvalidInput(
            "eigenvalue floor must be finite and non-negative",
        ));
    }
    let n = mat.dim;
    if n == 1 {
        let v = if mat.data[0] > floor_eig {
            mat.data[0]
        } else {
            floor_eig
        };
        return CovarianceMatrix::from_flat(1, vec![v]);
    }

    let mut a = mat.data.clone();
    let mut v = vec![0.0_f64; n * n];
    for i in 0..n {
        v[i * n + i] = 1.0;
    }

    let max_sweeps = 64 * n * n;
    let mut converged = false;
    for _ in 0..max_sweeps {
        let mut p = 0_usize;
        let mut q = 1_usize;
        let mut max_off = 0.0_f64;
        for i in 0..n {
            for j in (i + 1)..n {
                let val = a[i * n + j].abs();
                if val > max_off {
                    max_off = val;
                    p = i;
                    q = j;
                }
            }
        }
        if max_off <= 1.0e-13 {
            converged = true;
            break;
        }

        let app = a[p * n + p];
        let aqq = a[q * n + q];
        let apq = a[p * n + q];
        let tau = (aqq - app) / (2.0 * apq);
        let t = if tau >= 0.0 {
            1.0 / (tau + libm::sqrt(1.0 + tau * tau))
        } else {
            -1.0 / (-tau + libm::sqrt(1.0 + tau * tau))
        };
        let c = 1.0 / libm::sqrt(1.0 + t * t);
        let s = t * c;

        a[p * n + p] = app - t * apq;
        a[q * n + q] = aqq + t * apq;
        a[p * n + q] = 0.0;
        a[q * n + p] = 0.0;

        for k in 0..n {
            if k == p || k == q {
                continue;
            }
            let akp = a[k * n + p];
            let akq = a[k * n + q];
            let next_p = c * akp - s * akq;
            let next_q = s * akp + c * akq;
            a[k * n + p] = next_p;
            a[p * n + k] = next_p;
            a[k * n + q] = next_q;
            a[q * n + k] = next_q;
        }

        for k in 0..n {
            let vkp = v[k * n + p];
            let vkq = v[k * n + q];
            v[k * n + p] = c * vkp - s * vkq;
            v[k * n + q] = s * vkp + c * vkq;
        }
    }
    if !converged {
        return Err(AnalyticsError::ConvergenceFailed(
            "Jacobi eigendecomposition did not converge",
        ));
    }

    let mut d = vec![0.0_f64; n];
    for i in 0..n {
        let eig = a[i * n + i];
        d[i] = if eig > floor_eig { eig } else { floor_eig };
    }

    let mut reconstructed = vec![0.0_f64; n * n];
    for i in 0..n {
        for j in i..n {
            let mut sum = 0.0_f64;
            for (k, &dk) in d.iter().enumerate() {
                sum += v[i * n + k] * dk * v[j * n + k];
            }
            reconstructed[i * n + j] = sum;
            reconstructed[j * n + i] = sum;
        }
    }
    CovarianceMatrix::from_flat(n, reconstructed)
}

/// Computes exact Cholesky factorization `Sigma = L * L^T`, returning flat row-major
/// lower-triangular matrix `L`.
///
/// # Errors
/// Returns [`AnalyticsError::NotPositiveDefinite`] if any pivot is `<= 0.0`.
pub fn cholesky_lower(mat: &CovarianceMatrix) -> Result<Vec<f64>, AnalyticsError> {
    let n = mat.dim;
    let mut lower = vec![0.0_f64; n * n];
    for i in 0..n {
        for j in 0..=i {
            let mut sum = mat.get(i, j);
            for k in 0..j {
                sum -= lower[i * n + k] * lower[j * n + k];
            }
            if i == j {
                if !sum.is_finite() || sum <= 0.0 {
                    return Err(AnalyticsError::NotPositiveDefinite(
                        "non-positive pivot in Cholesky decomposition",
                    ));
                }
                lower[i * n + j] = libm::sqrt(sum);
            } else {
                lower[i * n + j] = sum / lower[j * n + j];
            }
        }
    }
    Ok(lower)
}
