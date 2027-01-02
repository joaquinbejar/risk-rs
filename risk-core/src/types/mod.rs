//! Core primitive identifiers, order/account snapshots, policy enums, and error types
//! for `risk-core`.

mod enums;
mod error;
mod funding;
mod ids;
mod margin_mode;
mod orders;
mod pool;

pub use enums::{
    FeeTreatment, FillSubsetSemantics, InstrumentKind, KillSwitchActionFilter, KillSwitchMode,
    OptionBuybackPolicy, PrivilegedOrigin, RejectReason, RiskVerdict, SellFeeBound, Side,
    StrictCashDefaultPolicy,
};
pub use error::RiskError;
pub use funding::{
    FundingConfig, FundingData, FundingPaid, FundingPaidLimit, FundingPaidMode, FundingPayment,
    FundingRate,
};
pub use ids::{
    AccountId, AssetId, InstrumentId, OrderId, ScopeKey, StrategyId, TimestampNs, UnderlyingId,
    VenueId,
};
pub use margin_mode::{IsolatedFill, IsolatedMargin, IsolatedSettlement, MarginBucket, MarginMode};
pub use orders::{
    NewOrderInput, OrderCheckInput, OrderLimits, OrderShape, PositionEntry, ReferenceQuote,
    RiskContext, TimedPrice,
};
pub use pool::{CollateralPool, PoolId, PoolValuation};
