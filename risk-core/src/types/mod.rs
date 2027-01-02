//! Core primitive identifiers, order/account snapshots, policy enums, and error types
//! for `risk-core`.

mod enums;
mod error;
mod ids;
mod orders;
mod pool;

pub use enums::{
    FeeTreatment, FillSubsetSemantics, InstrumentKind, KillSwitchActionFilter, KillSwitchMode,
    OptionBuybackPolicy, PrivilegedOrigin, RejectReason, RiskVerdict, SellFeeBound, Side,
    StrictCashDefaultPolicy,
};
pub use error::RiskError;
pub use ids::{
    AccountId, AssetId, InstrumentId, OrderId, ScopeKey, StrategyId, TimestampNs, UnderlyingId,
    VenueId,
};
pub use orders::{
    NewOrderInput, OrderCheckInput, OrderLimits, OrderShape, PositionEntry, ReferenceQuote,
    RiskContext, TimedPrice,
};
pub use pool::{CollateralPool, PoolId, PoolValuation};
