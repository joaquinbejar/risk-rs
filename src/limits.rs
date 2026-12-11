//! Hierarchical limits, scalar vs scope-aggregated rules, price bands/LULD,
//! admission-owned `ScopeOrderLedger`, and short-locate borrow tracking (ADR 0004).

use std::collections::BTreeMap;

use crate::rate_limit::{OtrConfig, check_otr};
use crate::traits::AccountExposureView;
use crate::types::{
    AccountId, AssetId, KillSwitchMode, NewOrderInput, ReferenceQuote, RejectReason, RiskError,
    ScopeKey, Side, TimestampNs,
};

const BPS_SCALE: u128 = 10_000;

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
}

impl ScopeLimits {
    /// Validates static configuration invariants (e.g. `price_band_bps < 10_000`).
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] if `price_band_bps >= 10_000`.
    pub const fn validate(&self) -> Result<(), RiskError> {
        if let Some(band) = self.price_band_bps {
            if band >= 10_000 {
                return Err(RiskError::InvalidConfig(
                    "price_band_bps must be strictly less than 10_000",
                ));
            }
        }
        Ok(())
    }

    /// Returns `true` if this scope declares at least one scope-aggregated limit.
    #[must_use]
    pub const fn has_aggregates(&self) -> bool {
        self.aggregates.max_open_orders.is_some()
            || self.aggregates.max_position_abs.is_some()
            || self.aggregates.max_gross_notional.is_some()
            || self.aggregates.max_net_notional.is_some()
            || self.aggregates.max_leverage_bps.is_some()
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
}

#[inline]
const fn min_opt_u64(a: Option<u64>, b: Option<u64>) -> Option<u64> {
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
const fn min_opt_u32(a: Option<u32>, b: Option<u32>) -> Option<u32> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if x < y { x } else { y }),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
struct ScopeOrderStats {
    open_orders: u32,
    order_messages: u64,
    fills: u64,
}

/// Admission-owned per-scope counter of live open orders and OTR telemetry (**I11**).
///
/// Stores zero shadow positions or notional books (those remain strictly in host
/// [`ScopeExposureView`](crate::ScopeExposureView) per ADR 0002 §3).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ScopeOrderLedger {
    scopes: BTreeMap<ScopeKey, ScopeOrderStats>,
}

impl ScopeOrderLedger {
    /// Creates an empty ledger.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            scopes: BTreeMap::new(),
        }
    }

    /// Pre-registers a scope entry so subsequent commits/fills perform zero heap allocations.
    pub fn register_scope(&mut self, scope: ScopeKey) {
        self.scopes.entry(scope).or_default();
    }

    /// Returns current open order count in `scope`.
    #[inline]
    #[must_use]
    pub fn open_orders(&self, scope: ScopeKey) -> u32 {
        self.scopes.get(&scope).map_or(0, |s| s.open_orders)
    }

    /// Returns `(order_messages, fills)` in `scope` for OTR checks.
    #[inline]
    #[must_use]
    pub fn otr_stats(&self, scope: ScopeKey) -> (u64, u64) {
        self.scopes
            .get(&scope)
            .map_or((0, 0), |s| (s.order_messages, s.fills))
    }

    /// Evaluates whether adding a new open order violates `max_open_orders` or `otr` on `scope`.
    #[inline]
    pub fn check_scope(
        &self,
        scope: ScopeKey,
        max_open_orders: Option<u32>,
        otr: Option<&OtrConfig>,
        is_cancel: bool,
        is_reduce_only: bool,
    ) -> Result<(), RejectReason> {
        let stats = self.scopes.get(&scope).copied().unwrap_or_default();
        if !is_cancel && max_open_orders.is_some_and(|max| stats.open_orders >= max) {
            return Err(RejectReason::MaxOpenOrdersExceeded);
        }
        if let Some(otr_cfg) = otr {
            if !check_otr(
                stats.order_messages,
                stats.fills,
                otr_cfg,
                is_cancel,
                is_reduce_only,
            ) {
                return Err(RejectReason::OtrLimitExceeded);
            }
        }
        Ok(())
    }

    /// Increments open orders and order messages across all scopes in `chain`.
    pub fn record_commit(&mut self, chain: &[ScopeKey; 6]) {
        for &scope in chain {
            let entry = self.scopes.entry(scope).or_default();
            entry.open_orders = entry.open_orders.saturating_add(1);
            entry.order_messages = entry.order_messages.saturating_add(1);
        }
    }

    /// Records a message (e.g., replace/resize) without changing open order count.
    pub fn record_message(&mut self, chain: &[ScopeKey; 6]) {
        for &scope in chain {
            let entry = self.scopes.entry(scope).or_default();
            entry.order_messages = entry.order_messages.saturating_add(1);
        }
    }

    /// Records a fill against all scopes in `chain`.
    pub fn record_fill(&mut self, chain: &[ScopeKey; 6]) {
        for &scope in chain {
            let entry = self.scopes.entry(scope).or_default();
            entry.fills = entry.fills.saturating_add(1);
        }
    }

    /// Decrements open orders across all scopes in `chain` when an order reaches terminal state.
    pub fn record_release(&mut self, chain: &[ScopeKey; 6]) {
        for &scope in chain {
            if let Some(entry) = self.scopes.get_mut(&scope) {
                entry.open_orders = entry.open_orders.saturating_sub(1);
            }
        }
    }

    /// Verifies that `ScopeOrderLedger` open-order counts match host authoritative counts (**I11**).
    ///
    /// # Errors
    /// Returns [`RiskError::ReconciliationMismatch`] on the first scope mismatch.
    pub fn reconcile_scope_orders(&self, host_counts: &[(ScopeKey, u32)]) -> Result<(), RiskError> {
        for &(scope, host) in host_counts {
            let ledger = self.open_orders(scope);
            if ledger != host {
                return Err(RiskError::ReconciliationMismatch {
                    scope,
                    ledger,
                    host,
                });
            }
        }
        Ok(())
    }
}

/// Checks market-data freshness and fat-finger price bands using zero-division
/// `u128` cross-multiplication (**I8**, ADR 0004 §4).
///
/// # Errors
/// Returns [`RejectReason`] if market data is look-ahead, stale, invalid, or outside `band_bps`.
pub fn check_price_band_and_freshness(
    side: Side,
    limit_price_ticks: u128,
    quote: &ReferenceQuote,
    now: TimestampNs,
    max_md_age_ns: Option<u64>,
    band_bps: Option<u32>,
) -> Result<(), RejectReason> {
    if quote.timestamp.0 > now.0 {
        return Err(RejectReason::LookAheadMarketData);
    }
    if let Some(max_age) = max_md_age_ns {
        if now.0 - quote.timestamp.0 > max_age {
            return Err(RejectReason::StaleMarketData);
        }
    }
    let Some(band) = band_bps else {
        return Ok(());
    };
    if band >= 10_000 {
        return Err(RejectReason::InvalidState);
    }
    let ref_price = quote.mark_ticks.unwrap_or(quote.index_ticks);
    if ref_price == 0 {
        return Err(RejectReason::PriceBandExceeded);
    }
    let lhs = limit_price_ticks
        .checked_mul(BPS_SCALE)
        .ok_or(RejectReason::ArithmeticOverflow)?;
    let band_u128 = u128::from(band);
    match side {
        Side::Buy => {
            let max_allowed = ref_price
                .checked_mul(BPS_SCALE + band_u128)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            if lhs > max_allowed {
                return Err(RejectReason::PriceBandExceeded);
            }
        }
        Side::Sell => {
            let min_allowed = ref_price
                .checked_mul(BPS_SCALE - band_u128)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            if lhs < min_allowed {
                return Err(RejectReason::PriceBandExceeded);
            }
        }
    }
    Ok(())
}

/// Limit-Up / Limit-Down (LULD) volatility circuit breaker using checked `u128`
/// cross-multiplication with zero division (ADR 0004 §4.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LuldBreaker {
    /// Deviation threshold in basis points (`< 10_000`).
    threshold_bps: u32,
    /// Anchor rolling window in nanoseconds.
    window_ns: u64,
    /// Cooldown halt duration in nanoseconds after tripping.
    cooldown_ns: u64,
    anchor_price_ticks: u128,
    anchor_ts: TimestampNs,
    cooldown_until: Option<TimestampNs>,
}

impl LuldBreaker {
    /// Creates an initialized LULD breaker with anchor `initial_price_ticks`.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] when `threshold_bps >= 10_000` or
    /// `initial_price_ticks == 0` or `window_ns == 0`.
    pub const fn new(
        threshold_bps: u32,
        window_ns: u64,
        cooldown_ns: u64,
        initial_price_ticks: u128,
        now: TimestampNs,
    ) -> Result<Self, RiskError> {
        if threshold_bps >= 10_000 || initial_price_ticks == 0 || window_ns == 0 {
            return Err(RiskError::InvalidConfig(
                "LULD breaker requires 0 <= threshold_bps < 10_000, window_ns > 0, and anchor > 0",
            ));
        }
        Ok(Self {
            threshold_bps,
            window_ns,
            cooldown_ns,
            anchor_price_ticks: initial_price_ticks,
            anchor_ts: now,
            cooldown_until: None,
        })
    }

    /// Returns `true` if currently inside a LULD cooldown halt at `now`.
    #[inline]
    #[must_use]
    pub const fn is_halted(&self, now: TimestampNs) -> bool {
        match self.cooldown_until {
            Some(until) => now.0 < until.0,
            None => false,
        }
    }

    /// Evaluates a new reference price tick and updates rolling anchor or trips cooldown.
    ///
    /// Returns `Ok(())` if within band and not halted, or `Err(RejectReason::CircuitBreakerTripped)`.
    pub fn observe_price(
        &mut self,
        price_ticks: u128,
        now: TimestampNs,
    ) -> Result<(), RejectReason> {
        if self.is_halted(now) {
            return Err(RejectReason::CircuitBreakerTripped);
        }
        if price_ticks == 0 {
            return Err(RejectReason::CircuitBreakerTripped);
        }
        // Reset rolling window anchor once cooldown expired or window elapsed forward.
        let elapsed = now.0.saturating_sub(self.anchor_ts.0);
        if self.cooldown_until.is_some_and(|until| now.0 >= until.0) || elapsed >= self.window_ns {
            self.cooldown_until = None;
            self.anchor_price_ticks = price_ticks;
            self.anchor_ts = now;
            return Ok(());
        }

        let diff = price_ticks.abs_diff(self.anchor_price_ticks);
        let lhs = diff
            .checked_mul(BPS_SCALE)
            .ok_or(RejectReason::ArithmeticOverflow)?;
        let rhs = self
            .anchor_price_ticks
            .checked_mul(u128::from(self.threshold_bps))
            .ok_or(RejectReason::ArithmeticOverflow)?;
        if lhs > rhs {
            let until = now.0.saturating_add(self.cooldown_ns);
            self.cooldown_until = Some(TimestampNs(until));
            return Err(RejectReason::CircuitBreakerTripped);
        }
        Ok(())
    }
}

/// Deterministic short-locate / borrow availability tracker (ADR 0004 §5).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BorrowTracker {
    allocations: BTreeMap<(AccountId, AssetId), u64>,
}

impl BorrowTracker {
    /// Creates an empty borrow allocation tracker.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            allocations: BTreeMap::new(),
        }
    }

    /// Sets located borrow capacity in integer units/lots for `(account, asset)`.
    pub fn set_allocated_borrow(&mut self, account: AccountId, asset: AssetId, qty: u64) {
        self.allocations.insert((account, asset), qty);
    }

    /// Returns current allocated borrow capacity for `(account, asset)`.
    #[must_use]
    pub fn allocated_borrow(&self, account: AccountId, asset: AssetId) -> u64 {
        self.allocations
            .get(&(account, asset))
            .copied()
            .unwrap_or(0)
    }

    /// Verifies that a short sell stays within allocated borrow including existing short
    /// exposure and resting short sell orders (`(-new_pos).max(0) + resting_short_sells <= borrow`).
    pub fn check_short_locate(
        &self,
        account: AccountId,
        asset: AssetId,
        current_position: i128,
        resting_short_sells: u64,
        sell_qty: u64,
    ) -> Result<(), RejectReason> {
        let borrow = u128::from(self.allocated_borrow(account, asset));
        let next_pos = current_position
            .checked_sub(i128::from(sell_qty))
            .ok_or(RejectReason::ArithmeticOverflow)?;
        if next_pos >= 0 {
            return Ok(());
        }
        let short_needed = next_pos
            .unsigned_abs()
            .checked_add(u128::from(resting_short_sells))
            .ok_or(RejectReason::ArithmeticOverflow)?;
        if short_needed > borrow {
            return Err(RejectReason::ShortLocateInsufficient);
        }
        Ok(())
    }
}

/// Computes order notional `(qty * price * lot_size * contract_num) / contract_den` (ceiling).
#[inline]
pub fn compute_order_notional(order: &NewOrderInput) -> Result<u128, RejectReason> {
    if order.contract_den == 0 {
        return Err(RejectReason::InvalidState);
    }
    let num = u128::from(order.qty_lots)
        .checked_mul(order.limit_price_ticks)
        .and_then(|v| v.checked_mul(order.lot_size))
        .and_then(|v| v.checked_mul(order.contract_num))
        .ok_or(RejectReason::ArithmeticOverflow)?;
    let q = num / order.contract_den;
    let r = num % order.contract_den;
    if r == 0 {
        Ok(q)
    } else {
        q.checked_add(1).ok_or(RejectReason::ArithmeticOverflow)
    }
}

/// Convenience helper evaluating `max_position_abs` directly against [`AccountExposureView`].
#[inline]
pub fn check_account_position_limit(
    view: &dyn AccountExposureView,
    account: AccountId,
    instrument: crate::types::InstrumentId,
    side: Side,
    qty_lots: u64,
    max_position_abs: i128,
) -> Result<(), RejectReason> {
    let cur = view
        .position_lots(account, instrument)
        .map_err(|_| RejectReason::InvalidState)?;
    let delta = match side {
        Side::Buy => i128::from(qty_lots),
        Side::Sell => -i128::from(qty_lots),
    };
    let next = i128::from(cur)
        .checked_add(delta)
        .ok_or(RejectReason::ArithmeticOverflow)?;
    if max_position_abs < 0 || next.unsigned_abs() > max_position_abs.unsigned_abs() {
        return Err(RejectReason::PositionLimitExceeded);
    }
    Ok(())
}
