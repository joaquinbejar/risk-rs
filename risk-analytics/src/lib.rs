//! Deterministic quantitative & tail-risk analytics (ADR 0001 & ADR 0005 §4).
//!
//! All floating-point code is isolated in `risk-analytics`, routes every
//! transcendental function through pinned `libm`, bans `f64::mul_add` (FMA)
//! and non-deterministic parallel reductions, and uses fixed-order scalar
//! iteration with caller-seeded PRNGs.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod cov;
pub mod error;
pub mod prelude;
pub mod reval;
pub mod rng;
pub mod sizing;
pub mod tail;
pub mod var;

pub use cov::{
    CovarianceMatrix, cholesky_lower, ewma_covariance, ledoit_wolf_constant_correlation,
    ledoit_wolf_scaled_identity, project_psd_jacobi, sample_covariance,
};
pub use error::AnalyticsError;
pub use reval::{
    AggregateRevalPricer, FullRevalTailReport, PositionRevalPricer, RevalPortfolio, RevalPosition,
    filtered_historical_full_reval_var_es, historical_full_reval_var_es,
};
pub use rng::{SplitMix64, Xoshiro256PlusPlus};
pub use sizing::{kelly_weights, risk_parity_weights, volatility_target_scale};
pub use tail::{DrawdownMetrics, GpdFit, compute_drawdown_metrics, evt_var_es, fit_gpd_pot};
pub use var::{
    EmpiricalTailReport, FHS_DEFAULT_WARMUP_OBS, FullRevalPricer, ParametricVarReport,
    cornish_fisher_var, filtered_historical_returns, filtered_historical_var_es,
    filtered_historical_var_es_with_warmup, historical_var_es, monte_carlo_var_es, norm_inv_cdf,
    norm_pdf, parametric_var_es,
};
