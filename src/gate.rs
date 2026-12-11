//! Fast stateless `PreTradeGate` (`v0.1.0` compatible + `resting_reducing`) and
//! 6-level `HierarchicalGate` (ADR 0004).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::limits::{
    CompiledScopeRule, EffectiveOrderRule, ScopeAggregateThresholds, ScopeLimits, ScopeOrderLedger,
    SlotMap, check_price_band_and_freshness, compute_order_notional_with_ref,
};
use crate::rate_limit::OtrConfig;
use crate::traits::ScopeExposureView;
use crate::types::{
    InstrumentKind, KillSwitchMode, NewOrderInput, OrderCheckInput, OrderLimits, ReferenceQuote,
    RejectReason, RiskContext, RiskError, RiskVerdict, ScopeKey, Side, TimestampNs,
};

/// Maximum instrument ID stored in the O(1) dense lookup table.
const DENSE_LIMIT: usize = 4_096;

static NEXT_HIERARCHY_EPOCH: AtomicU64 = AtomicU64::new(1);

#[inline]
fn next_global_epoch() -> u64 {
    NEXT_HIERARCHY_EPOCH.fetch_add(1, Ordering::Relaxed)
}

/// Combined per-instrument kill switch and limits for single-lookup hot-path evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
struct InstrumentState {
    mode: KillSwitchMode,
    limits: OrderLimits,
}

/// Deterministic, sans-I/O single-level pre-trade risk gate.
///
/// Instrument configurations for IDs `< 4_096` are stored in a dense contiguous
/// table for `O(1)` single-lookup evaluation without heap allocation on
/// [`Self::evaluate`], while larger sparse IDs fall back to an ordered `BTreeMap`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PreTradeGate {
    global_mode: KillSwitchMode,
    dense: Vec<InstrumentState>,
    sparse: BTreeMap<u64, InstrumentState>,
}

impl PreTradeGate {
    /// Creates a new [`PreTradeGate`] in [`KillSwitchMode::Active`] with no configured limits.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            global_mode: KillSwitchMode::Active,
            dense: Vec::new(),
            sparse: BTreeMap::new(),
        }
    }

    /// Sets the global kill-switch mode.
    pub fn set_global_mode(&mut self, mode: KillSwitchMode) {
        self.global_mode = mode;
    }

    /// Returns the current global kill-switch mode.
    #[must_use]
    pub const fn global_mode(&self) -> KillSwitchMode {
        self.global_mode
    }

    /// Sets the kill-switch mode for a specific instrument.
    pub fn set_instrument_mode(&mut self, instrument_id: u64, mode: KillSwitchMode) {
        self.state_mut(instrument_id).mode = mode;
    }

    /// Sets the pre-trade limits for a specific instrument.
    pub fn set_limits(&mut self, instrument_id: u64, limits: OrderLimits) {
        self.state_mut(instrument_id).limits = limits;
    }

    fn state_mut(&mut self, instrument_id: u64) -> &mut InstrumentState {
        if let Ok(idx) = usize::try_from(instrument_id) {
            if idx < DENSE_LIMIT {
                if idx >= self.dense.len() {
                    self.dense.resize(idx + 1, InstrumentState::default());
                }
                return &mut self.dense[idx];
            }
        }
        self.sparse.entry(instrument_id).or_default()
    }

    #[inline]
    fn state(&self, instrument_id: u64) -> Option<&InstrumentState> {
        if let Ok(idx) = usize::try_from(instrument_id) {
            if idx < DENSE_LIMIT {
                return self.dense.get(idx);
            }
        }
        self.sparse.get(&instrument_id)
    }

    /// Evaluates an incoming order against kill switches and instrument limits.
    #[inline]
    #[must_use]
    pub fn evaluate(&self, input: &OrderCheckInput) -> RiskVerdict {
        if input.qty == 0 {
            return RiskVerdict::Rejected(RejectReason::ZeroQuantity);
        }

        if self.global_mode == KillSwitchMode::Halted {
            return RiskVerdict::Rejected(RejectReason::KillSwitchHalted);
        }

        let inst_state = self.state(input.instrument_id);
        let instrument_mode = inst_state.map_or(KillSwitchMode::Active, |s| s.mode);
        let effective_mode = self.global_mode.stricter(instrument_mode);

        if effective_mode == KillSwitchMode::Halted {
            return RiskVerdict::Rejected(RejectReason::KillSwitchHalted);
        }

        let qty_i128 = i128::from(input.qty);
        let delta = match input.side {
            Side::Buy => qty_i128,
            Side::Sell => match qty_i128.checked_neg() {
                Some(neg) => neg,
                None => return RiskVerdict::Rejected(RejectReason::ArithmeticOverflow),
            },
        };

        let Some(new_position) = input.current_position.checked_add(delta) else {
            return RiskVerdict::Rejected(RejectReason::ArithmeticOverflow);
        };

        if effective_mode == KillSwitchMode::ReduceOnly && !is_risk_reducing_input(input) {
            return RiskVerdict::Rejected(RejectReason::ReduceOnlyRequired);
        }

        if let Some(state) = inst_state {
            let limits = &state.limits;
            if limits.max_order_qty.is_some_and(|max| input.qty > max) {
                return RiskVerdict::Rejected(RejectReason::OrderQtyExceeded);
            }
            if limits
                .max_open_orders
                .is_some_and(|max| input.open_orders >= max)
            {
                return RiskVerdict::Rejected(RejectReason::MaxOpenOrdersExceeded);
            }
            if let Some(max) = limits.max_position_abs {
                let strictly_reducing = new_position.unsigned_abs()
                    < input.current_position.unsigned_abs()
                    && (new_position == 0
                        || new_position.signum() == input.current_position.signum());
                if max < 0
                    || (!strictly_reducing && new_position.unsigned_abs() > max.unsigned_abs())
                {
                    return RiskVerdict::Rejected(RejectReason::PositionLimitExceeded);
                }
            }
        }

        RiskVerdict::Approved
    }
}

/// Pure per-instrument risk-reducing check accounting for `resting_reducing` lots (including
/// `PendingCancel`, **I7**, ADR 0003 §1.4 & §3.2).
#[inline]
#[must_use]
pub fn is_risk_reducing_input(input: &OrderCheckInput) -> bool {
    let qty = u128::from(input.qty);
    let rest = u128::from(input.resting_reducing);
    let Some(total_red) = qty.checked_add(rest) else {
        return false;
    };
    match input.side {
        Side::Sell => {
            input.current_position > 0 && total_red <= input.current_position.unsigned_abs()
        }
        Side::Buy => {
            input.current_position < 0 && total_red <= input.current_position.unsigned_abs()
        }
    }
}

/// Checks the per-instrument reducing rule considering [`InstrumentKind`] (ADR 0003 §3.2):
/// Spot buys are **never** risk-reducing; option buys reduce only if `current_position < 0`.
#[inline]
#[must_use]
pub fn is_per_instrument_reducing(
    kind: InstrumentKind,
    side: Side,
    qty_lots: u64,
    current_position: i128,
    resting_reducing: u64,
) -> bool {
    if kind == InstrumentKind::Spot && side == Side::Buy {
        return false;
    }
    let Some(total_red) = u128::from(qty_lots).checked_add(u128::from(resting_reducing)) else {
        return false;
    };
    match side {
        Side::Sell => current_position > 0 && total_red <= current_position.unsigned_abs(),
        Side::Buy => current_position < 0 && total_red <= current_position.unsigned_abs(),
    }
}

/// Six-level hierarchical pre-trade gate (`Global -> Venue -> Account -> Strategy -> Underlying -> Instrument`).
///
/// Enforces **I6** (strict hierarchy monotonicity), uses `O(1)` dense lookup tables for
/// IDs `< 4_096` across all scope tiers with SplitMix64 open-addressing hash tables for
/// sparse IDs, and evaluates each scope's aggregate limits independently against that
/// scope's own exposure (`ScopeExposureView` + `ScopeOrderLedger`).
#[derive(Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct HierarchicalGate {
    global: ScopeLimits,
    dense_venues: Vec<Option<ScopeLimits>>,
    dense_accounts: Vec<Option<ScopeLimits>>,
    dense_strategies: Vec<Option<ScopeLimits>>,
    dense_underlyings: Vec<Option<ScopeLimits>>,
    dense_instruments: Vec<Option<ScopeLimits>>,
    sparse_venues: SlotMap<u64, ScopeLimits>,
    sparse_accounts: SlotMap<u64, ScopeLimits>,
    sparse_strategies: SlotMap<u64, ScopeLimits>,
    sparse_underlyings: SlotMap<u64, ScopeLimits>,
    sparse_instruments: SlotMap<u64, ScopeLimits>,
    #[cfg_attr(feature = "serde", serde(skip))]
    config_epoch: u64,
    configured_tiers: u8,
    aggregate_tiers: u8,
    #[cfg_attr(feature = "serde", serde(skip))]
    tier_cfg_counts: [usize; 6],
    #[cfg_attr(feature = "serde", serde(skip))]
    tier_agg_counts: [usize; 6],
}

impl Default for HierarchicalGate {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for HierarchicalGate {
    fn clone(&self) -> Self {
        Self {
            global: self.global,
            dense_venues: self.dense_venues.clone(),
            dense_accounts: self.dense_accounts.clone(),
            dense_strategies: self.dense_strategies.clone(),
            dense_underlyings: self.dense_underlyings.clone(),
            dense_instruments: self.dense_instruments.clone(),
            sparse_venues: self.sparse_venues.clone(),
            sparse_accounts: self.sparse_accounts.clone(),
            sparse_strategies: self.sparse_strategies.clone(),
            sparse_underlyings: self.sparse_underlyings.clone(),
            sparse_instruments: self.sparse_instruments.clone(),
            config_epoch: next_global_epoch(),
            configured_tiers: self.configured_tiers,
            aggregate_tiers: self.aggregate_tiers,
            tier_cfg_counts: self.tier_cfg_counts,
            tier_agg_counts: self.tier_agg_counts,
        }
    }
}

impl PartialEq for HierarchicalGate {
    fn eq(&self, other: &Self) -> bool {
        self.global == other.global
            && self.dense_venues == other.dense_venues
            && self.dense_accounts == other.dense_accounts
            && self.dense_strategies == other.dense_strategies
            && self.dense_underlyings == other.dense_underlyings
            && self.dense_instruments == other.dense_instruments
            && self.sparse_venues == other.sparse_venues
            && self.sparse_accounts == other.sparse_accounts
            && self.sparse_strategies == other.sparse_strategies
            && self.sparse_underlyings == other.sparse_underlyings
            && self.sparse_instruments == other.sparse_instruments
            && self.configured_tiers == other.configured_tiers
            && self.aggregate_tiers == other.aggregate_tiers
    }
}

impl Eq for HierarchicalGate {}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for HierarchicalGate {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(serde::Deserialize)]
        #[serde(rename = "HierarchicalGate")]
        struct Wire {
            global: ScopeLimits,
            dense_venues: Vec<Option<ScopeLimits>>,
            dense_accounts: Vec<Option<ScopeLimits>>,
            dense_strategies: Vec<Option<ScopeLimits>>,
            dense_underlyings: Vec<Option<ScopeLimits>>,
            dense_instruments: Vec<Option<ScopeLimits>>,
            sparse_venues: SlotMap<u64, ScopeLimits>,
            sparse_accounts: SlotMap<u64, ScopeLimits>,
            sparse_strategies: SlotMap<u64, ScopeLimits>,
            sparse_underlyings: SlotMap<u64, ScopeLimits>,
            sparse_instruments: SlotMap<u64, ScopeLimits>,
            configured_tiers: u8,
            aggregate_tiers: u8,
        }

        let wire = Wire::deserialize(deserializer)?;
        let (_, _) = (wire.configured_tiers, wire.aggregate_tiers);
        let mut gate = Self {
            global: wire.global,
            dense_venues: wire.dense_venues,
            dense_accounts: wire.dense_accounts,
            dense_strategies: wire.dense_strategies,
            dense_underlyings: wire.dense_underlyings,
            dense_instruments: wire.dense_instruments,
            sparse_venues: wire.sparse_venues,
            sparse_accounts: wire.sparse_accounts,
            sparse_strategies: wire.sparse_strategies,
            sparse_underlyings: wire.sparse_underlyings,
            sparse_instruments: wire.sparse_instruments,
            config_epoch: next_global_epoch(),
            configured_tiers: 0,
            aggregate_tiers: 0,
            tier_cfg_counts: [0; 6],
            tier_agg_counts: [0; 6],
        };
        gate.recompute_tier_masks();
        Ok(gate)
    }
}

impl HierarchicalGate {
    #[cfg(feature = "serde")]
    fn tier_counts(
        dense: &[Option<ScopeLimits>],
        sparse: &SlotMap<u64, ScopeLimits>,
    ) -> (usize, usize) {
        let mut cfg = sparse.len();
        let mut agg = 0_usize;
        for lim in dense.iter().flatten() {
            cfg += 1;
            if lim.has_aggregates() {
                agg += 1;
            }
        }
        for (_, lim) in sparse.iter() {
            if lim.has_aggregates() {
                agg += 1;
            }
        }
        (cfg, agg)
    }

    #[inline]
    fn apply_tier_mask(&mut self, tier: usize) {
        let bit = 1_u8 << tier;
        if self.tier_cfg_counts[tier] > 0 {
            self.configured_tiers |= bit;
        } else {
            self.configured_tiers &= !bit;
        }
        if self.tier_agg_counts[tier] > 0 {
            self.aggregate_tiers |= bit;
        } else {
            self.aggregate_tiers &= !bit;
        }
    }

    #[inline]
    fn update_tier_counters(
        &mut self,
        tier: usize,
        prev: Option<ScopeLimits>,
        limits: ScopeLimits,
    ) {
        if prev.is_none() {
            self.tier_cfg_counts[tier] += 1;
        }
        let prev_agg = prev.is_some_and(|p| p.has_aggregates());
        let new_agg = limits.has_aggregates();
        if !prev_agg && new_agg {
            self.tier_agg_counts[tier] += 1;
        } else if prev_agg && !new_agg {
            self.tier_agg_counts[tier] -= 1;
        }
        self.apply_tier_mask(tier);
    }

    #[cfg(feature = "serde")]
    fn recompute_tier_masks(&mut self) {
        self.configured_tiers = 0;
        self.aggregate_tiers = 0;
        self.tier_cfg_counts = [0; 6];
        self.tier_agg_counts = [0; 6];

        let global_cfg = usize::from(self.global != ScopeLimits::default());
        let global_agg = usize::from(global_cfg != 0 && self.global.has_aggregates());
        self.tier_cfg_counts[0] = global_cfg;
        self.tier_agg_counts[0] = global_agg;
        self.apply_tier_mask(0);

        let counts = [
            Self::tier_counts(&self.dense_venues, &self.sparse_venues),
            Self::tier_counts(&self.dense_accounts, &self.sparse_accounts),
            Self::tier_counts(&self.dense_strategies, &self.sparse_strategies),
            Self::tier_counts(&self.dense_underlyings, &self.sparse_underlyings),
            Self::tier_counts(&self.dense_instruments, &self.sparse_instruments),
        ];
        for (idx, (cfg, agg)) in counts.into_iter().enumerate() {
            let tier = idx + 1;
            self.tier_cfg_counts[tier] = cfg;
            self.tier_agg_counts[tier] = agg;
            self.apply_tier_mask(tier);
        }
    }

    /// Creates an empty [`HierarchicalGate`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            global: ScopeLimits {
                kill_switch: KillSwitchMode::Active,
                max_order_qty: None,
                max_order_notional: None,
                price_band_bps: None,
                max_md_age_ns: None,
                aggregates: ScopeAggregateThresholds {
                    max_open_orders: None,
                    max_position_abs: None,
                    max_gross_notional: None,
                    max_net_notional: None,
                    max_leverage_bps: None,
                },
                otr: None,
                restricted: false,
            },
            dense_venues: Vec::new(),
            dense_accounts: Vec::new(),
            dense_strategies: Vec::new(),
            dense_underlyings: Vec::new(),
            dense_instruments: Vec::new(),
            sparse_venues: SlotMap::new(),
            sparse_accounts: SlotMap::new(),
            sparse_strategies: SlotMap::new(),
            sparse_underlyings: SlotMap::new(),
            sparse_instruments: SlotMap::new(),
            config_epoch: next_global_epoch(),
            configured_tiers: 0,
            aggregate_tiers: 0,
            tier_cfg_counts: [0; 6],
            tier_agg_counts: [0; 6],
        }
    }

    /// Creates a [`HierarchicalGate`] with pre-allocated sparse scope capacities per tier.
    #[must_use]
    pub fn with_sparse_capacities(
        venues: usize,
        accounts: usize,
        strategies: usize,
        underlyings: usize,
        instruments: usize,
    ) -> Self {
        let mut gate = Self::new();
        gate.reserve_sparse_scopes(venues, accounts, strategies, underlyings, instruments);
        gate
    }

    /// Pre-sizes sparse scope hash tables per tier so subsequent `set_scope_limits` calls
    /// avoid incremental rehashing.
    pub fn reserve_sparse_scopes(
        &mut self,
        venues: usize,
        accounts: usize,
        strategies: usize,
        underlyings: usize,
        instruments: usize,
    ) {
        self.sparse_venues.reserve(venues);
        self.sparse_accounts.reserve(accounts);
        self.sparse_strategies.reserve(strategies);
        self.sparse_underlyings.reserve(underlyings);
        self.sparse_instruments.reserve(instruments);
    }

    /// Returns total number of sparse scope limit entries configured across all tiers.
    #[must_use]
    pub const fn sparse_scope_count(&self) -> usize {
        self.sparse_venues.len()
            + self.sparse_accounts.len()
            + self.sparse_strategies.len()
            + self.sparse_underlyings.len()
            + self.sparse_instruments.len()
    }

    /// Returns the globally unique configuration epoch updated on every
    /// construction, clone, deserialization, or rule change.
    #[must_use]
    pub const fn config_epoch(&self) -> u64 {
        self.config_epoch
    }

    #[inline]
    fn set_dense_or_sparse(
        dense: &mut Vec<Option<ScopeLimits>>,
        sparse: &mut SlotMap<u64, ScopeLimits>,
        raw_id: u64,
        limits: ScopeLimits,
    ) -> Option<ScopeLimits> {
        if let Ok(idx) = usize::try_from(raw_id) {
            if idx < DENSE_LIMIT {
                if idx >= dense.len() {
                    dense.resize(idx + 1, None);
                }
                return dense[idx].replace(limits);
            }
        }
        sparse.insert(raw_id, limits)
    }

    #[inline]
    fn get_dense_or_sparse<'a>(
        dense: &'a [Option<ScopeLimits>],
        sparse: &'a SlotMap<u64, ScopeLimits>,
        raw_id: u64,
    ) -> Option<&'a ScopeLimits> {
        if let Ok(idx) = usize::try_from(raw_id) {
            if idx < DENSE_LIMIT {
                return dense.get(idx).and_then(|o| o.as_ref());
            }
        }
        sparse.get(raw_id)
    }

    /// Configures limits for any [`ScopeKey`] (`Global`, `Venue`, `Account`, `Strategy`,
    /// `Underlying`, or `Instrument`).
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] if `limits` violates static bounds (e.g. `band >= 10_000`).
    pub fn set_scope_limits(
        &mut self,
        scope: ScopeKey,
        limits: ScopeLimits,
    ) -> Result<(), RiskError> {
        limits.validate()?;
        self.config_epoch = next_global_epoch();
        let (tier, prev) = match scope {
            ScopeKey::Global => {
                self.global = limits;
                let cfg = usize::from(limits != ScopeLimits::default());
                let agg = usize::from(cfg != 0 && limits.has_aggregates());
                self.tier_cfg_counts[0] = cfg;
                self.tier_agg_counts[0] = agg;
                self.apply_tier_mask(0);
                return Ok(());
            }
            ScopeKey::Venue(id) => (
                1,
                Self::set_dense_or_sparse(
                    &mut self.dense_venues,
                    &mut self.sparse_venues,
                    id.0,
                    limits,
                ),
            ),
            ScopeKey::Account(id) => (
                2,
                Self::set_dense_or_sparse(
                    &mut self.dense_accounts,
                    &mut self.sparse_accounts,
                    id.0,
                    limits,
                ),
            ),
            ScopeKey::Strategy(id) => (
                3,
                Self::set_dense_or_sparse(
                    &mut self.dense_strategies,
                    &mut self.sparse_strategies,
                    id.0,
                    limits,
                ),
            ),
            ScopeKey::Underlying(id) => (
                4,
                Self::set_dense_or_sparse(
                    &mut self.dense_underlyings,
                    &mut self.sparse_underlyings,
                    id.0,
                    limits,
                ),
            ),
            ScopeKey::Instrument(id) => (
                5,
                Self::set_dense_or_sparse(
                    &mut self.dense_instruments,
                    &mut self.sparse_instruments,
                    id.0,
                    limits,
                ),
            ),
        };
        self.update_tier_counters(tier, prev, limits);
        Ok(())
    }

    #[inline]
    fn for_each_configured_scope<'a>(
        &'a self,
        ctx: &RiskContext,
        mut f: impl FnMut(ScopeKey, &'a ScopeLimits),
    ) {
        let tiers = self.configured_tiers;
        if tiers == 0 {
            return;
        }
        if (tiers & (1_u8 << 0)) != 0 {
            f(ScopeKey::Global, &self.global);
        }
        if (tiers & (1_u8 << 1)) != 0 {
            if let Some(lim) =
                Self::get_dense_or_sparse(&self.dense_venues, &self.sparse_venues, ctx.venue.0)
            {
                f(ScopeKey::Venue(ctx.venue), lim);
            }
        }
        if (tiers & (1_u8 << 2)) != 0 {
            if let Some(lim) = Self::get_dense_or_sparse(
                &self.dense_accounts,
                &self.sparse_accounts,
                ctx.account.0,
            ) {
                f(ScopeKey::Account(ctx.account), lim);
            }
        }
        if (tiers & (1_u8 << 3)) != 0 {
            if let Some(lim) = Self::get_dense_or_sparse(
                &self.dense_strategies,
                &self.sparse_strategies,
                ctx.strategy.0,
            ) {
                f(ScopeKey::Strategy(ctx.strategy), lim);
            }
        }
        if (tiers & (1_u8 << 4)) != 0 {
            if let Some(lim) = Self::get_dense_or_sparse(
                &self.dense_underlyings,
                &self.sparse_underlyings,
                ctx.underlying.0,
            ) {
                f(ScopeKey::Underlying(ctx.underlying), lim);
            }
        }
        if (tiers & (1_u8 << 5)) != 0 {
            if let Some(lim) = Self::get_dense_or_sparse(
                &self.dense_instruments,
                &self.sparse_instruments,
                ctx.instrument.0,
            ) {
                f(ScopeKey::Instrument(ctx.instrument), lim);
            }
        }
    }

    /// Compiles the effective rule across all 6 scopes into a zero-allocation stack struct.
    #[must_use]
    pub fn compile_rule(&self, ctx: &RiskContext) -> CompiledScopeRule {
        let mut compiled = CompiledScopeRule {
            epoch: self.config_epoch,
            ..CompiledScopeRule::default()
        };
        self.for_each_configured_scope(ctx, |scope_key, lim| {
            compiled.scalar.merge_scope(lim);
            if lim.has_aggregates() {
                compiled.aggregates.push(scope_key, lim.aggregates, lim.otr);
            }
        });
        compiled
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_scalar(
        scalar: &EffectiveOrderRule,
        order: &NewOrderInput,
        current_instrument_position: i128,
        resting_reducing: u64,
        quote: Option<&ReferenceQuote>,
        now: TimestampNs,
    ) -> Result<(bool, u128), RejectReason> {
        if scalar.restricted {
            return Err(RejectReason::InstrumentRestricted);
        }
        if scalar.kill_switch == KillSwitchMode::Halted {
            return Err(RejectReason::KillSwitchHalted);
        }

        let is_reducing = is_per_instrument_reducing(
            order.kind,
            order.side,
            order.qty_lots,
            current_instrument_position,
            resting_reducing,
        );
        if scalar.kill_switch == KillSwitchMode::ReduceOnly && !is_reducing {
            return Err(RejectReason::ReduceOnlyRequired);
        }

        if scalar.max_order_qty.is_some_and(|max| order.qty_lots > max) {
            return Err(RejectReason::OrderQtyExceeded);
        }

        let order_notional = compute_order_notional_with_ref(order, quote)?;
        if scalar
            .max_order_notional
            .is_some_and(|max| order_notional > max)
        {
            return Err(RejectReason::OrderNotionalExceeded);
        }

        if scalar.price_band_bps.is_some() || scalar.max_md_age_ns.is_some() {
            let Some(q) = quote else {
                return Err(RejectReason::StaleMarketData);
            };
            check_price_band_and_freshness(
                order.side,
                order.limit_price_ticks,
                q,
                now,
                scalar.max_md_age_ns,
                scalar.price_band_bps,
            )?;
        }

        Ok((is_reducing, order_notional))
    }

    #[allow(clippy::too_many_arguments)]
    fn check_scope_aggregate(
        scope_key: ScopeKey,
        thr: &ScopeAggregateThresholds,
        otr: Option<&OtrConfig>,
        order: &NewOrderInput,
        order_notional: u128,
        is_reducing: bool,
        scope_exposure: &dyn ScopeExposureView,
        scope_orders: &ScopeOrderLedger,
        replaces_existing: bool,
        replaced: Option<(Side, u64, u128)>,
    ) -> Result<(), RejectReason> {
        let (open_orders, order_messages, fills, mut rest_buy, mut rest_sell) =
            scope_orders.scope_stats_snapshot(scope_key);

        ScopeOrderLedger::check_counts_with_replace(
            open_orders,
            order_messages,
            fills,
            thr.max_open_orders,
            otr,
            order.is_cancel,
            is_reducing,
            replaces_existing || replaced.is_some(),
        )?;

        if thr.max_position_abs.is_none()
            && thr.max_gross_notional.is_none()
            && thr.max_leverage_bps.is_none()
            && thr.max_net_notional.is_none()
        {
            return Ok(());
        }

        if let Some((old_side, _, old_notional)) = replaced {
            match old_side {
                Side::Buy => rest_buy = rest_buy.saturating_sub(old_notional),
                Side::Sell => rest_sell = rest_sell.saturating_sub(old_notional),
            }
        }

        let mut cached_scope_red: Option<bool> = None;
        let query_scope_pos = || -> Result<(i64, u64, u64, bool), RejectReason> {
            let cur_pos = scope_exposure
                .scope_position_lots(scope_key, order.instrument_id)
                .map_err(|_| RejectReason::InvalidState)?;
            let (mut resting_buys, mut resting_sells) =
                scope_orders.resting_lots_if_open(scope_key, order.instrument_id, open_orders);
            if let Some((old_side, old_lots, _)) = replaced {
                match old_side {
                    Side::Buy => resting_buys = resting_buys.saturating_sub(old_lots),
                    Side::Sell => resting_sells = resting_sells.saturating_sub(old_lots),
                }
            }
            let same_side_resting = match order.side {
                Side::Buy => resting_buys,
                Side::Sell => resting_sells,
            };
            let scope_red = is_per_instrument_reducing(
                order.kind,
                order.side,
                order.qty_lots,
                i128::from(cur_pos),
                same_side_resting,
            );
            Ok((cur_pos, resting_buys, resting_sells, scope_red))
        };

        if let Some(max_pos) = thr.max_position_abs {
            let (cur_pos, resting_buys, resting_sells, scope_red) = query_scope_pos()?;
            cached_scope_red = Some(scope_red);
            if max_pos < 0 {
                return Err(RejectReason::PositionLimitExceeded);
            }
            if !scope_red {
                let cur_i128 = i128::from(cur_pos);
                let cand_pos = match order.side {
                    Side::Buy => cur_i128
                        .checked_add(i128::from(resting_buys))
                        .and_then(|v| v.checked_add(i128::from(order.qty_lots))),
                    Side::Sell => cur_i128
                        .checked_sub(i128::from(resting_sells))
                        .and_then(|v| v.checked_sub(i128::from(order.qty_lots))),
                }
                .ok_or(RejectReason::ArithmeticOverflow)?;
                if cand_pos.unsigned_abs() > max_pos.unsigned_abs() {
                    return Err(RejectReason::PositionLimitExceeded);
                }
            }
        }

        if thr.max_gross_notional.is_some() || thr.max_leverage_bps.is_some() {
            let cur_gross = scope_exposure
                .scope_gross_notional(scope_key)
                .map_err(|_| RejectReason::InvalidState)?;
            let proj_gross = cur_gross
                .unsigned_abs()
                .checked_add(rest_buy)
                .and_then(|v| v.checked_add(rest_sell))
                .and_then(|v| v.checked_add(order_notional))
                .ok_or(RejectReason::ArithmeticOverflow)?;

            if thr.max_gross_notional.is_some_and(|max| proj_gross > max) {
                let scope_red = match cached_scope_red {
                    Some(r) => r,
                    None => {
                        let r = query_scope_pos()?.3;
                        cached_scope_red = Some(r);
                        r
                    }
                };
                if !scope_red {
                    return Err(RejectReason::GrossNotionalExceeded);
                }
            }

            if let Some(max_lev_bps) = thr.max_leverage_bps {
                let equity_opt = scope_exposure
                    .scope_equity_quanta(scope_key)
                    .map_err(|_| RejectReason::InvalidState)?;
                let lev_exceeded = match equity_opt {
                    None => true,
                    Some(equity) if equity <= 0 => true,
                    Some(equity) => {
                        let lhs = proj_gross
                            .checked_mul(10_000)
                            .ok_or(RejectReason::ArithmeticOverflow)?;
                        let rhs = equity
                            .unsigned_abs()
                            .checked_mul(u128::from(max_lev_bps))
                            .ok_or(RejectReason::ArithmeticOverflow)?;
                        lhs > rhs
                    }
                };
                if lev_exceeded {
                    let scope_red = match cached_scope_red {
                        Some(r) => r,
                        None => {
                            let r = query_scope_pos()?.3;
                            cached_scope_red = Some(r);
                            r
                        }
                    };
                    if !scope_red {
                        return Err(RejectReason::LeverageExceeded);
                    }
                }
            }
        }

        if let Some(max_net) = thr.max_net_notional {
            let cur_net = scope_exposure
                .scope_net_notional(scope_key)
                .map_err(|_| RejectReason::InvalidState)?;
            let rest_buy_i128 =
                i128::try_from(rest_buy).map_err(|_| RejectReason::ArithmeticOverflow)?;
            let rest_sell_i128 =
                i128::try_from(rest_sell).map_err(|_| RejectReason::ArithmeticOverflow)?;
            let order_i128 =
                i128::try_from(order_notional).map_err(|_| RejectReason::ArithmeticOverflow)?;
            let cand_net = match order.side {
                Side::Buy => cur_net
                    .checked_add(rest_buy_i128)
                    .and_then(|v| v.checked_add(order_i128)),
                Side::Sell => cur_net
                    .checked_sub(rest_sell_i128)
                    .and_then(|v| v.checked_sub(order_i128)),
            }
            .ok_or(RejectReason::ArithmeticOverflow)?;

            if cand_net.unsigned_abs() > max_net {
                let scope_red = match cached_scope_red {
                    Some(r) => r,
                    None => query_scope_pos()?.3,
                };
                let reduces_net = scope_red
                    && cand_net.unsigned_abs() < cur_net.unsigned_abs()
                    && (cand_net == 0 || cand_net.signum() == cur_net.signum());
                if !reduces_net {
                    return Err(RejectReason::NetNotionalExceeded);
                }
            }
        }

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_with_replaces(
        &self,
        ctx: &RiskContext,
        order: &NewOrderInput,
        current_instrument_position: i128,
        resting_reducing: u64,
        scope_exposure: &dyn ScopeExposureView,
        scope_orders: &ScopeOrderLedger,
        quote: Option<&ReferenceQuote>,
        now: TimestampNs,
        replaces_existing: bool,
        replaced: Option<(Side, u64, u128)>,
    ) -> RiskVerdict {
        if ctx.instrument != order.instrument_id {
            return RiskVerdict::Rejected(RejectReason::InvalidState);
        }
        if order.qty_lots == 0 && !order.is_cancel {
            return RiskVerdict::Rejected(RejectReason::ZeroQuantity);
        }
        if order.is_cancel {
            return RiskVerdict::Approved;
        }

        let mut scalar = EffectiveOrderRule::default();
        let mut scope_lims: [(ScopeKey, Option<&ScopeLimits>); 6] = [(ScopeKey::Global, None); 6];
        let mut agg_len = 0_usize;
        self.for_each_configured_scope(ctx, |scope_key, lim| {
            scalar.merge_scope(lim);
            if lim.has_aggregates() && agg_len < 6 {
                scope_lims[agg_len] = (scope_key, Some(lim));
                agg_len += 1;
            }
        });

        let (is_reducing, order_notional) = match Self::evaluate_scalar(
            &scalar,
            order,
            current_instrument_position,
            resting_reducing,
            quote,
            now,
        ) {
            Ok(v) => v,
            Err(reason) => return RiskVerdict::Rejected(reason),
        };

        if self.aggregate_tiers != 0 {
            for &(scope_key, lim_opt) in &scope_lims[..agg_len] {
                if let Some(lim) = lim_opt {
                    if let Err(reason) = Self::check_scope_aggregate(
                        scope_key,
                        &lim.aggregates,
                        lim.otr.as_ref(),
                        order,
                        order_notional,
                        is_reducing,
                        scope_exposure,
                        scope_orders,
                        replaces_existing,
                        replaced,
                    ) {
                        return RiskVerdict::Rejected(reason);
                    }
                }
            }
        }

        RiskVerdict::Approved
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_compiled_inner(
        &self,
        ctx: &RiskContext,
        rule: &CompiledScopeRule,
        order: &NewOrderInput,
        current_instrument_position: i128,
        resting_reducing: u64,
        scope_exposure: &dyn ScopeExposureView,
        scope_orders: &ScopeOrderLedger,
        quote: Option<&ReferenceQuote>,
        now: TimestampNs,
        replaces_existing: bool,
        replaced: Option<(Side, u64, u128)>,
    ) -> RiskVerdict {
        if ctx.instrument != order.instrument_id {
            return RiskVerdict::Rejected(RejectReason::InvalidState);
        }
        if order.qty_lots == 0 && !order.is_cancel {
            return RiskVerdict::Rejected(RejectReason::ZeroQuantity);
        }
        if order.is_cancel {
            return RiskVerdict::Approved;
        }
        if rule.epoch != self.config_epoch {
            return self.evaluate_with_replaces(
                ctx,
                order,
                current_instrument_position,
                resting_reducing,
                scope_exposure,
                scope_orders,
                quote,
                now,
                replaces_existing,
                replaced,
            );
        }

        let (is_reducing, order_notional) = match Self::evaluate_scalar(
            &rule.scalar,
            order,
            current_instrument_position,
            resting_reducing,
            quote,
            now,
        ) {
            Ok(v) => v,
            Err(reason) => return RiskVerdict::Rejected(reason),
        };

        for &(scope_key, ref thr, ref otr) in rule.aggregates.as_slice() {
            if let Err(reason) = Self::check_scope_aggregate(
                scope_key,
                thr,
                otr.as_ref(),
                order,
                order_notional,
                is_reducing,
                scope_exposure,
                scope_orders,
                replaces_existing,
                replaced,
            ) {
                return RiskVerdict::Rejected(reason);
            }
        }

        RiskVerdict::Approved
    }

    /// Evaluates a hierarchical order check using a precompiled [`CompiledScopeRule`]
    /// with zero heap allocations on hot path (**I10**).
    ///
    /// If `rule.epoch != self.config_epoch()`, automatically refreshes from `self` so
    /// stale cached rules never bypass updated limits. Set `replaces_existing` to `true`
    /// for order replacements/resizes so `max_open_orders` is not rejected at the cap.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn evaluate_compiled(
        &self,
        rule: &CompiledScopeRule,
        ctx: &RiskContext,
        order: &NewOrderInput,
        current_instrument_position: i128,
        resting_reducing: u64,
        scope_exposure: &dyn ScopeExposureView,
        scope_orders: &ScopeOrderLedger,
        quote: Option<&ReferenceQuote>,
        now: TimestampNs,
        replaces_existing: bool,
    ) -> RiskVerdict {
        self.evaluate_compiled_inner(
            ctx,
            rule,
            order,
            current_instrument_position,
            resting_reducing,
            scope_exposure,
            scope_orders,
            quote,
            now,
            replaces_existing,
            None,
        )
    }

    /// Evaluates a hierarchical order check using a precompiled [`CompiledScopeRule`],
    /// netting out an existing live order `(old_side, old_lots, old_notional)` during an
    /// in-place replace/resize so resting lots/notional and open-order counts are not
    /// double-counted against aggregate scope caps (**I10**, #8).
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn evaluate_compiled_with_replaced(
        &self,
        ctx: &RiskContext,
        rule: &CompiledScopeRule,
        order: &NewOrderInput,
        current_instrument_position: i128,
        resting_reducing: u64,
        scope_exposure: &dyn ScopeExposureView,
        scope_orders: &ScopeOrderLedger,
        quote: Option<&ReferenceQuote>,
        now: TimestampNs,
        replaced: Option<(Side, u64, u128)>,
    ) -> RiskVerdict {
        self.evaluate_compiled_inner(
            ctx,
            rule,
            order,
            current_instrument_position,
            resting_reducing,
            scope_exposure,
            scope_orders,
            quote,
            now,
            replaced.is_some(),
            replaced,
        )
    }

    /// Evaluates a hierarchical order check with zero heap allocations on hot path (**I10**).
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn evaluate(
        &self,
        ctx: &RiskContext,
        order: &NewOrderInput,
        current_instrument_position: i128,
        resting_reducing: u64,
        scope_exposure: &dyn ScopeExposureView,
        scope_orders: &ScopeOrderLedger,
        quote: Option<&ReferenceQuote>,
        now: TimestampNs,
    ) -> RiskVerdict {
        self.evaluate_with_replaces(
            ctx,
            order,
            current_instrument_position,
            resting_reducing,
            scope_exposure,
            scope_orders,
            quote,
            now,
            false,
            None,
        )
    }
}
