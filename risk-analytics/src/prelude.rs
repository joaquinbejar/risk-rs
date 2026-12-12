//! Minimal prelude for `risk-analytics`.

pub use crate::cov::{
    CovarianceMatrix, cholesky_lower, ewma_covariance, ledoit_wolf_constant_correlation,
    ledoit_wolf_scaled_identity, project_psd_jacobi, sample_covariance,
};
pub use crate::error::AnalyticsError;
pub use crate::rng::{SplitMix64, Xoshiro256PlusPlus};
pub use crate::sizing::{kelly_weights, risk_parity_weights, volatility_target_scale};
pub use crate::tail::{DrawdownMetrics, GpdFit, compute_drawdown_metrics, evt_var_es, fit_gpd_pot};
pub use crate::var::{
    EmpiricalTailReport, FullRevalPricer, ParametricVarReport, cornish_fisher_var,
    filtered_historical_var_es, historical_var_es, monte_carlo_var_es, norm_inv_cdf, norm_pdf,
    parametric_var_es,
};
