//! Transactional admission gate (`reserve / resize / commit / rollback / release`),
//! move-only [`AdmissionHold`], single-mint [`PrivilegedCap`], `PendingCancel` invariant,
//! and short-option buyback policies (ADR 0003 & ADR 0004).
//!
//! Uses `O(1)` open-addressing hash tables (zero `HashMap`, zero allocations for
//! arbitrary `OrderId`/`AccountId`/`InstrumentId` within capacity), intrusive
//! per-account order/pending/line lists, `free_slots` slab allocators, and cached
//! per-instrument line aggregates for `O(1)` incremental admission (**I10**).

mod config;
mod engine;
mod exposure_query;
mod funding;
mod gate;
mod gate_eval;
mod gate_lifecycle;
mod gate_pools;
mod isolated;
mod leverage;
mod liquidation;
mod open_interest;
mod open_order_class;
mod pending_ledger;
mod pools;
mod slot_table;
mod tokens;

#[cfg(test)]
mod tests;

pub use config::AdmissionGateConfig;
pub use engine::AdmissionEngine;
pub use exposure_query::ExposureAddingOrder;
pub use funding::FundingBook;
pub use gate::AdmissionGate;
pub use gate_lifecycle::CommitOutcome;
pub use isolated::BucketMargin;
pub use open_interest::{
    AccountOpenInterestCapacity, OpenInterestBook, OpenInterestConfig, OpenInterestData,
    OpenInterestSource, OpenInterestUnit, OpenInterestUsage,
};
pub use tokens::{AdmissionHold, HoldToken, PrivilegedCap, ReplayToken};
