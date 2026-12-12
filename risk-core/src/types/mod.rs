//! Core primitive identifiers, order/account snapshots, policy enums, and error types
//! for `risk-core`.

pub mod enums;
pub mod error;
pub mod ids;
pub mod orders;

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
    RiskContext,
};
