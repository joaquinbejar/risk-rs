//! Exact $O(1)$ / $O(S)$ incremental admission aggregates ("Fast Exact Path",
//! ADR 0002 §2 & ADR 0003 §4) with `2^126` overflow immunity and transparent
//! fallback to [`MarginOracle`](crate::MarginOracle).

mod avl;
mod cache;
mod funding;
mod kway;
mod leverage;
mod line_table;
mod rate;
mod sample_sort;
mod scenario;
mod tiers;

#[cfg(test)]
mod tests;

pub use cache::IncrementalAccountCache;
pub use funding::{FundingTerms, InstrumentFunding};
pub use leverage::InstrumentLeverage;
pub use rate::{Leverage, MAX_COMMON_RATE_DENOMINATOR, MarginRate, RationalMarginTier};
pub use scenario::{DenseScenarioCache, DenseScenarioConfig};
pub use tiers::{
    CacheStats, LinearMarginTier, LinearTierTable, compute_order_risk_terms,
    per_lot_mark_delta_and_principal,
};
