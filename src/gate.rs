//! Fast stateless `PreTradeGate` (`v0.1.0` compatible + `resting_reducing`) and
//! 6-level `HierarchicalGate` (ADR 0004).

use std::collections::BTreeMap;

use crate::limits::{
    CompiledScopeRule, ScopeLimits, ScopeOrderLedger, check_price_band_and_freshness,
    compute_order_notional,
};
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
            if limits
                .max_position_abs
                .is_some_and(|max| max < 0 || new_position.unsigned_abs() > max.unsigned_abs())
            {
                return RiskVerdict::Rejected(RejectReason::PositionLimitExceeded);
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
/// Enforces **I6** (strict hierarchy monotonicity) and evaluates each scope's aggregate limits
/// independently against that scope's own exposure (`ScopeExposureView` + `ScopeOrderLedger`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct HierarchicalGate {
    global: ScopeLimits,
    scopes: BTreeMap<ScopeKey, ScopeLimits>,
    dense_instruments: Vec<Option<ScopeLimits>>,
    config_epoch: u64,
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
                aggregates: crate::limits::ScopeAggregateThresholds {
                    max_open_orders: None,
                    max_position_abs: None,
                    max_gross_notional: None,
                    max_net_notional: None,
                    max_leverage_bps: None,
                },
                otr: None,
                restricted: false,
            },
            scopes: BTreeMap::new(),
            dense_instruments: Vec::new(),
            config_epoch: 1,
        }
    }

    /// Returns the monotonic configuration epoch incremented on every rule change.
    #[must_use]
    pub const fn config_epoch(&self) -> u64 {
        self.config_epoch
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
        match scope {
            ScopeKey::Global => self.global = limits,
            ScopeKey::Instrument(id) => {
                if let Ok(idx) = usize::try_from(id.0) {
                    if idx < DENSE_LIMIT {
                        if idx >= self.dense_instruments.len() {
                            self.dense_instruments.resize(idx + 1, None);
                        }
                        self.dense_instruments[idx] = Some(limits);
                        return Ok(());
                    }
                }
                self.scopes.insert(scope, limits);
            }
            other => {
                self.scopes.insert(other, limits);
            }
        }
        Ok(())
    }

    #[inline]
    fn get_scope(&self, scope: ScopeKey) -> Option<&ScopeLimits> {
        match scope {
            ScopeKey::Global => Some(&self.global),
            ScopeKey::Instrument(id) => {
                if let Ok(idx) = usize::try_from(id.0) {
                    if idx < DENSE_LIMIT {
                        return self.dense_instruments.get(idx).and_then(|o| o.as_ref());
                    }
                }
                self.scopes.get(&scope)
            }
            other => self.scopes.get(&other),
        }
    }

    /// Compiles the effective rule across all 6 scopes into a zero-allocation stack struct.
    #[must_use]
    pub fn compile_rule(&self, ctx: &RiskContext) -> CompiledScopeRule {
        let mut compiled = CompiledScopeRule {
            epoch: self.config_epoch,
            ..CompiledScopeRule::default()
        };
        for scope_key in ctx.scope_chain() {
            if let Some(lim) = self.get_scope(scope_key) {
                compiled.scalar.merge_scope(lim);
                if lim.has_aggregates() {
                    compiled.aggregates.push(scope_key, lim.aggregates, lim.otr);
                }
            }
        }
        compiled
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
        if order.qty_lots == 0 && !order.is_cancel {
            return RiskVerdict::Rejected(RejectReason::ZeroQuantity);
        }

        let rule = self.compile_rule(ctx);
        if order.is_cancel {
            return RiskVerdict::Approved;
        }

        if rule.scalar.restricted {
            return RiskVerdict::Rejected(RejectReason::InstrumentRestricted);
        }
        if rule.scalar.kill_switch == KillSwitchMode::Halted {
            return RiskVerdict::Rejected(RejectReason::KillSwitchHalted);
        }

        let is_reducing = is_per_instrument_reducing(
            order.kind,
            order.side,
            order.qty_lots,
            current_instrument_position,
            resting_reducing,
        );
        if rule.scalar.kill_switch == KillSwitchMode::ReduceOnly && !is_reducing {
            return RiskVerdict::Rejected(RejectReason::ReduceOnlyRequired);
        }

        if rule
            .scalar
            .max_order_qty
            .is_some_and(|max| order.qty_lots > max)
        {
            return RiskVerdict::Rejected(RejectReason::OrderQtyExceeded);
        }

        let order_notional = match compute_order_notional(order) {
            Ok(n) => n,
            Err(reason) => return RiskVerdict::Rejected(reason),
        };
        if rule
            .scalar
            .max_order_notional
            .is_some_and(|max| order_notional > max)
        {
            return RiskVerdict::Rejected(RejectReason::OrderNotionalExceeded);
        }

        if rule.scalar.price_band_bps.is_some() || rule.scalar.max_md_age_ns.is_some() {
            let Some(q) = quote else {
                return RiskVerdict::Rejected(RejectReason::StaleMarketData);
            };
            if let Err(reason) = check_price_band_and_freshness(
                order.side,
                order.limit_price_ticks,
                q,
                now,
                rule.scalar.max_md_age_ns,
                rule.scalar.price_band_bps,
            ) {
                return RiskVerdict::Rejected(reason);
            }
        }

        // Check every scope's aggregate thresholds individually against its own state.
        let order_signed_notional = match i128::try_from(order_notional) {
            Ok(n) => match order.side {
                Side::Buy => n,
                Side::Sell => match n.checked_neg() {
                    Some(neg) => neg,
                    None => return RiskVerdict::Rejected(RejectReason::ArithmeticOverflow),
                },
            },
            Err(_) => return RiskVerdict::Rejected(RejectReason::ArithmeticOverflow),
        };

        for &(scope_key, ref thr, ref otr) in rule.aggregates.as_slice() {
            if let Err(reason) = scope_orders.check_scope(
                scope_key,
                thr.max_open_orders,
                otr.as_ref(),
                order.is_cancel,
                is_reducing,
            ) {
                return RiskVerdict::Rejected(reason);
            }

            if let Some(max_pos) = thr.max_position_abs {
                let Ok(cur_pos) =
                    scope_exposure.scope_position_lots(scope_key, order.instrument_id)
                else {
                    return RiskVerdict::Rejected(RejectReason::InvalidState);
                };
                let delta = match order.side {
                    Side::Buy => i128::from(order.qty_lots),
                    Side::Sell => -i128::from(order.qty_lots),
                };
                let Some(next_pos) = i128::from(cur_pos).checked_add(delta) else {
                    return RiskVerdict::Rejected(RejectReason::ArithmeticOverflow);
                };
                if max_pos < 0 || next_pos.unsigned_abs() > max_pos.unsigned_abs() {
                    return RiskVerdict::Rejected(RejectReason::PositionLimitExceeded);
                }
            }

            if thr.max_gross_notional.is_some() || thr.max_leverage_bps.is_some() {
                let Ok(cur_gross) = scope_exposure.scope_gross_notional(scope_key) else {
                    return RiskVerdict::Rejected(RejectReason::InvalidState);
                };
                let proj_gross = cur_gross.unsigned_abs().saturating_add(order_notional);
                if thr.max_gross_notional.is_some_and(|max| proj_gross > max) {
                    return RiskVerdict::Rejected(RejectReason::GrossNotionalExceeded);
                }
                if let Some(max_lev_bps) = thr.max_leverage_bps {
                    let Ok(Some(equity)) = scope_exposure.scope_equity_quanta(scope_key) else {
                        return RiskVerdict::Rejected(RejectReason::LeverageExceeded);
                    };
                    if equity <= 0 {
                        return RiskVerdict::Rejected(RejectReason::LeverageExceeded);
                    }
                    let Some(lhs) = proj_gross.checked_mul(10_000) else {
                        return RiskVerdict::Rejected(RejectReason::ArithmeticOverflow);
                    };
                    let Some(rhs) = equity.unsigned_abs().checked_mul(u128::from(max_lev_bps))
                    else {
                        return RiskVerdict::Rejected(RejectReason::ArithmeticOverflow);
                    };
                    if lhs > rhs {
                        return RiskVerdict::Rejected(RejectReason::LeverageExceeded);
                    }
                }
            }

            if let Some(max_net) = thr.max_net_notional {
                let Ok(cur_net) = scope_exposure.scope_net_notional(scope_key) else {
                    return RiskVerdict::Rejected(RejectReason::InvalidState);
                };
                let Some(proj_net) = cur_net.checked_add(order_signed_notional) else {
                    return RiskVerdict::Rejected(RejectReason::ArithmeticOverflow);
                };
                if proj_net.unsigned_abs() > max_net {
                    return RiskVerdict::Rejected(RejectReason::NetNotionalExceeded);
                }
            }
        }

        RiskVerdict::Approved
    }
}
