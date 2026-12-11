//! Fast stateless `PreTradeGate` (`v0.1.0` compatible + `resting_reducing`) and
//! 6-level `HierarchicalGate` (ADR 0004).

use std::collections::BTreeMap;

use crate::limits::{
    CompiledScopeRule, EffectiveOrderRule, ScopeAggregateThresholds, ScopeLimits, ScopeOrderLedger,
    check_price_band_and_freshness, compute_order_notional_with_ref,
};
use crate::rate_limit::OtrConfig;
use crate::traits::ScopeExposureView;
use crate::types::{
    InstrumentKind, KillSwitchMode, NewOrderInput, OrderCheckInput, OrderLimits, ReferenceQuote,
    RejectReason, RiskContext, RiskError, RiskVerdict, ScopeKey, Side, TimestampNs,
};

/// Maximum instrument ID stored in the O(1) dense lookup table.
const DENSE_LIMIT: usize = 4_096;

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
/// IDs `< 4_096` across all scope tiers with `BTreeMap` fallback for sparse IDs, and
/// evaluates each scope's aggregate limits independently against that scope's own exposure
/// (`ScopeExposureView` + `ScopeOrderLedger`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct HierarchicalGate {
    global: ScopeLimits,
    dense_venues: Vec<Option<ScopeLimits>>,
    dense_accounts: Vec<Option<ScopeLimits>>,
    dense_strategies: Vec<Option<ScopeLimits>>,
    dense_underlyings: Vec<Option<ScopeLimits>>,
    dense_instruments: Vec<Option<ScopeLimits>>,
    #[cfg_attr(feature = "serde", serde(with = "crate::limits::map_as_vec"))]
    scopes: BTreeMap<ScopeKey, ScopeLimits>,
    config_epoch: u64,
    configured_tiers: u8,
    aggregate_tiers: u8,
}

impl HierarchicalGate {
    /// Creates an empty [`HierarchicalGate`].
    #[must_use]
    pub const fn new() -> Self {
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
            scopes: BTreeMap::new(),
            config_epoch: 1,
            configured_tiers: 0,
            aggregate_tiers: 0,
        }
    }

    /// Returns the monotonic configuration epoch incremented on every rule change.
    #[must_use]
    pub const fn config_epoch(&self) -> u64 {
        self.config_epoch
    }

    #[inline]
    fn set_dense_or_sparse(
        dense: &mut Vec<Option<ScopeLimits>>,
        sparse: &mut BTreeMap<ScopeKey, ScopeLimits>,
        scope: ScopeKey,
        raw_id: u64,
        limits: ScopeLimits,
    ) {
        if let Ok(idx) = usize::try_from(raw_id) {
            if idx < DENSE_LIMIT {
                if idx >= dense.len() {
                    dense.resize(idx + 1, None);
                }
                dense[idx] = Some(limits);
                return;
            }
        }
        sparse.insert(scope, limits);
    }

    #[inline]
    fn get_dense_or_sparse<'a>(
        dense: &'a [Option<ScopeLimits>],
        sparse: &'a BTreeMap<ScopeKey, ScopeLimits>,
        scope: ScopeKey,
        raw_id: u64,
    ) -> Option<&'a ScopeLimits> {
        if let Ok(idx) = usize::try_from(raw_id) {
            if idx < DENSE_LIMIT {
                return dense.get(idx).and_then(|o| o.as_ref());
            }
        }
        sparse.get(&scope)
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
        self.config_epoch = self.config_epoch.wrapping_add(1);
        let tier_bit = match scope {
            ScopeKey::Global => 1_u8 << 0,
            ScopeKey::Venue(_) => 1_u8 << 1,
            ScopeKey::Account(_) => 1_u8 << 2,
            ScopeKey::Strategy(_) => 1_u8 << 3,
            ScopeKey::Underlying(_) => 1_u8 << 4,
            ScopeKey::Instrument(_) => 1_u8 << 5,
        };
        self.configured_tiers |= tier_bit;
        if limits.has_aggregates() {
            self.aggregate_tiers |= tier_bit;
        }
        match scope {
            ScopeKey::Global => self.global = limits,
            ScopeKey::Venue(id) => Self::set_dense_or_sparse(
                &mut self.dense_venues,
                &mut self.scopes,
                scope,
                id.0,
                limits,
            ),
            ScopeKey::Account(id) => Self::set_dense_or_sparse(
                &mut self.dense_accounts,
                &mut self.scopes,
                scope,
                id.0,
                limits,
            ),
            ScopeKey::Strategy(id) => Self::set_dense_or_sparse(
                &mut self.dense_strategies,
                &mut self.scopes,
                scope,
                id.0,
                limits,
            ),
            ScopeKey::Underlying(id) => Self::set_dense_or_sparse(
                &mut self.dense_underlyings,
                &mut self.scopes,
                scope,
                id.0,
                limits,
            ),
            ScopeKey::Instrument(id) => Self::set_dense_or_sparse(
                &mut self.dense_instruments,
                &mut self.scopes,
                scope,
                id.0,
                limits,
            ),
        }
        Ok(())
    }

    #[inline]
    fn get_scope(&self, scope: ScopeKey) -> Option<&ScopeLimits> {
        match scope {
            ScopeKey::Global => Some(&self.global),
            ScopeKey::Venue(id) => {
                Self::get_dense_or_sparse(&self.dense_venues, &self.scopes, scope, id.0)
            }
            ScopeKey::Account(id) => {
                Self::get_dense_or_sparse(&self.dense_accounts, &self.scopes, scope, id.0)
            }
            ScopeKey::Strategy(id) => {
                Self::get_dense_or_sparse(&self.dense_strategies, &self.scopes, scope, id.0)
            }
            ScopeKey::Underlying(id) => {
                Self::get_dense_or_sparse(&self.dense_underlyings, &self.scopes, scope, id.0)
            }
            ScopeKey::Instrument(id) => {
                Self::get_dense_or_sparse(&self.dense_instruments, &self.scopes, scope, id.0)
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
        if self.configured_tiers == 0 {
            return compiled;
        }
        for (idx, scope_key) in ctx.scope_chain().into_iter().enumerate() {
            if (self.configured_tiers & (1_u8 << idx)) != 0 {
                if let Some(lim) = self.get_scope(scope_key) {
                    compiled.scalar.merge_scope(lim);
                    if lim.has_aggregates() {
                        compiled.aggregates.push(scope_key, lim.aggregates, lim.otr);
                    }
                }
            }
        }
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
    ) -> Result<(), RejectReason> {
        scope_orders.check_scope_with_replace(
            scope_key,
            thr.max_open_orders,
            otr,
            order.is_cancel,
            is_reducing,
            replaces_existing,
        )?;

        if thr.max_position_abs.is_none()
            && thr.max_gross_notional.is_none()
            && thr.max_leverage_bps.is_none()
            && thr.max_net_notional.is_none()
        {
            return Ok(());
        }

        let mut cached_scope_red: Option<bool> = None;
        let query_scope_pos = || -> Result<(i64, u64, u64, bool), RejectReason> {
            let cur_pos = scope_exposure
                .scope_position_lots(scope_key, order.instrument_id)
                .map_err(|_| RejectReason::InvalidState)?;
            let (resting_buys, resting_sells) =
                scope_orders.resting_lots(scope_key, order.instrument_id);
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
            let (rest_buy, rest_sell) = scope_orders.scope_resting_notionals(scope_key);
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
            let (rest_buy, rest_sell) = scope_orders.scope_resting_notionals(scope_key);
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

        let chain = ctx.scope_chain();
        let mut scalar = EffectiveOrderRule::default();
        let mut scope_lims: [Option<&ScopeLimits>; 6] = [None; 6];
        if self.configured_tiers != 0 {
            for (idx, &scope_key) in chain.iter().enumerate() {
                if (self.configured_tiers & (1_u8 << idx)) != 0 {
                    if let Some(lim) = self.get_scope(scope_key) {
                        scalar.merge_scope(lim);
                        if lim.has_aggregates() {
                            scope_lims[idx] = Some(lim);
                        }
                    }
                }
            }
        }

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
            for (idx, lim_opt) in scope_lims.into_iter().enumerate() {
                if let Some(lim) = lim_opt {
                    if let Err(reason) = Self::check_scope_aggregate(
                        chain[idx],
                        &lim.aggregates,
                        lim.otr.as_ref(),
                        order,
                        order_notional,
                        is_reducing,
                        scope_exposure,
                        scope_orders,
                        replaces_existing,
                    ) {
                        return RiskVerdict::Rejected(reason);
                    }
                }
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
            ) {
                return RiskVerdict::Rejected(reason);
            }
        }

        RiskVerdict::Approved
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
        )
    }
}
