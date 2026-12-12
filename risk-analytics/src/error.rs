//! Typed error definitions for deterministic `risk-analytics` estimators.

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
