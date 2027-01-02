//! Read-only host interfaces, margin oracle trait, and relative-to-limit `FeeModel`
//! contracts.

mod exposure;
mod fee;
mod liquidation;
mod oracle;

pub use exposure::{AccountExposureView, PriceSource, ScopeExposureView};
pub(crate) use fee::quantize_fee_quanta;
pub use fee::{
    FeeModel, FeeScheduleIdentity, ProportionalFeeModel, UnderlyingCappedFeeModel, ZeroFeeModel,
};
pub use liquidation::{LiquidationPrice, LiquidationPriceSource, LiquidationQuery};
pub use oracle::{MarginOracle, MarginQuery, MarginResult, RestingOrderExposure};
