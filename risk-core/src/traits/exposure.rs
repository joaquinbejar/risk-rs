//! Read-only host exposure and market-data interfaces.

use super::liquidation::LiquidationPriceSource;
use crate::types::{
    AccountId, InstrumentId, IsolatedMargin, PoolId, PositionEntry, ReferenceQuote, RiskError,
    ScopeKey,
};

const POOL_UNSUPPORTED: RiskError =
    RiskError::InvalidInput("account exposure view has no figures for this collateral pool");

const ISOLATED_UNSUPPORTED: RiskError =
    RiskError::InvalidInput("account exposure view has no figures for isolated positions");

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

    /// Available cash of `account` in `pool`, in cash quanta of that pool.
    ///
    /// By default the single figure of the account belongs to the default pool, and any other
    /// pool is an error.
    fn pool_cash_quanta(&self, account: AccountId, pool: PoolId) -> Result<i128, RiskError> {
        if pool.is_default() {
            self.cash_quanta(account)
        } else {
            Err(POOL_UNSUPPORTED)
        }
    }

    /// Collateral of `account` in `pool`, in cash quanta of that pool (see
    /// [`AccountExposureView::pool_cash_quanta`] for the default).
    fn pool_collateral_quanta(&self, account: AccountId, pool: PoolId) -> Result<i128, RiskError> {
        if pool.is_default() {
            self.collateral_quanta(account)
        } else {
            Err(POOL_UNSUPPORTED)
        }
    }

    /// Open positions of `account` backed by `pool`, and no others (see
    /// [`AccountExposureView::pool_cash_quanta`] for the default).
    fn pool_open_positions(
        &self,
        account: AccountId,
        pool: PoolId,
    ) -> Result<&[PositionEntry], RiskError> {
        if pool.is_default() {
            self.open_positions(account)
        } else {
            Err(POOL_UNSUPPORTED)
        }
    }

    /// Balance and position of an instrument in an isolated margin mode. By default, an error.
    ///
    /// The host keeps these figures apart: the cash, collateral and positions of the pool must
    /// not include them, neither the assigned margin nor the unrealized profit.
    /// [`AccountExposureView::position_lots`] does report the position.
    fn isolated_margin(
        &self,
        account: AccountId,
        instrument: InstrumentId,
    ) -> Result<IsolatedMargin, RiskError> {
        let _ = (account, instrument);
        Err(ISOLATED_UNSUPPORTED)
    }

    /// Source of the liquidation prices for `ScopeLimits::min_liquidation_distance_bps`.
    ///
    /// With that limit and without a source, every price is unknown. Without the limit this is
    /// not called.
    fn liquidation_prices(&self) -> Option<&dyn LiquidationPriceSource> {
        None
    }
}

/// Read-only host view for strategy-, underlying-, account-, and firm-level positions
/// and notionals (ADR 0004 §1).
///
/// With several collateral pools, monetary figures are in the asset and quantum of the default
/// pool: a host that adds pools with other units values them before returning the sum.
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
