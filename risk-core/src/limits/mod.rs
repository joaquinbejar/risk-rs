//! Hierarchical limits, scalar vs scope-aggregated rules, price bands/LULD,
//! admission-owned `ScopeOrderLedger`, and short-locate borrow tracking (ADR 0004).

mod borrow;
mod checks;
mod ledger;
mod luld;
mod market_state;
mod rules;
mod slot_map;

pub use borrow::BorrowTracker;
pub use checks::{
    check_account_position_limit, check_price_band_and_freshness, compute_order_notional,
    compute_order_notional_with_ref, effective_order_notional_price,
};
pub use ledger::ScopeOrderLedger;
pub use luld::LuldBreaker;
pub use market_state::{MarketState, ReduceOnlyCause, ReduceOnlyCauses};
pub use rules::{
    CompiledScopeRule, EffectiveOrderRule, ScopeAggregateThresholds, ScopeLimits,
    ScopeThresholdList,
};
pub(crate) use slot_map::SlotMap;
