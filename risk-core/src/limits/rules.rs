//! Scope threshold definitions and compiled 6-level hierarchical risk rules.

use super::market_state::MarketState;
use super::open_orders::OpenOrderLimit;
use super::reference_prices::ReferencePriceLimits;
use crate::rate_limit::OtrConfig;
use crate::types::{KillSwitchMode, RiskError, ScopeKey, TimestampNs};

/// Per-order and per-scope thresholds assignable at any level of the 6-level hierarchy.
///
/// Contains NO override flag so child scopes can never relax stricter parent limits (**I6**).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ScopeLimits {
    /// Operational mode at this scope.
    pub kill_switch: KillSwitchMode,
    /// Per-order scalar limits (`min`-composed down the hierarchy).
    pub max_order_qty: Option<u64>,
    /// Maximum single-order notional in quote quanta (`min`-composed).
    pub max_order_notional: Option<u128>,
    /// Price band deviation limit around reference price in basis points (`< 10_000`, `min`-composed).
    pub price_band_bps: Option<u32>,
    /// Maximum allowed market-data age in nanoseconds (`min`-composed).
    pub max_md_age_ns: Option<u64>,
    /// Scope-aggregated thresholds (checked independently per scope against that scope's totals).
    pub aggregates: ScopeAggregateThresholds,
    /// Optional OTR cap for non-exempt messages at this scope.
    pub otr: Option<OtrConfig>,
    /// When `true`, all non-cancel orders at this scope are blocked unless allowlisted.
    pub restricted: bool,
    /// Separate limits against the oracle and mark prices (each one `min`-composed).
    #[cfg_attr(feature = "serde", serde(default))]
    pub reference_prices: ReferencePriceLimits,
    /// Minimum distance, in basis points of the mark, between the mark and the liquidation price
    /// of every position that backs or shares collateral with the order (the largest one of the
    /// hierarchy applies). `Some(0)` only asks that no position ends beyond its liquidation
    /// price. It needs [`AdmissionGate`](crate::AdmissionGate) and a
    /// [`LiquidationPriceSource`](crate::LiquidationPriceSource).
    #[cfg_attr(feature = "serde", serde(default))]
    pub min_liquidation_distance_bps: Option<u32>,
}

impl ScopeLimits {
    /// Validates static configuration invariants (e.g. `price_band_bps < 10_000`).
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] if `price_band_bps` or a band of
    /// `reference_prices` is `10_000` or more.
    pub const fn validate(&self) -> Result<(), RiskError> {
        if let Some(band) = self.price_band_bps
            && band >= 10_000
        {
            return Err(RiskError::InvalidConfig(
                "price_band_bps must be strictly less than 10_000",
            ));
        }
        self.reference_prices.validate()
    }

    /// Returns `true` if this scope declares at least one scope-aggregated limit.
    #[must_use]
    pub const fn has_aggregates(&self) -> bool {
        self.aggregates.max_open_orders.is_some()
            || self.aggregates.max_position_abs.is_some()
            || self.aggregates.max_gross_notional.is_some()
            || self.aggregates.max_net_notional.is_some()
            || self.aggregates.max_leverage_bps.is_some()
            || self.aggregates.open_order_limit.is_some()
            || self.otr.is_some()
    }
}

/// Exposure thresholds evaluated against a specific scope's own aggregated state
/// rather than merged with `min` across levels (Codex #5, ADR 0004 §1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ScopeAggregateThresholds {
    /// Maximum concurrent resting orders allowed across this scope.
    pub max_open_orders: Option<u32>,
    /// Maximum absolute signed position on the target instrument within this scope.
    pub max_position_abs: Option<i128>,
    /// Maximum gross notional across all positions in this scope (quote quanta).
    pub max_gross_notional: Option<u128>,
    /// Maximum absolute net notional across all positions in this scope (quote quanta).
    pub max_net_notional: Option<u128>,
    /// Maximum leverage ratio in basis points (`10_000 == 1.0x`, `50_000 == 5.0x`).
    pub max_leverage_bps: Option<u32>,
    /// Volume dependent open order limit with a threshold for protective orders. Applies
    /// together with `max_open_orders` when both are set.
    #[cfg_attr(feature = "serde", serde(default))]
    pub open_order_limit: Option<OpenOrderLimit>,
}

impl ScopeAggregateThresholds {
    /// Returns `true` if any threshold compares a sum of monetary amounts.
    #[inline]
    #[must_use]
    pub const fn has_monetary_limit(&self) -> bool {
        self.max_gross_notional.is_some()
            || self.max_net_notional.is_some()
            || self.max_leverage_bps.is_some()
    }
}

/// Scalar limits merged by `min` / `stricter` along a 6-level `RiskContext` chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct EffectiveOrderRule {
    /// Stricter `KillSwitchMode` across all 6 scopes.
    pub kill_switch: KillSwitchMode,
    /// Tightest `max_order_qty`.
    pub max_order_qty: Option<u64>,
    /// Tightest `max_order_notional`.
    pub max_order_notional: Option<u128>,
    /// Tightest `price_band_bps`.
    pub price_band_bps: Option<u32>,
    /// Tightest `max_md_age_ns`.
    pub max_md_age_ns: Option<u64>,
    /// True if any parent/instrument scope marked `restricted`.
    pub restricted: bool,
    /// Tightest value of each oracle and mark price limit.
    #[cfg_attr(feature = "serde", serde(default))]
    pub reference_prices: ReferencePriceLimits,
    /// Reduce-only causes and rule expiry of the instrument.
    #[cfg_attr(feature = "serde", serde(default))]
    pub market: MarketState,
    /// Largest `min_liquidation_distance_bps`.
    #[cfg_attr(feature = "serde", serde(default))]
    pub min_liquidation_distance_bps: Option<u32>,
}

#[inline]
pub(super) const fn min_opt_u64(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if x < y { x } else { y }),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

#[inline]
const fn min_opt_u128(a: Option<u128>, b: Option<u128>) -> Option<u128> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if x < y { x } else { y }),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

#[inline]
pub(super) const fn min_opt_u32(a: Option<u32>, b: Option<u32>) -> Option<u32> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if x < y { x } else { y }),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

#[inline]
const fn max_opt_u32(a: Option<u32>, b: Option<u32>) -> Option<u32> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if x > y { x } else { y }),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

impl EffectiveOrderRule {
    /// Merges a scope's scalar controls into `self` using `min` / `stricter` (**I6**).
    #[inline]
    pub const fn merge_scope(&mut self, scope: &ScopeLimits) {
        self.kill_switch = self.kill_switch.stricter(scope.kill_switch);
        self.max_order_qty = min_opt_u64(self.max_order_qty, scope.max_order_qty);
        self.max_order_notional = min_opt_u128(self.max_order_notional, scope.max_order_notional);
        self.price_band_bps = min_opt_u32(self.price_band_bps, scope.price_band_bps);
        self.max_md_age_ns = min_opt_u64(self.max_md_age_ns, scope.max_md_age_ns);
        self.restricted |= scope.restricted;
        self.reference_prices = self.reference_prices.stricter(scope.reference_prices);
        self.min_liquidation_distance_bps = max_opt_u32(
            self.min_liquidation_distance_bps,
            scope.min_liquidation_distance_bps,
        );
    }

    /// Mode in force at `now`: the stricter of the kill switch and the market causes.
    #[inline]
    #[must_use]
    pub const fn mode_at(&self, now: TimestampNs) -> KillSwitchMode {
        self.kill_switch.stricter(self.market.mode(now))
    }
}

/// Stack-allocated list of up to 6 `(ScopeKey, ScopeAggregateThresholds, Option<OtrConfig>)` entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopeThresholdList {
    entries: [(ScopeKey, ScopeAggregateThresholds, Option<OtrConfig>); 6],
    len: usize,
}

impl Default for ScopeThresholdList {
    fn default() -> Self {
        let dummy = (ScopeKey::Global, ScopeAggregateThresholds::default(), None);
        Self {
            entries: [dummy; 6],
            len: 0,
        }
    }
}

impl ScopeThresholdList {
    /// Appends a scope's aggregate thresholds and OTR rule if present.
    #[inline]
    pub fn push(
        &mut self,
        key: ScopeKey,
        thresholds: ScopeAggregateThresholds,
        otr: Option<OtrConfig>,
    ) {
        if self.len < 6 {
            self.entries[self.len] = (key, thresholds, otr);
            self.len += 1;
        }
    }

    /// Returns active scope threshold entries as a stack slice.
    #[inline]
    #[must_use]
    pub fn as_slice(&self) -> &[(ScopeKey, ScopeAggregateThresholds, Option<OtrConfig>)] {
        &self.entries[..self.len]
    }
}

/// Compiled 6-level hierarchical risk rule (`Copy`, zero heap allocation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CompiledScopeRule {
    /// Merged scalar controls along the hierarchy.
    pub scalar: EffectiveOrderRule,
    /// Per-scope aggregate thresholds evaluated individually per scope.
    pub aggregates: ScopeThresholdList,
    /// Gate configuration epoch when this rule was compiled.
    pub epoch: u64,
}
