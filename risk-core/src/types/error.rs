//! Operational and configuration error types for `risk-core`.

use thiserror::Error;

use super::ids::ScopeKey;

/// Typed operational/configuration errors returned by `risk-core`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum RiskError {
    /// Invalid configuration parameters (e.g. non-convex tiers, `band_bps >= 10_000`,
    /// or `(AllOrdersFilled, RestingFeesIncluded)`).
    #[error("invalid risk configuration: {0}")]
    InvalidConfig(&'static str),

    /// Invalid runtime input passed to a helper or view.
    #[error("invalid input: {0}")]
    InvalidInput(&'static str),

    /// Checked integer or decimal arithmetic overflowed.
    #[error("checked arithmetic overflow")]
    ArithmeticOverflow,

    /// Host exposure or market-data query failed.
    #[error("host view error: {0}")]
    HostView(String),

    /// Fee model evaluation failed.
    #[error("fee model error: {0}")]
    FeeModel(String),

    /// Margin oracle evaluation failed.
    #[error("margin oracle error: {0}")]
    MarginOracle(String),

    /// `ScopeOrderLedger` reconciliation differed from host resting order count.
    #[error("scope order reconciliation mismatch on {scope:?}: ledger={ledger}, host={host}")]
    ReconciliationMismatch {
        /// Mismatched scope key.
        scope: ScopeKey,
        /// Count recorded by `ScopeOrderLedger`.
        ledger: u32,
        /// Authoritative count reported by host.
        host: u32,
    },

    /// Referenced order or hold could not be found.
    #[error("order {0} not found in admission state")]
    OrderNotFound(u64),
}
