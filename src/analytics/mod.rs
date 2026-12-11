//! Deterministic quantitative & tail-risk analytics (`feature = "analytics"`,
//! ADR 0001 & ADR 0005 §4).
//!
//! All floating-point code in `risk-rs` is strictly confined to this module with
//! `#![allow(clippy::float_arithmetic)]`, routes every transcendental function
//! through pinned `libm`, bans `f64::mul_add` (FMA) and non-deterministic parallel
//! reductions, and uses fixed-order scalar iteration with caller-seeded PRNGs.

#![allow(clippy::float_arithmetic)]

pub mod cov;
pub mod rng;
pub mod sizing;
pub mod tail;
pub mod var;

pub use cov::{
    CovarianceMatrix, cholesky_lower, ewma_covariance, ledoit_wolf_constant_correlation,
    ledoit_wolf_scaled_identity, project_psd_jacobi, sample_covariance,
};
pub use rng::{SplitMix64, Xoshiro256PlusPlus};
pub use sizing::{kelly_weights, risk_parity_weights, volatility_target_scale};
pub use tail::{DrawdownMetrics, GpdFit, compute_drawdown_metrics, evt_var_es, fit_gpd_pot};
pub use var::{
    EmpiricalTailReport, FullRevalPricer, ParametricVarReport, cornish_fisher_var,
    filtered_historical_var_es, historical_var_es, monte_carlo_var_es, norm_inv_cdf, norm_pdf,
    parametric_var_es,
};

use thiserror::Error;

/// Typed errors returned by deterministic `analytics` risk estimators.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AnalyticsError {
    /// Input arrays, confidence levels, or horizons violate domain constraints.
    #[error("invalid analytics input: {0}")]
    InvalidInput(&'static str),

    /// Covariance matrix is not symmetric positive-definite.
    #[error("matrix is not positive-definite: {0}")]
    NotPositiveDefinite(&'static str),

    /// Cornish-Fisher skew/kurtosis parameters lie outside Maillard's strict monotonicity region.
    #[error("Cornish-Fisher quantile expansion is non-monotone for supplied skew/kurtosis")]
    NonMonotoneExpansion,

    /// Iterative solver (e.g., Jacobi PSD projection or risk parity) failed to converge.
    #[error("iterative analytics solver did not converge: {0}")]
    ConvergenceFailed(&'static str),

    /// Calculation yielded non-finite (`NaN` or `Inf`) floating-point values.
    #[error("non-finite analytics result: {0}")]
    NonFiniteResult(&'static str),
}
