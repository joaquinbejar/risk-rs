//! Read-only host exposure and market-data interfaces.

use crate::types::{AccountId, InstrumentId, PositionEntry, ReferenceQuote, RiskError, ScopeKey};

/// Read-only host balance and position interface (ADR 0002, ADR 0003).
///
/// `risk-core` never duplicates authoritative balances or fills into a shadow ledger.
pub trait AccountExposureView {
    /// Available quote cash in cash quanta (signed; negative indicates debt).
    fn cash_quanta(&self, account: AccountId) -> Result<i128, RiskError>;

    /// Total equity/collateral valuation in cash quanta.
    fn collateral_quanta(&self, account: AccountId) -> Result<i128, RiskError>;

    /// Base asset balance in base quanta (spot inventory).
    fn base_quanta(&self, account: AccountId, asset: u64) -> Result<i128, RiskError>;

    /// Signed position in lots for `(account, instrument)`.
    fn position_lots(&self, account: AccountId, instrument: InstrumentId)
    -> Result<i64, RiskError>;

    /// Signed cost basis in cash quanta for `(account, instrument)`.
    fn basis_quanta(&self, account: AccountId, instrument: InstrumentId)
    -> Result<i128, RiskError>;

    /// Active open positions and derivative terms for `account`.
    fn open_positions(&self, account: AccountId) -> Result<&[PositionEntry], RiskError>;
}

/// Read-only host view for strategy-, underlying-, account-, and firm-level positions
/// and notionals (ADR 0004 §1).
pub trait ScopeExposureView {
    /// Signed position in lots attributed to `(scope, instrument)`.
    fn scope_position_lots(
        &self,
        scope: ScopeKey,
        instrument: InstrumentId,
    ) -> Result<i64, RiskError>;

    /// Gross notional across all positions in `scope` (quote quanta).
    fn scope_gross_notional(&self, scope: ScopeKey) -> Result<i128, RiskError>;

    /// Signed net notional across all positions in `scope` (quote quanta).
    fn scope_net_notional(&self, scope: ScopeKey) -> Result<i128, RiskError>;

    /// Total equity in `scope` for leverage checks (returns `None` if leverage cap is unused).
    fn scope_equity_quanta(&self, scope: ScopeKey) -> Result<Option<i128>, RiskError>;
}

/// Freshness-aware market reference price source.
pub trait PriceSource {
    /// Returns the latest quote for `instrument`, or `None` if unavailable.
    fn quote(&self, instrument: InstrumentId) -> Option<ReferenceQuote>;
}
