//! Covariance estimators (Sample, EWMA, Ledoit-Wolf shrinkage) and flat Jacobi
//! positive-semidefinite (PSD) projection (ADR 0005 §4.1).

use crate::error::AnalyticsError;

/// Row-major `dim x dim` symmetric covariance matrix over flat `Vec<f64>` storage.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "CovarianceMatrixRaw"))]
pub struct CovarianceMatrix {
    /// Dimension `N` (number of assets/factors).
    pub dim: usize,
    /// Flat row-major `dim * dim` matrix entries.
    pub data: Vec<f64>,
}

#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
struct CovarianceMatrixRaw {
    dim: usize,
    data: Vec<f64>,
}

#[cfg(feature = "serde")]
impl TryFrom<CovarianceMatrixRaw> for CovarianceMatrix {
    type Error = AnalyticsError;

    fn try_from(raw: CovarianceMatrixRaw) -> Result<Self, Self::Error> {
        Self::from_flat(raw.dim, raw.data)
    }
}

#[inline(always)]
fn sym_pair_fast_ok(a: f64, b: f64) -> bool {
    let aa = a.abs();
    ((a - b).abs() <= 0.99e-10 * aa) & (aa < f64::INFINITY)
}

#[cold]
#[inline(never)]
fn validate_off_diag_block(
    data: &[f64],
    dim: usize,
    i: usize,
    j_start: usize,
    j_end: usize,
) -> Result<(), AnalyticsError> {
    let d_ii = data[i * dim + i];
    let row_i = &data[i * dim..(i + 1) * dim];
    for j in j_start..j_end {
        let a = row_i[j];
        let b = data[j * dim + i];
        if !sym_pair_fast_ok(a, b) {
            check_asym_pair_finite_and_tol(a, b, d_ii, data[j * dim + j])?;
        }
    }
    Ok(())
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn portfolio_variance_block_fallback(
    data: &[f64],
    weights: &[f64],
    dim: usize,
    i: usize,
    wi: f64,
    j_start: usize,
    j_end: usize,
    total: &mut f64,
) {
    let row_i = &data[i * dim..(i + 1) * dim];
    for j in j_start..j_end {
        let wj = weights[j];
        if wj == 0.0 {
            continue;
        }
        let a = row_i[j];
        let b = data[j * dim + i];
        let term_a = wi * a;
        let p_a = if term_a.is_finite() {
            term_a * wj
        } else {
            a * (wi * wj)
        };
        let term_b = wi * b;
        let p_b = if term_b.is_finite() {
            term_b * wj
        } else {
            b * (wi * wj)
        };
        *total += p_a + p_b;
    }
}

#[cold]
#[inline(never)]
fn check_asym_pair_finite_and_tol(
    a: f64,
    b: f64,
    d_i: f64,
    d_j: f64,
) -> Result<(), AnalyticsError> {
    if !a.is_finite() || !b.is_finite() {
        return Err(AnalyticsError::InvalidInput(
            "covariance matrix contains non-finite values",
        ));
    }
    let s_i = libm::sqrt(d_i.abs());
    let s_j = libm::sqrt(d_j.abs());
    let diag_scale = s_i * s_j;
    let tol = if diag_scale.is_finite() {
        1.0e-10 * a.abs().max(b.abs()).max(diag_scale)
    } else {
        (1.0e-10 * a.abs())
            .max(1.0e-10 * b.abs())
            .max((1.0e-10 * s_i) * s_j)
    };
    let diff = a - b;
    let exceeds = if diff.is_finite() {
        diff.abs() > tol
    } else {
        (0.5 * a - 0.5 * b).abs() > 0.5 * tol
    };
    if exceeds {
        return Err(AnalyticsError::InvalidInput(
            "covariance matrix must be symmetric",
        ));
    }
    Ok(())
}

/// Verifies that a square `dim x dim` row-major matrix is finite and symmetric within a
/// scale-invariant relative tolerance (`1e-10`).
pub(crate) fn check_symmetry(dim: usize, data: &[f64]) -> Result<(), AnalyticsError> {
    if dim == 0 || dim.checked_mul(dim) != Some(data.len()) {
        return Err(AnalyticsError::InvalidInput(
            "covariance matrix dimensions do not match backing storage",
        ));
    }
    for i in 0..dim {
        if !data[i * dim + i].is_finite() {
            return Err(AnalyticsError::InvalidInput(
                "covariance matrix contains non-finite values",
            ));
        }
    }
    if dim == 1 {
        return Ok(());
    }
    let data = &data[..dim * dim];
    const BLOCK: usize = 64;
    for bi in (0..dim).step_by(BLOCK) {
        let i_end = (bi + BLOCK).min(dim);
        for bj in (bi..dim).step_by(BLOCK) {
            let j_end = (bj + BLOCK).min(dim);
            for i in bi..i_end {
                let j_start = if bi == bj { i + 1 } else { bj };
                let row_i = &data[i * dim..(i + 1) * dim];
                let mut all_fast_ok = true;
                for j in j_start..j_end {
                    let a = row_i[j];
                    let b = data[j * dim + i];
                    all_fast_ok &= sym_pair_fast_ok(a, b);
                }
                if !all_fast_ok {
                    validate_off_diag_block(data, dim, i, j_start, j_end)?;
                }
            }
        }
    }
    Ok(())
}

fn validate_square_finite_symmetric(
    dim: usize,
    data: &[f64],
    dim_err_msg: &'static str,
) -> Result<(), AnalyticsError> {
    if dim == 0 || dim.checked_mul(dim) != Some(data.len()) {
        return Err(AnalyticsError::InvalidInput(dim_err_msg));
    }
    check_symmetry(dim, data)
}

impl CovarianceMatrix {
    /// Constructs a [`CovarianceMatrix`] verifying dimensions, finiteness, and symmetry.
    ///
    /// # Errors
    /// Returns [`AnalyticsError::InvalidInput`] on dimension mismatch or non-finite/asymmetric inputs,
    /// or [`AnalyticsError::NotPositiveDefinite`] on negative diagonal variance.
    pub fn from_flat(dim: usize, data: Vec<f64>) -> Result<Self, AnalyticsError> {
        validate_square_finite_symmetric(
            dim,
            &data,
            "covariance matrix must be non-empty square N x N",
        )?;
        for i in 0..dim {
            if data[i * dim + i] < 0.0 {
                return Err(AnalyticsError::NotPositiveDefinite(
                    "negative diagonal variance",
                ));
            }
        }
        Ok(Self { dim, data })
    }

    /// Validates internal `dim * dim == data.len()`, non-zero dimension, finiteness, and symmetry.
    pub(crate) fn validate_matrix(&self) -> Result<(), AnalyticsError> {
        validate_square_finite_symmetric(
            self.dim,
            &self.data,
            "covariance matrix dimensions do not match backing storage",
        )
    }

    /// Reads matrix entry `(i, j)`, returning `f64::NAN` if dimensions are inconsistent or out of bounds.
    #[inline]
    #[must_use]
    pub fn get(&self, i: usize, j: usize) -> f64 {
        self.checked_get(i, j).unwrap_or(f64::NAN)
    }

    /// Reads matrix entry `(i, j)`, returning `None` if dimensions are inconsistent or out of bounds.
    #[inline]
    #[must_use]
    pub fn checked_get(&self, i: usize, j: usize) -> Option<f64> {
        let expected_len = self.dim.checked_mul(self.dim)?;
        if self.dim == 0 || self.data.len() != expected_len || i >= self.dim || j >= self.dim {
            return None;
        }
        Some(self.data[i * self.dim + j])
    }

    /// Computes quadratic form `w^T * Sigma * w` in a single cache-blocked pass while
    /// validating storage dimensions, finiteness, and symmetry.
    ///
    /// # Errors
    /// Returns [`AnalyticsError::InvalidInput`] if `weights.len() != self.dim` or storage is invalid,
    /// or [`AnalyticsError::NonFiniteResult`] if the accumulated variance is non-finite.
    pub fn portfolio_variance(&self, weights: &[f64]) -> Result<f64, AnalyticsError> {
        let dim = self.dim;
        if dim == 0 || dim.checked_mul(dim) != Some(self.data.len()) {
            return Err(AnalyticsError::InvalidInput(
                "covariance matrix dimensions do not match backing storage",
            ));
        }
        if weights.len() != dim {
            return Err(AnalyticsError::InvalidInput(
                "weight vector length must match covariance dimension",
            ));
        }
        let data = &self.data[..dim * dim];
        let weights = &weights[..dim];
        let mut total = 0.0_f64;
        for i in 0..dim {
            let wi = weights[i];
            if !wi.is_finite() {
                return Err(AnalyticsError::InvalidInput("non-finite weight"));
            }
            let d_ii = data[i * dim + i];
            if !d_ii.is_finite() {
                return Err(AnalyticsError::InvalidInput(
                    "covariance matrix contains non-finite values",
                ));
            }
            if wi != 0.0 {
                total += wi * (d_ii * wi);
            }
        }
        const BLOCK: usize = 64;
        for bi in (0..dim).step_by(BLOCK) {
            let i_end = (bi + BLOCK).min(dim);
            for bj in (bi..dim).step_by(BLOCK) {
                let j_end = (bj + BLOCK).min(dim);
                for i in bi..i_end {
                    let wi = weights[i];
                    let row_i = &data[i * dim..(i + 1) * dim];
                    let j_start = if bi == bj { i + 1 } else { bj };
                    if wi == 0.0 {
                        validate_off_diag_block(data, dim, i, j_start, j_end)?;
                        continue;
                    }
                    let mut pair_dot = 0.0_f64;
                    let mut all_fast_ok = true;
                    for j in j_start..j_end {
                        let a = row_i[j];
                        let b = data[j * dim + i];
                        all_fast_ok &= sym_pair_fast_ok(a, b);
                        pair_dot += (a + b) * weights[j];
                    }
                    if !all_fast_ok {
                        validate_off_diag_block(data, dim, i, j_start, j_end)?;
                    }
                    let block_contrib = wi * pair_dot;
                    if block_contrib.is_finite() {
                        total += block_contrib;
                    } else {
                        portfolio_variance_block_fallback(
                            data, weights, dim, i, wi, j_start, j_end, &mut total,
                        );
                    }
                }
            }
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
    /// Returns [`AnalyticsError::InvalidInput`] on length mismatch, invalid matrix, or non-finite values.
    pub fn mat_vec_mul(&self, v: &[f64]) -> Result<Vec<f64>, AnalyticsError> {
        self.mat_vec_mul_and_quad(v).map(|(out, _)| out)
    }

    /// Computes `(Sigma * v, v^T * Sigma * v)` in a single cache-blocked upper-triangle pass
    /// while validating storage dimensions, finiteness, and symmetry.
    pub(crate) fn mat_vec_mul_and_quad(
        &self,
        v: &[f64],
    ) -> Result<(Vec<f64>, f64), AnalyticsError> {
        let dim = self.dim;
        if dim == 0 || dim.checked_mul(dim) != Some(self.data.len()) {
            return Err(AnalyticsError::InvalidInput(
                "covariance matrix dimensions do not match backing storage",
            ));
        }
        if v.len() != dim {
            return Err(AnalyticsError::InvalidInput(
                "vector length must match covariance dimension",
            ));
        }
        let mut out = vec![0.0_f64; dim];
        let quad = self.mat_vec_mul_and_quad_into(v, &mut out)?;
        Ok((out, quad))
    }

    /// Computes `Sigma * v` into `out` and returns `v^T * Sigma * v` in a single cache-blocked
    /// upper-triangle pass while validating storage dimensions, finiteness, and symmetry.
    pub(crate) fn mat_vec_mul_and_quad_into(
        &self,
        v: &[f64],
        out: &mut [f64],
    ) -> Result<f64, AnalyticsError> {
        let dim = self.dim;
        if dim == 0 || dim.checked_mul(dim) != Some(self.data.len()) {
            return Err(AnalyticsError::InvalidInput(
                "covariance matrix dimensions do not match backing storage",
            ));
        }
        if v.len() != dim || out.len() != dim {
            return Err(AnalyticsError::InvalidInput(
                "vector length must match covariance dimension",
            ));
        }
        let data = &self.data[..dim * dim];
        let v = &v[..dim];
        let out = &mut out[..dim];
        for i in 0..dim {
            let v_i = v[i];
            if !v_i.is_finite() {
                return Err(AnalyticsError::InvalidInput("non-finite vector entry"));
            }
            let d_ii = data[i * dim + i];
            if !d_ii.is_finite() {
                return Err(AnalyticsError::InvalidInput(
                    "covariance matrix contains non-finite values",
                ));
            }
            out[i] = d_ii * v_i;
        }
        const BLOCK: usize = 64;
        for bi in (0..dim).step_by(BLOCK) {
            let i_end = (bi + BLOCK).min(dim);
            for bj in (bi..dim).step_by(BLOCK) {
                let j_end = (bj + BLOCK).min(dim);
                for i in bi..i_end {
                    let v_i = v[i];
                    let j_start = if bi == bj { i + 1 } else { bj };
                    if j_start >= j_end {
                        continue;
                    }
                    let row_block = &data[i * dim + j_start..i * dim + j_end];
                    let v_block = &v[j_start..j_end];
                    let len = j_end - j_start;
                    let mut acc_i = 0.0_f64;
                    let mut all_fast_ok = true;
                    if v_i == 0.0 {
                        for k in 0..len {
                            let j = j_start + k;
                            let a = row_block[k];
                            let b = data[j * dim + i];
                            all_fast_ok &= sym_pair_fast_ok(a, b);
                            acc_i += a * v_block[k];
                        }
                    } else {
                        let out_block = &mut out[j_start..j_end];
                        for k in 0..len {
                            let j = j_start + k;
                            let a = row_block[k];
                            let b = data[j * dim + i];
                            all_fast_ok &= sym_pair_fast_ok(a, b);
                            acc_i += a * v_block[k];
                            out_block[k] += b * v_i;
                        }
                    }
                    if !all_fast_ok {
                        validate_off_diag_block(data, dim, i, j_start, j_end)?;
                    }
                    out[i] += acc_i;
                }
            }
        }
        let mut quad = 0.0_f64;
        for i in 0..dim {
            if !out[i].is_finite() {
                return Err(AnalyticsError::NonFiniteResult(
                    "matrix-vector product is non-finite",
                ));
            }
            quad += v[i] * out[i];
        }
        if !quad.is_finite() {
            return Err(AnalyticsError::NonFiniteResult(
                "portfolio variance is non-finite",
            ));
        }
        Ok(quad)
    }
}

fn validate_returns(
    returns_row_major: &[f64],
    t_obs: usize,
    n_assets: usize,
    min_obs: usize,
) -> Result<(), AnalyticsError> {
    if t_obs < min_obs
        || n_assets == 0
        || n_assets.checked_mul(n_assets).is_none()
        || t_obs.checked_mul(n_assets) != Some(returns_row_major.len())
    {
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

/// Power of two that brings the largest standard deviation into `[0.5, 1)`.
///
/// The shrinkage intensity is a ratio of fourth powers of the returns, which overflow or vanish
/// long before the covariance does. Multiplying by a power of two is exact, so the intensity of
/// ordinary returns keeps every bit.
fn unit_vol_scale(sample: &CovarianceMatrix) -> f64 {
    let max_var = (0..sample.dim)
        .map(|i| sample.get(i, i))
        .fold(0.0_f64, f64::max);
    let (_, exponent) = libm::frexp(libm::sqrt(max_var));
    libm::ldexp(1.0, -exponent)
}

fn checked_intensity(kappa_over_t: f64, gamma_hat: f64) -> Result<f64, AnalyticsError> {
    let intensity = kappa_over_t / gamma_hat;
    if !gamma_hat.is_finite() || !intensity.is_finite() {
        return Err(AnalyticsError::NonFiniteResult(
            "shrinkage intensity is non-finite",
        ));
    }
    Ok(intensity.clamp(0.0, 1.0))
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

    // The estimators below use returns in units of `1 / scale`.
    let scale = unit_vol_scale(&sample_mle);
    let scaled_cov = |i: usize, j: usize| sample_mle.get(i, j) * scale * scale;
    let scaled_mu = mu * scale * scale;

    // Frobenius squared distance ||S - mu I||_F^2 using symmetric upper triangle.
    let mut gamma_hat = 0.0_f64;
    for i in 0..n_assets {
        let diag = scaled_cov(i, i) - scaled_mu;
        gamma_hat += diag * diag;
        for j in (i + 1)..n_assets {
            let off = scaled_cov(i, j);
            gamma_hat += 2.0 * (off * off);
        }
    }

    // Asymptotic variance estimator pi_hat = (1/T^2) * sum_t ||y_t y_t^T - S||_F^2 (upper triangle).
    let mut pi_sum = 0.0_f64;
    for obs in 0..t_obs {
        let row = &returns_row_major[obs * n_assets..(obs + 1) * n_assets];
        for i in 0..n_assets {
            let di = (row[i] - means[i]) * scale;
            let d_diag = di * di - scaled_cov(i, i);
            pi_sum += d_diag * d_diag;
            for j in (i + 1)..n_assets {
                let dj = (row[j] - means[j]) * scale;
                let d_off = di * dj - scaled_cov(i, j);
                pi_sum += 2.0 * (d_off * d_off);
            }
        }
    }
    let pi_hat = pi_sum / (t * t);

    let delta = if gamma_hat <= 0.0 {
        1.0
    } else {
        checked_intensity(pi_hat, gamma_hat)?
    };

    let mut shrunk = vec![0.0_f64; n_assets * n_assets];
    for i in 0..n_assets {
        shrunk[i * n_assets + i] = (1.0 - delta) * sample_mle.get(i, i) + delta * mu;
        for j in (i + 1)..n_assets {
            let v = (1.0 - delta) * sample_mle.get(i, j);
            shrunk[i * n_assets + j] = v;
            shrunk[j * n_assets + i] = v;
        }
    }
    let mat = CovarianceMatrix::from_flat(n_assets, shrunk)?;
    Ok((mat, delta))
}

/// Ledoit-Wolf shrinkage toward the constant-correlation target matrix `F` (ADR 0005 §4.1).
///
/// The shrinkage intensity is `max(0, min((pi - rho) / gamma / T, 1))` as derived in Ledoit & Wolf
/// (2004), "Honey, I Shrunk the Sample Covariance Matrix", including the covariance term `rho`
/// between the sample entries and the estimated target.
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
        target[i * n_assets + i] = sample_mle.get(i, i);
        for j in (i + 1)..n_assets {
            let v = r_bar * vols[i] * vols[j];
            target[i * n_assets + j] = v;
            target[j * n_assets + i] = v;
        }
    }

    // The estimators below use returns in units of `1 / scale`.
    let scale = unit_vol_scale(&sample_mle);
    let scaled_cov = |i: usize, j: usize| sample_mle.get(i, j) * scale * scale;
    let scaled_vols: Vec<f64> = vols.iter().map(|v| v * scale).collect();

    let mut gamma_hat = 0.0_f64;
    for i in 0..n_assets {
        // The target keeps the sample variances, so its diagonal adds nothing.
        for j in (i + 1)..n_assets {
            let d = scaled_cov(i, j) - target[i * n_assets + j] * scale * scale;
            gamma_hat += 2.0 * (d * d);
        }
    }

    // Estimators of Ledoit & Wolf (2004), Appendix B, all sharing the common 1/T factor:
    //   pi  = sum_ij AsyVar(s_ij)
    //   rho = sum_i pi_ii
    //       + sum_{i != j} (r_bar / 2) * (sqrt(s_jj/s_ii) * theta_ii,ij + sqrt(s_ii/s_jj) * theta_jj,ij)
    //   theta_kk,ij = (1/T) * sum_t ((y_kt - m_k)^2 - s_kk) * ((y_it - m_i) * (y_jt - m_j) - s_ij)
    // The diagonal of pi cancels against the diagonal of rho, so only i < j terms are accumulated.
    let t = t_obs as f64;
    let mut pi_off_sum = 0.0_f64;
    let mut rho_off_sum = 0.0_f64;
    let mut dev = vec![0.0_f64; n_assets];
    let mut rel_var_dev = vec![0.0_f64; n_assets];
    for obs in 0..t_obs {
        let row = &returns_row_major[obs * n_assets..(obs + 1) * n_assets];
        for i in 0..n_assets {
            let di = (row[i] - means[i]) * scale;
            let s_ii = scaled_cov(i, i);
            dev[i] = di;
            rel_var_dev[i] = (di * di - s_ii) / s_ii;
        }
        for i in 0..n_assets {
            for j in (i + 1)..n_assets {
                let d_off = dev[i] * dev[j] - scaled_cov(i, j);
                pi_off_sum += 2.0 * (d_off * d_off);
                // Uses sqrt(s_jj / s_ii) == vol_i * vol_j / s_ii.
                rho_off_sum +=
                    scaled_vols[i] * scaled_vols[j] * d_off * (rel_var_dev[i] + rel_var_dev[j]);
            }
        }
    }
    let kappa_over_t = (pi_off_sum - r_bar * rho_off_sum) / (t * t);

    // The target equals the sample matrix up to rounding when every pairwise correlation is the
    // same (always for N = 2): intensity is then irrelevant and reported as full shrinkage.
    let mut sample_sq = 0.0_f64;
    for i in 0..n_assets {
        for j in 0..n_assets {
            let s_ij = scaled_cov(i, j);
            sample_sq += s_ij * s_ij;
        }
    }
    let delta = if gamma_hat <= 1.0e-24 * sample_sq {
        1.0
    } else {
        checked_intensity(kappa_over_t, gamma_hat)?
    };

    let mut shrunk = vec![0.0_f64; n_assets * n_assets];
    for i in 0..n_assets {
        shrunk[i * n_assets + i] =
            (1.0 - delta) * sample_mle.get(i, i) + delta * target[i * n_assets + i];
        for j in (i + 1)..n_assets {
            let v = (1.0 - delta) * sample_mle.get(i, j) + delta * target[i * n_assets + j];
            shrunk[i * n_assets + j] = v;
            shrunk[j * n_assets + i] = v;
        }
    }
    let raw = CovarianceMatrix::from_flat(n_assets, shrunk)?;
    if target_pd && cholesky_lower_unchecked(&raw).is_ok() {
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
    mat.validate_matrix()?;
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
    // Store V^T in row-major so rotating eigenvector columns (p, q) operates on contiguous rows.
    let mut v_t = vec![0.0_f64; n * n];
    for i in 0..n {
        v_t[i * n + i] = 1.0;
    }

    // Scale-invariant Frobenius norm computed without intermediate overflow/underflow.
    let mut max_abs = 0.0_f64;
    for i in 0..n {
        for j in i..n {
            let abs_ij = a[i * n + j].abs();
            if abs_ij > max_abs {
                max_abs = abs_ij;
            }
        }
    }
    let frob_norm = if max_abs == 0.0 {
        0.0
    } else {
        let mut scaled_sq = 0.0_f64;
        for i in 0..n {
            let diag = a[i * n + i] / max_abs;
            scaled_sq += diag * diag;
            for j in (i + 1)..n {
                let off = a[i * n + j] / max_abs;
                scaled_sq += 2.0 * (off * off);
            }
        }
        max_abs * libm::sqrt(scaled_sq)
    };
    if !frob_norm.is_finite() {
        return Err(AnalyticsError::NonFiniteResult(
            "matrix norm overflowed in Jacobi PSD projection",
        ));
    }
    let tol = 1.0e-12 * frob_norm;
    let skip_tol = 1.0e-15 * frob_norm;

    let max_sweeps = 64_usize;
    let mut converged = false;
    for sweep in 0..=max_sweeps {
        let mut max_off = 0.0_f64;
        for i in 0..n {
            for j in (i + 1)..n {
                let val = a[i * n + j].abs();
                if val > max_off {
                    max_off = val;
                }
            }
        }
        if max_off <= tol {
            converged = true;
            break;
        }
        if sweep == max_sweeps {
            break;
        }

        for p in 0..(n - 1) {
            for q in (p + 1)..n {
                let apq = a[p * n + q];
                if apq.abs() <= skip_tol {
                    continue;
                }
                let app = a[p * n + p];
                let aqq = a[q * n + q];
                let tau = (aqq - app) / (2.0 * apq);
                let t = if tau.abs() > 1.0e16 {
                    0.5 / tau
                } else if tau >= 0.0 {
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

                let row_p = p * n;
                let row_q = q * n;
                for k in 0..n {
                    let vkp = v_t[row_p + k];
                    let vkq = v_t[row_q + k];
                    v_t[row_p + k] = c * vkp - s * vkq;
                    v_t[row_q + k] = s * vkp + c * vkq;
                }
            }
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
    for (k, &dk) in d.iter().enumerate() {
        let row = &v_t[k * n..(k + 1) * n];
        for i in 0..n {
            let w = dk * row[i];
            let out_row = &mut reconstructed[i * n..(i + 1) * n];
            for j in i..n {
                out_row[j] += w * row[j];
            }
        }
    }
    for i in 0..n {
        for j in (i + 1)..n {
            reconstructed[j * n + i] = reconstructed[i * n + j];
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
    mat.validate_matrix()?;
    cholesky_lower_unchecked(mat)
}

/// Computes exact Cholesky factorization `Sigma = L * L^T` assuming `mat.validate_matrix()` already passed.
pub(crate) fn cholesky_lower_unchecked(mat: &CovarianceMatrix) -> Result<Vec<f64>, AnalyticsError> {
    let n = mat.dim;
    let mut lower = vec![0.0_f64; n * n];
    for i in 0..n {
        for j in 0..=i {
            let mut sum = mat.data[i * n + j];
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
