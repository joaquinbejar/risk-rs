//! Fast stateless `PreTradeGate` (`v0.1.0` compatible + `resting_reducing`) and
//! 6-level `HierarchicalGate` (ADR 0004).

pub mod hierarchical;
pub mod pre_trade;
pub mod reducing;

pub use hierarchical::HierarchicalGate;
pub use pre_trade::PreTradeGate;
pub use reducing::{is_per_instrument_reducing, is_risk_reducing_input};
