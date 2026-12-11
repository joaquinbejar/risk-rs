//! Transactional admission gate (`reserve / resize / commit / rollback / release`),
//! move-only [`AdmissionHold`], single-mint [`PrivilegedCap`], `PendingCancel` invariant,
//! and short-option buyback policies (ADR 0003 & ADR 0004).

use std::collections::BTreeMap;

use crate::gate::{HierarchicalGate, is_per_instrument_reducing};
use crate::incremental::{LinearTierTable, compute_order_risk_terms};
use crate::limits::ScopeOrderLedger;
use crate::traits::{
    AccountExposureView, FeeModel, MarginOracle, MarginQuery, RestingOrderExposure,
    ScopeExposureView, quantize_fee_quanta,
};
use crate::types::{
    AccountId, FeeTreatment, FillSubsetSemantics, InstrumentId, InstrumentKind, KillSwitchMode,
    NewOrderInput, OptionBuybackPolicy, OrderId, OrderShape, PositionEntry, PrivilegedOrigin,
    ReferenceQuote, RejectReason, RiskContext, RiskError, ScopeKey, Side, StrictCashDefaultPolicy,
    TimestampNs,
};

/// Move-only linear reservation token returned by `reserve`, `resize`, or
/// `evaluate_privileged`.
///
/// Implements neither `Copy` nor `Clone`. Must be settled exactly once via
/// `commit` or `rollback`; in debug builds, dropping an unsettled hold outside
/// an active stack unwind panics immediately (**I3**).
#[must_use = "AdmissionHold must be settled via commit() or rollback()"]
#[derive(Debug)]
pub struct AdmissionHold {
    token: u64,
    account: AccountId,
    instrument: InstrumentId,
    scope_chain: [ScopeKey; 6],
    order: NewOrderInput,
    reserved_cash: i128,
    reserved_base: u128,
    frag_loss_quanta: i128,
    raw_loss_quanta: i128,
    res_excluded: bool,
    per_lot_reserved_cash: i128,
    is_resize: bool,
    replaces_order: Option<OrderId>,
}

impl AdmissionHold {
    /// Target instrument identifier covered by this hold.
    #[must_use]
    pub const fn instrument(&self) -> InstrumentId {
        self.instrument
    }

    /// Reserved quote cash quanta covered by this hold.
    #[must_use]
    pub const fn reserved_cash(&self) -> i128 {
        self.reserved_cash
    }

    /// Reserved base inventory quanta covered by this hold.
    #[must_use]
    pub const fn reserved_base(&self) -> u128 {
        self.reserved_base
    }

    /// Target order identifier slot if this hold came from `resize`.
    #[must_use]
    pub const fn is_resize(&self) -> bool {
        self.is_resize
    }

    /// Order token identifier.
    #[must_use]
    pub const fn token(&self) -> u64 {
        self.token
    }
}

#[cfg(debug_assertions)]
impl Drop for AdmissionHold {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            panic!(
                "AdmissionHold(token={}) dropped without calling commit() or rollback()",
                self.token
            );
        }
    }
}

/// Non-forgeable capability token authorizing host-privileged risk bypasses
/// (`evaluate_privileged`).
///
/// Has no public constructor, implements neither `Copy` nor `Clone`, and is minted
/// strictly once by [`AdmissionGate::new`] (Claude R3-2, ADR 0004 §2).
#[must_use]
#[derive(Debug)]
pub struct PrivilegedCap {
    _private: (),
}

/// Configuration for [`AdmissionGate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AdmissionGateConfig {
    /// Fill-subset exposure convention (`WorstCaseFillSubset` default).
    pub fill_subset_semantics: FillSubsetSemantics,
    /// Fee treatment (`RestingFeesIncluded` default, or `Adr0014` for Xynthex parity).
    pub fee_treatment: FeeTreatment,
    /// Short-option buyback policy across both additive and scenario rules.
    pub option_buyback_policy: OptionBuybackPolicy,
    /// Minimum cash quantum unit (`>= 1`).
    pub cash_quantum: u128,
    /// Whether to mint the single [`PrivilegedCap`] capability token on construction.
    pub enable_privileged_cap: bool,
    /// Initial capacity reserved for concurrent live orders (avoids hot-path allocations).
    pub initial_order_capacity: usize,
}

impl Default for AdmissionGateConfig {
    fn default() -> Self {
        Self {
            fill_subset_semantics: FillSubsetSemantics::WorstCaseFillSubset,
            fee_treatment: FeeTreatment::RestingFeesIncluded,
            option_buyback_policy: OptionBuybackPolicy::CollateralDelta,
            cash_quantum: 1,
            enable_privileged_cap: true,
            initial_order_capacity: 256,
        }
    }
}

impl AdmissionGateConfig {
    /// Validates static configuration invariants (rejecting `(AllOrdersFilled,
    /// RestingFeesIncluded)` and `cash_quantum == 0`).
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] on invalid combinations.
    pub const fn validate(&self) -> Result<(), RiskError> {
        if self.cash_quantum == 0 {
            return Err(RiskError::InvalidConfig("cash_quantum must be positive"));
        }
        if matches!(
            (self.fill_subset_semantics, self.fee_treatment),
            (
                FillSubsetSemantics::AllOrdersFilled,
                FeeTreatment::RestingFeesIncluded
            )
        ) {
            return Err(RiskError::InvalidConfig(
                "(AllOrdersFilled, RestingFeesIncluded) is rejected; use Adr0014 for AllOrdersFilled",
            ));
        }
        Ok(())
    }
}

/// Internal live committed order tracked until terminal `release`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LiveOrder {
    order_id: OrderId,
    account: AccountId,
    scope_chain: [ScopeKey; 6],
    order: NewOrderInput,
    remaining_lots: u64,
    reserved_cash: i128,
    reserved_base: u128,
    per_lot_reserved_cash: i128,
    frag_loss_quanta: i128,
    raw_loss_quanta: i128,
    res_excluded: bool,
    booked_cash_and_fees: i128,
    initial_reserved_total: i128,
    pending_cancel: bool,
    active: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct AccountReserve {
    reserved_cash: i128,
    reserved_base: u128,
}

/// Abstract transactional admission trait matching ADR 0003 §1 / Architecture §4.
pub trait AdmissionEngine {
    /// Reserves collateral/limits for a candidate new order, returning a move-only [`AdmissionHold`].
    #[allow(clippy::too_many_arguments)]
    fn reserve(
        &mut self,
        ctx: &RiskContext,
        order: &NewOrderInput,
        account_exposure: &dyn AccountExposureView,
        scope_exposure: &dyn ScopeExposureView,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
        quote: Option<&ReferenceQuote>,
        now: TimestampNs,
    ) -> Result<AdmissionHold, RejectReason>;

    /// Evaluates an in-flight replace from host-supplied `old` shape to `new_shape`.
    #[allow(clippy::too_many_arguments)]
    fn resize(
        &mut self,
        ctx: &RiskContext,
        order_id: OrderId,
        old: &OrderShape,
        new_shape: &OrderShape,
        account_exposure: &dyn AccountExposureView,
        scope_exposure: &dyn ScopeExposureView,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
        quote: Option<&ReferenceQuote>,
        now: TimestampNs,
    ) -> Result<AdmissionHold, RejectReason>;

    /// Commits a settled [`AdmissionHold`] into resting state under `order_id`.
    fn commit(&mut self, hold: AdmissionHold, order_id: OrderId);

    /// Rolls back an unsettled [`AdmissionHold`] with zero mutation to committed state.
    fn rollback(&mut self, hold: AdmissionHold);

    /// Records a partial or full fill against resting `order_id` and updates remaining reserves.
    fn on_fill(
        &mut self,
        order_id: OrderId,
        filled_lots: u64,
        fill_cash_quanta: i128,
        fee_quanta: i128,
    );

    /// Releases a terminal order (`Filled`, `Cancelled`, or `Expired`) and zeroes its reserve (**I3**).
    fn release(&mut self, order_id: OrderId);

    /// Returns `true` if `order` closes its account's whole position on its instrument.
    fn closes_position(
        &self,
        account: AccountId,
        order: &NewOrderInput,
        account_exposure: &dyn AccountExposureView,
    ) -> Result<bool, RiskError>;

    /// Reconciles admission-owned open-order counts against the host's resting table (**I11**).
    fn reconcile_scope_orders(&self, host_counts: &[(ScopeKey, u32)]) -> Result<(), RiskError>;

    /// Privileged host bypass (liquidation closeout / ADL / intervention) gated by `&PrivilegedCap`.
    #[allow(clippy::too_many_arguments)]
    fn evaluate_privileged(
        &mut self,
        cap: &PrivilegedCap,
        origin: PrivilegedOrigin,
        ctx: &RiskContext,
        order: &NewOrderInput,
        account_exposure: &dyn AccountExposureView,
        fee_model: &dyn FeeModel,
    ) -> Result<AdmissionHold, RejectReason>;
}

/// Production transactional admission gate enforcing **I3**, **I4**, **I6**, **I7**, and **I10**.
#[derive(Debug, Clone)]
pub struct AdmissionGate {
    config: AdmissionGateConfig,
    tier_table: LinearTierTable,
    hierarchy: HierarchicalGate,
    scope_orders: ScopeOrderLedger,
    reserves: BTreeMap<AccountId, AccountReserve>,
    live_orders: Vec<LiveOrder>,
    dense_order_slot: Vec<Option<usize>>,
    sparse_order_slot: BTreeMap<u64, usize>,
    next_token: u64,
    resting_scratch: Vec<RestingOrderExposure>,
}

const DENSE_ORDER_LIMIT: usize = 4_096;

impl AdmissionGate {
    /// Creates an [`AdmissionGate`] and mints at most one [`PrivilegedCap`] capability token.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] when `config.validate()` fails.
    pub fn new(
        config: AdmissionGateConfig,
        tier_table: LinearTierTable,
    ) -> Result<(Self, Option<PrivilegedCap>), RiskError> {
        config.validate()?;
        let cap = if config.enable_privileged_cap {
            Some(PrivilegedCap { _private: () })
        } else {
            None
        };
        let gate = Self {
            config,
            tier_table,
            hierarchy: HierarchicalGate::new(),
            scope_orders: ScopeOrderLedger::new(),
            reserves: BTreeMap::new(),
            live_orders: Vec::with_capacity(config.initial_order_capacity),
            dense_order_slot: vec![None; DENSE_ORDER_LIMIT],
            sparse_order_slot: BTreeMap::new(),
            next_token: 1,
            resting_scratch: Vec::with_capacity(config.initial_order_capacity),
        };
        Ok((gate, cap))
    }

    /// Mutable access to underlying 6-level hierarchical limits and kill switches.
    pub fn hierarchy_mut(&mut self) -> &mut HierarchicalGate {
        &mut self.hierarchy
    }

    /// Read-only access to underlying 6-level hierarchical gate.
    #[must_use]
    pub const fn hierarchy(&self) -> &HierarchicalGate {
        &self.hierarchy
    }

    /// Read-only access to the admission-owned [`ScopeOrderLedger`].
    #[must_use]
    pub const fn scope_orders(&self) -> &ScopeOrderLedger {
        &self.scope_orders
    }

    /// Pre-registers `(account, scope_chain)` entries so hot-path checks/commits do `0` allocs.
    pub fn pre_register(&mut self, account: AccountId, scope_chain: &[ScopeKey; 6]) {
        self.reserves.entry(account).or_default();
        for &s in scope_chain {
            self.scope_orders.register_scope(s);
        }
    }

    /// Marks an existing resting order as `PendingCancel` while keeping **all** its
    /// reserves, `resting_reducing` lots, and open-order counts intact until `release` (Claude R4).
    ///
    /// # Errors
    /// Returns [`RiskError::OrderNotFound`] if `order_id` is not active.
    pub fn mark_pending_cancel(&mut self, order_id: OrderId) -> Result<(), RiskError> {
        let Some(slot) = self.find_slot(order_id) else {
            return Err(RiskError::OrderNotFound(order_id.0));
        };
        self.live_orders[slot].pending_cancel = true;
        Ok(())
    }

    /// Returns total currently reserved `(cash_quanta, base_quanta)` for `account`.
    #[must_use]
    pub fn account_reserved(&self, account: AccountId) -> (i128, u128) {
        self.reserves
            .get(&account)
            .map_or((0, 0), |r| (r.reserved_cash, r.reserved_base))
    }

    /// Returns cumulative booked cash+fees on resting order `order_id` (for testing **I4**).
    #[must_use]
    pub fn order_booking_stats(&self, order_id: OrderId) -> Option<(u64, i128, i128, i128)> {
        self.find_slot(order_id).map(|slot| {
            let o = &self.live_orders[slot];
            (
                o.remaining_lots,
                o.reserved_cash,
                o.booked_cash_and_fees,
                o.initial_reserved_total,
            )
        })
    }

    /// Evaluates portfolio risk-reducing inequality `order_cost_term + b_after <= b_before` (XM3-13b)
    /// honoring the gate's active `FeeTreatment`.
    pub fn check_portfolio_xm3_13b(
        &self,
        order: &NewOrderInput,
        b_before: i128,
        b_after: i128,
        fee_model: &dyn FeeModel,
    ) -> Result<bool, RejectReason> {
        let (_, _, _, _, per_lot_signed) = compute_order_risk_terms(
            order.instrument_id,
            order.kind,
            order.side,
            order.qty_lots,
            order.limit_price_ticks,
            order.mark_price_ticks,
            order.index_price_ticks,
            order.lot_size,
            order.contract_num,
            order.contract_den,
            self.config.cash_quantum,
            self.config.fee_treatment,
            fee_model,
        )?;
        let order_term = i128::from(order.qty_lots)
            .checked_mul(per_lot_signed)
            .ok_or(RejectReason::ArithmeticOverflow)?;
        let lhs = order_term
            .checked_add(b_after)
            .ok_or(RejectReason::ArithmeticOverflow)?;
        Ok(lhs <= b_before)
    }

    fn find_slot(&self, order_id: OrderId) -> Option<usize> {
        if let Ok(idx) = usize::try_from(order_id.0) {
            if idx < DENSE_ORDER_LIMIT {
                return self.dense_order_slot[idx];
            }
        }
        self.sparse_order_slot.get(&order_id.0).copied()
    }

    fn insert_slot(&mut self, order_id: OrderId, slot: usize) {
        if let Ok(idx) = usize::try_from(order_id.0) {
            if idx < DENSE_ORDER_LIMIT {
                self.dense_order_slot[idx] = Some(slot);
                return;
            }
        }
        self.sparse_order_slot.insert(order_id.0, slot);
    }

    fn remove_slot(&mut self, order_id: OrderId) {
        if let Ok(idx) = usize::try_from(order_id.0) {
            if idx < DENSE_ORDER_LIMIT {
                self.dense_order_slot[idx] = None;
                return;
            }
        }
        self.sparse_order_slot.remove(&order_id.0);
    }

    fn alloc_order_slot(&mut self, entry: LiveOrder) -> usize {
        for (idx, item) in self.live_orders.iter_mut().enumerate() {
            if !item.active {
                *item = entry;
                return idx;
            }
        }
        self.live_orders.push(entry);
        self.live_orders.len() - 1
    }

    /// Aggregates `(buys, sells, reducing_buys, reducing_sells, resting_req, resting_res)` across
    /// active resting orders for `account`, optionally excluding `skip_order`.
    fn collect_resting(
        &mut self,
        account: AccountId,
        instrument: InstrumentId,
        cur_pos: i64,
        skip_order: Option<OrderId>,
    ) -> (u64, u64, u64, i128) {
        self.resting_scratch.clear();
        let mut resting_reducing = 0_u64;
        let mut line_buys = 0_u64;
        let mut line_sells = 0_u64;
        let mut existing_res = 0_i128;

        for ord in &self.live_orders {
            if !ord.active || ord.account != account || skip_order == Some(ord.order_id) {
                continue;
            }
            existing_res = existing_res.saturating_add(ord.reserved_cash);
            if ord.order.instrument_id == instrument {
                match ord.order.side {
                    Side::Buy => {
                        line_buys = line_buys.saturating_add(ord.remaining_lots);
                        if cur_pos < 0 {
                            resting_reducing = resting_reducing.saturating_add(ord.remaining_lots);
                        }
                    }
                    Side::Sell => {
                        line_sells = line_sells.saturating_add(ord.remaining_lots);
                        if cur_pos > 0 {
                            resting_reducing = resting_reducing.saturating_add(ord.remaining_lots);
                        }
                    }
                }
            }
            self.resting_scratch.push(RestingOrderExposure {
                instrument_id: ord.order.instrument_id,
                kind: ord.order.kind,
                side: ord.order.side,
                qty_lots: ord.remaining_lots,
                limit_price_ticks: ord.order.limit_price_ticks,
                mark_price_ticks: ord.order.mark_price_ticks,
                index_price_ticks: ord.order.index_price_ticks,
                lot_size: ord.order.lot_size,
                contract_num: ord.order.contract_num,
                contract_den: ord.order.contract_den,
                tick_size: ord.order.tick_size,
                frag_loss_quanta: ord.frag_loss_quanta,
                raw_loss_quanta: ord.raw_loss_quanta,
                res_excluded: ord.res_excluded,
                res_quanta: ord.reserved_cash,
            });
        }
        (line_buys, line_sells, resting_reducing, existing_res)
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_and_build_hold(
        &mut self,
        ctx: &RiskContext,
        order: &NewOrderInput,
        account_exposure: &dyn AccountExposureView,
        scope_exposure: Option<&dyn ScopeExposureView>,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
        quote: Option<&ReferenceQuote>,
        now: TimestampNs,
        is_privileged: bool,
        replaces_order: Option<OrderId>,
    ) -> Result<AdmissionHold, RejectReason> {
        if order.qty_lots == 0 {
            return Err(RejectReason::ZeroQuantity);
        }
        let positions = account_exposure
            .open_positions(ctx.account)
            .map_err(|_| RejectReason::InvalidState)?;
        let collateral = account_exposure
            .collateral_quanta(ctx.account)
            .map_err(|_| RejectReason::InvalidState)?;
        let cash = account_exposure
            .cash_quanta(ctx.account)
            .map_err(|_| RejectReason::InvalidState)?;
        let cur_pos = account_exposure
            .position_lots(ctx.account, order.instrument_id)
            .map_err(|_| RejectReason::InvalidState)?;

        let (line_buys, line_sells, resting_reducing, existing_res) =
            self.collect_resting(ctx.account, order.instrument_id, cur_pos, replaces_order);

        let rule = self.hierarchy.compile_rule(ctx);

        if !is_privileged {
            if let Some(scope_view) = scope_exposure {
                let verdict = self.hierarchy.evaluate(
                    ctx,
                    order,
                    i128::from(cur_pos),
                    resting_reducing,
                    scope_view,
                    &self.scope_orders,
                    quote,
                    now,
                );
                if let crate::types::RiskVerdict::Rejected(reason) = verdict {
                    return Err(reason);
                }
            }
        }

        let is_reducing_inst = is_per_instrument_reducing(
            order.kind,
            order.side,
            order.qty_lots,
            i128::from(cur_pos),
            resting_reducing,
        );
        let is_short_option_buyback =
            order.kind == InstrumentKind::Option && order.side == Side::Buy && is_reducing_inst;

        // Compute candidate order risk terms under active FeeTreatment & FeeModel.
        let (cand_frag_loss, cand_raw_loss, cand_res, cand_fee_term, _) = compute_order_risk_terms(
            order.instrument_id,
            order.kind,
            order.side,
            order.qty_lots,
            order.limit_price_ticks,
            order.mark_price_ticks,
            order.index_price_ticks,
            order.lot_size,
            order.contract_num,
            order.contract_den,
            self.config.cash_quantum,
            self.config.fee_treatment,
            fee_model,
        )?;

        // Common OptionBuybackPolicy::StrictCash precondition BEFORE reducing exemption
        // across BOTH additive and portfolio rules (Codex R2 #2).
        if is_short_option_buyback {
            if let OptionBuybackPolicy::StrictCash(policy) = self.config.option_buyback_policy {
                let exempt = match policy {
                    StrictCashDefaultPolicy::AllowPrivilegedOnly => is_privileged,
                    StrictCashDefaultPolicy::AllowInReduceOnly => {
                        is_privileged || rule.scalar.kill_switch == KillSwitchMode::ReduceOnly
                    }
                    StrictCashDefaultPolicy::DenyAlways => false,
                };
                if !exempt {
                    let prem_raw = u128::from(order.qty_lots)
                        .checked_mul(order.limit_price_ticks)
                        .and_then(|v| v.checked_mul(order.lot_size))
                        .and_then(|v| v.checked_mul(order.contract_num))
                        .ok_or(RejectReason::ArithmeticOverflow)?;
                    let premium = quantize_fee_quanta(
                        prem_raw,
                        order.contract_den,
                        self.config.cash_quantum,
                        true,
                    )
                    .map_err(|_| RejectReason::ArithmeticOverflow)?;
                    let cash_needed = premium
                        .checked_add(cand_fee_term)
                        .ok_or(RejectReason::ArithmeticOverflow)?;
                    if cash < cash_needed {
                        return Err(RejectReason::InsufficientCash);
                    }
                }
            }
        }

        // Spot checks: buys reserve cash principal+fees; sells reserve base inventory.
        let is_spot_buy = order.kind == InstrumentKind::Spot && order.side == Side::Buy;
        let is_spot_sell = order.kind == InstrumentKind::Spot && order.side == Side::Sell;
        let mut reserved_base = 0_u128;
        let mut reserved_cash = cand_res;
        if is_spot_buy && cash.saturating_sub(existing_res) < cand_res {
            return Err(RejectReason::InsufficientCash);
        }
        if is_spot_sell {
            let base_needed = u128::from(order.qty_lots)
                .checked_mul(order.lot_size)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let base_avail = account_exposure
                .base_quanta(ctx.account, order.instrument_id.0)
                .map_err(|_| RejectReason::InvalidState)?;
            let already_res = self
                .reserves
                .get(&ctx.account)
                .map_or(0, |r| r.reserved_base);
            let free_base =
                base_avail.saturating_sub(i128::try_from(already_res).unwrap_or(i128::MAX));
            if free_base < i128::try_from(base_needed).unwrap_or(i128::MAX) {
                return Err(RejectReason::InsufficientCollateral);
            }
            reserved_base = base_needed;
        }

        // Margin / collateral check with risk-reducing exemptions & oracle support.
        let res_excluded = is_spot_buy;
        if !is_spot_buy && !is_spot_sell {
            let lhs_fee = match self.config.fee_treatment {
                FeeTreatment::RestingFeesIncluded => 0,
                FeeTreatment::Adr0014 => cand_fee_term,
            };
            let avail_after_res = collateral
                .checked_sub(existing_res)
                .and_then(|v| v.checked_sub(lhs_fee))
                .ok_or(RejectReason::ArithmeticOverflow)?;

            if let Some(oracle_impl) = oracle {
                // Evaluate both current B(P, O) (when reducing/XM3-13b) and projected B(P, O U {cand}).
                let query_before = MarginQuery {
                    account: ctx.account,
                    collateral_quanta: collateral,
                    fee_treatment: self.config.fee_treatment,
                    positions,
                    resting_orders: &self.resting_scratch,
                    candidate: None,
                };
                let res_before = oracle_impl
                    .evaluate_margin(&query_before)
                    .map_err(|_| RejectReason::InvalidState)?;

                let cand_exp = RestingOrderExposure {
                    instrument_id: order.instrument_id,
                    kind: order.kind,
                    side: order.side,
                    qty_lots: order.qty_lots,
                    limit_price_ticks: order.limit_price_ticks,
                    mark_price_ticks: order.mark_price_ticks,
                    index_price_ticks: order.index_price_ticks,
                    lot_size: order.lot_size,
                    contract_num: order.contract_num,
                    contract_den: order.contract_den,
                    tick_size: order.tick_size,
                    frag_loss_quanta: cand_frag_loss,
                    raw_loss_quanta: cand_raw_loss,
                    res_excluded,
                    res_quanta: cand_res,
                };
                self.resting_scratch.push(cand_exp);
                let query_after = MarginQuery {
                    account: ctx.account,
                    collateral_quanta: collateral,
                    fee_treatment: self.config.fee_treatment,
                    positions,
                    resting_orders: &self.resting_scratch,
                    candidate: Some(order),
                };
                let res_after = oracle_impl
                    .evaluate_margin(&query_after)
                    .map_err(|_| RejectReason::InvalidState)?;
                self.resting_scratch.pop();

                let req_delta_free = avail_after_res >= res_after.required_with_orders;
                if !req_delta_free {
                    // Check portfolio XM3-13b risk-reducing exemption if applicable.
                    if is_reducing_inst {
                        let xm3_ok = self.check_portfolio_xm3_13b(
                            order,
                            res_before.required_with_orders,
                            res_after.required_with_orders,
                            fee_model,
                        )?;
                        if !xm3_ok {
                            return Err(RejectReason::InsufficientCollateral);
                        }
                    } else {
                        return Err(RejectReason::InsufficientCollateral);
                    }
                }
            } else {
                // Built-in additive margin evaluator matching IncrementalAccountCache & WorstCaseFillSubset/AllOrdersFilled.
                let (cur_req_total, cand_req_total) = self.eval_additive_margin(
                    positions,
                    cur_pos,
                    order,
                    line_buys,
                    line_sells,
                    cand_frag_loss,
                    cand_raw_loss,
                )?;

                let free_collateral = collateral.saturating_sub(existing_res);
                let exempt_additive = if is_reducing_inst {
                    if is_short_option_buyback {
                        match self.config.option_buyback_policy {
                            OptionBuybackPolicy::PerInstrumentExemption => true,
                            OptionBuybackPolicy::CollateralDelta
                            | OptionBuybackPolicy::StrictCash(_) => {
                                let loss_check = match self.config.fee_treatment {
                                    FeeTreatment::RestingFeesIncluded => cand_frag_loss,
                                    FeeTreatment::Adr0014 => cand_raw_loss.max(0) + lhs_fee,
                                };
                                let free_before = free_collateral.saturating_sub(cur_req_total);
                                loss_check <= free_before
                            }
                        }
                    } else {
                        // Futures / perps / long-option sells exempt under additive rules.
                        true
                    }
                } else {
                    false
                };

                if !exempt_additive && avail_after_res < cand_req_total {
                    return Err(RejectReason::InsufficientCollateral);
                }
            }

            if !is_spot_buy {
                reserved_cash = match self.config.fee_treatment {
                    FeeTreatment::RestingFeesIncluded => cand_frag_loss,
                    FeeTreatment::Adr0014 => cand_raw_loss.max(0).saturating_add(cand_fee_term),
                };
            }
        }

        let per_lot_reserved_cash = if order.qty_lots > 0 {
            reserved_cash / i128::from(order.qty_lots)
        } else {
            0
        };

        let token = self.next_token;
        self.next_token = self.next_token.wrapping_add(1);

        Ok(AdmissionHold {
            token,
            account: ctx.account,
            instrument: order.instrument_id,
            scope_chain: ctx.scope_chain(),
            order: *order,
            reserved_cash,
            reserved_base,
            frag_loss_quanta: cand_frag_loss,
            raw_loss_quanta: cand_raw_loss,
            res_excluded,
            per_lot_reserved_cash,
            is_resize: replaces_order.is_some(),
            replaces_order,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_additive_margin(
        &self,
        positions: &[PositionEntry],
        cur_pos: i64,
        cand: &NewOrderInput,
        target_resting_buys: u64,
        target_resting_sells: u64,
        cand_frag_loss: i128,
        cand_raw_loss: i128,
    ) -> Result<(i128, i128), RejectReason> {
        let mut total_before = 0_i128;
        let mut total_after = 0_i128;
        let mut seen_target = false;

        for pos in positions {
            if pos.kind == InstrumentKind::Spot {
                continue;
            }
            let (buys, sells, extra_loss) = if pos.instrument_id == cand.instrument_id {
                seen_target = true;
                match cand.side {
                    Side::Buy => (
                        target_resting_buys.saturating_add(cand.qty_lots),
                        target_resting_sells,
                        match self.config.fee_treatment {
                            FeeTreatment::RestingFeesIncluded => cand_frag_loss,
                            FeeTreatment::Adr0014 => cand_raw_loss.max(0),
                        },
                    ),
                    Side::Sell => (
                        target_resting_buys,
                        target_resting_sells.saturating_add(cand.qty_lots),
                        match self.config.fee_treatment {
                            FeeTreatment::RestingFeesIncluded => cand_frag_loss,
                            FeeTreatment::Adr0014 => cand_raw_loss.max(0),
                        },
                    ),
                }
            } else {
                (0, 0, 0)
            };

            let q = i128::from(pos.position_lots);
            let resting_loss_sum: i128 = self
                .resting_scratch
                .iter()
                .filter(|r| r.instrument_id == pos.instrument_id && !r.res_excluded)
                .map(|r| match self.config.fee_treatment {
                    FeeTreatment::RestingFeesIncluded => r.frag_loss_quanta,
                    FeeTreatment::Adr0014 => r.raw_loss_quanta.max(0),
                })
                .sum();

            let (im_before, im_after) = match self.config.fill_subset_semantics {
                FillSubsetSemantics::WorstCaseFillSubset => {
                    let b0 = i128::from(target_resting_buys);
                    let s0 = i128::from(target_resting_sells);
                    let (im_q, _) = self
                        .tier_table
                        .margin_for_lots(
                            q,
                            pos.mark_price_ticks,
                            pos.lot_size,
                            pos.contract_num,
                            pos.contract_den,
                        )
                        .map_err(|_| RejectReason::ArithmeticOverflow)?;
                    let (im_qb, _) = if pos.instrument_id == cand.instrument_id {
                        self.tier_table
                            .margin_for_lots(
                                q + i128::from(buys),
                                pos.mark_price_ticks,
                                pos.lot_size,
                                pos.contract_num,
                                pos.contract_den,
                            )
                            .map_err(|_| RejectReason::ArithmeticOverflow)?
                    } else {
                        self.tier_table
                            .margin_for_lots(
                                q + b0,
                                pos.mark_price_ticks,
                                pos.lot_size,
                                pos.contract_num,
                                pos.contract_den,
                            )
                            .map_err(|_| RejectReason::ArithmeticOverflow)?
                    };
                    let (im_qs, _) = if pos.instrument_id == cand.instrument_id {
                        self.tier_table
                            .margin_for_lots(
                                q - i128::from(sells),
                                pos.mark_price_ticks,
                                pos.lot_size,
                                pos.contract_num,
                                pos.contract_den,
                            )
                            .map_err(|_| RejectReason::ArithmeticOverflow)?
                    } else {
                        self.tier_table
                            .margin_for_lots(
                                q - s0,
                                pos.mark_price_ticks,
                                pos.lot_size,
                                pos.contract_num,
                                pos.contract_den,
                            )
                            .map_err(|_| RejectReason::ArithmeticOverflow)?
                    };
                    let im_b = if pos.instrument_id == cand.instrument_id {
                        let (ib0, _) = self
                            .tier_table
                            .margin_for_lots(
                                q + b0,
                                pos.mark_price_ticks,
                                pos.lot_size,
                                pos.contract_num,
                                pos.contract_den,
                            )
                            .map_err(|_| RejectReason::ArithmeticOverflow)?;
                        let (is0, _) = self
                            .tier_table
                            .margin_for_lots(
                                q - s0,
                                pos.mark_price_ticks,
                                pos.lot_size,
                                pos.contract_num,
                                pos.contract_den,
                            )
                            .map_err(|_| RejectReason::ArithmeticOverflow)?;
                        im_q.max(ib0).max(is0)
                    } else {
                        im_q.max(im_qb).max(im_qs)
                    };
                    (
                        im_b + resting_loss_sum,
                        im_q.max(im_qb).max(im_qs) + resting_loss_sum + extra_loss,
                    )
                }
                FillSubsetSemantics::AllOrdersFilled => {
                    let net_before = q + self
                        .resting_scratch
                        .iter()
                        .filter(|r| r.instrument_id == pos.instrument_id)
                        .map(|r| match r.side {
                            Side::Buy => i128::from(r.qty_lots),
                            Side::Sell => -i128::from(r.qty_lots),
                        })
                        .sum::<i128>();
                    let cand_delta = if pos.instrument_id == cand.instrument_id {
                        match cand.side {
                            Side::Buy => i128::from(cand.qty_lots),
                            Side::Sell => -i128::from(cand.qty_lots),
                        }
                    } else {
                        0
                    };
                    let (ib, _) = self
                        .tier_table
                        .margin_for_lots(
                            net_before,
                            pos.mark_price_ticks,
                            pos.lot_size,
                            pos.contract_num,
                            pos.contract_den,
                        )
                        .map_err(|_| RejectReason::ArithmeticOverflow)?;
                    let (ia, _) = self
                        .tier_table
                        .margin_for_lots(
                            net_before + cand_delta,
                            pos.mark_price_ticks,
                            pos.lot_size,
                            pos.contract_num,
                            pos.contract_den,
                        )
                        .map_err(|_| RejectReason::ArithmeticOverflow)?;
                    (ib + resting_loss_sum, ia + resting_loss_sum + extra_loss)
                }
            };
            total_before = total_before.saturating_add(im_before);
            total_after = total_after.saturating_add(im_after);
        }

        if !seen_target {
            let (buys, sells) = match cand.side {
                Side::Buy => (
                    target_resting_buys.saturating_add(cand.qty_lots),
                    target_resting_sells,
                ),
                Side::Sell => (
                    target_resting_buys,
                    target_resting_sells.saturating_add(cand.qty_lots),
                ),
            };
            let q = i128::from(cur_pos);
            let resting_loss_sum: i128 = self
                .resting_scratch
                .iter()
                .filter(|r| r.instrument_id == cand.instrument_id && !r.res_excluded)
                .map(|r| match self.config.fee_treatment {
                    FeeTreatment::RestingFeesIncluded => r.frag_loss_quanta,
                    FeeTreatment::Adr0014 => r.raw_loss_quanta.max(0),
                })
                .sum();
            let cand_loss = match self.config.fee_treatment {
                FeeTreatment::RestingFeesIncluded => cand_frag_loss,
                FeeTreatment::Adr0014 => cand_raw_loss.max(0),
            };
            let (im_b, im_a) = match self.config.fill_subset_semantics {
                FillSubsetSemantics::WorstCaseFillSubset => {
                    let (im_q, _) = self
                        .tier_table
                        .margin_for_lots(
                            q,
                            cand.mark_price_ticks,
                            cand.lot_size,
                            cand.contract_num,
                            cand.contract_den,
                        )
                        .map_err(|_| RejectReason::ArithmeticOverflow)?;
                    let (im_qb, _) = self
                        .tier_table
                        .margin_for_lots(
                            q + i128::from(buys),
                            cand.mark_price_ticks,
                            cand.lot_size,
                            cand.contract_num,
                            cand.contract_den,
                        )
                        .map_err(|_| RejectReason::ArithmeticOverflow)?;
                    let (im_qs, _) = self
                        .tier_table
                        .margin_for_lots(
                            q - i128::from(sells),
                            cand.mark_price_ticks,
                            cand.lot_size,
                            cand.contract_num,
                            cand.contract_den,
                        )
                        .map_err(|_| RejectReason::ArithmeticOverflow)?;
                    let (ib0, _) = self
                        .tier_table
                        .margin_for_lots(
                            q + i128::from(target_resting_buys),
                            cand.mark_price_ticks,
                            cand.lot_size,
                            cand.contract_num,
                            cand.contract_den,
                        )
                        .map_err(|_| RejectReason::ArithmeticOverflow)?;
                    let (is0, _) = self
                        .tier_table
                        .margin_for_lots(
                            q - i128::from(target_resting_sells),
                            cand.mark_price_ticks,
                            cand.lot_size,
                            cand.contract_num,
                            cand.contract_den,
                        )
                        .map_err(|_| RejectReason::ArithmeticOverflow)?;
                    (
                        im_q.max(ib0).max(is0) + resting_loss_sum,
                        im_q.max(im_qb).max(im_qs) + resting_loss_sum + cand_loss,
                    )
                }
                FillSubsetSemantics::AllOrdersFilled => {
                    let net_b =
                        q + i128::from(target_resting_buys) - i128::from(target_resting_sells);
                    let net_a = q + i128::from(buys) - i128::from(sells);
                    let (ib, _) = self
                        .tier_table
                        .margin_for_lots(
                            net_b,
                            cand.mark_price_ticks,
                            cand.lot_size,
                            cand.contract_num,
                            cand.contract_den,
                        )
                        .map_err(|_| RejectReason::ArithmeticOverflow)?;
                    let (ia, _) = self
                        .tier_table
                        .margin_for_lots(
                            net_a,
                            cand.mark_price_ticks,
                            cand.lot_size,
                            cand.contract_num,
                            cand.contract_den,
                        )
                        .map_err(|_| RejectReason::ArithmeticOverflow)?;
                    (ib + resting_loss_sum, ia + resting_loss_sum + cand_loss)
                }
            };
            total_before = total_before.saturating_add(im_b);
            total_after = total_after.saturating_add(im_a);
        }

        Ok((total_before, total_after))
    }
}

impl AdmissionEngine for AdmissionGate {
    fn reserve(
        &mut self,
        ctx: &RiskContext,
        order: &NewOrderInput,
        account_exposure: &dyn AccountExposureView,
        scope_exposure: &dyn ScopeExposureView,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
        quote: Option<&ReferenceQuote>,
        now: TimestampNs,
    ) -> Result<AdmissionHold, RejectReason> {
        self.evaluate_and_build_hold(
            ctx,
            order,
            account_exposure,
            Some(scope_exposure),
            fee_model,
            oracle,
            quote,
            now,
            false,
            None,
        )
    }

    fn resize(
        &mut self,
        ctx: &RiskContext,
        order_id: OrderId,
        old: &OrderShape,
        new_shape: &OrderShape,
        account_exposure: &dyn AccountExposureView,
        scope_exposure: &dyn ScopeExposureView,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
        quote: Option<&ReferenceQuote>,
        now: TimestampNs,
    ) -> Result<AdmissionHold, RejectReason> {
        let Some(slot) = self.find_slot(order_id) else {
            return Err(RejectReason::InvalidState);
        };
        let prev = self.live_orders[slot].order;
        if old.side != prev.side || new_shape.qty_lots == 0 {
            return Err(RejectReason::InvalidState);
        }
        let next_order = NewOrderInput {
            side: new_shape.side,
            qty_lots: new_shape.qty_lots,
            limit_price_ticks: new_shape.limit_price_ticks,
            ..prev
        };
        let hold = self.evaluate_and_build_hold(
            ctx,
            &next_order,
            account_exposure,
            Some(scope_exposure),
            fee_model,
            oracle,
            quote,
            now,
            false,
            Some(order_id),
        )?;
        self.scope_orders.record_message(&ctx.scope_chain());
        Ok(hold)
    }

    fn commit(&mut self, hold: AdmissionHold, order_id: OrderId) {
        if let Some(old_id) = hold.replaces_order {
            if old_id == order_id {
                if let Some(slot) = self.find_slot(old_id) {
                    let prev_cash = self.live_orders[slot].reserved_cash;
                    let prev_base = self.live_orders[slot].reserved_base;
                    if let Some(acct_res) = self.reserves.get_mut(&hold.account) {
                        acct_res.reserved_cash = acct_res
                            .reserved_cash
                            .saturating_sub(prev_cash)
                            .saturating_add(hold.reserved_cash);
                        acct_res.reserved_base = acct_res
                            .reserved_base
                            .saturating_sub(prev_base)
                            .saturating_add(hold.reserved_base);
                    }
                    self.live_orders[slot] = LiveOrder {
                        order_id,
                        account: hold.account,
                        scope_chain: hold.scope_chain,
                        order: hold.order,
                        remaining_lots: hold.order.qty_lots,
                        reserved_cash: hold.reserved_cash,
                        reserved_base: hold.reserved_base,
                        per_lot_reserved_cash: hold.per_lot_reserved_cash,
                        frag_loss_quanta: hold.frag_loss_quanta,
                        raw_loss_quanta: hold.raw_loss_quanta,
                        res_excluded: hold.res_excluded,
                        booked_cash_and_fees: 0,
                        initial_reserved_total: hold.reserved_cash,
                        pending_cancel: false,
                        active: true,
                    };
                }
                core::mem::forget(hold);
                return;
            }
        }

        let entry = LiveOrder {
            order_id,
            account: hold.account,
            scope_chain: hold.scope_chain,
            order: hold.order,
            remaining_lots: hold.order.qty_lots,
            reserved_cash: hold.reserved_cash,
            reserved_base: hold.reserved_base,
            per_lot_reserved_cash: hold.per_lot_reserved_cash,
            frag_loss_quanta: hold.frag_loss_quanta,
            raw_loss_quanta: hold.raw_loss_quanta,
            res_excluded: hold.res_excluded,
            booked_cash_and_fees: 0,
            initial_reserved_total: hold.reserved_cash,
            pending_cancel: false,
            active: true,
        };
        let acct_res = self.reserves.entry(hold.account).or_default();
        acct_res.reserved_cash = acct_res.reserved_cash.saturating_add(hold.reserved_cash);
        acct_res.reserved_base = acct_res.reserved_base.saturating_add(hold.reserved_base);

        self.scope_orders.record_commit(&hold.scope_chain);
        let slot = self.alloc_order_slot(entry);
        self.insert_slot(order_id, slot);
        core::mem::forget(hold);
    }

    fn rollback(&mut self, hold: AdmissionHold) {
        core::mem::forget(hold);
    }

    fn on_fill(
        &mut self,
        order_id: OrderId,
        filled_lots: u64,
        fill_cash_quanta: i128,
        fee_quanta: i128,
    ) {
        let Some(slot) = self.find_slot(order_id) else {
            return;
        };
        let ord = &mut self.live_orders[slot];
        if !ord.active {
            return;
        }
        let filled = filled_lots.min(ord.remaining_lots);
        ord.remaining_lots -= filled;
        ord.order.qty_lots = ord.remaining_lots;
        ord.booked_cash_and_fees = ord
            .booked_cash_and_fees
            .saturating_add(fill_cash_quanta)
            .saturating_add(fee_quanta);

        // Fragmentation-safe remaining reservation: remaining lots retain full worst-case per-lot reserve.
        let new_reserved_cash =
            i128::from(ord.remaining_lots).saturating_mul(ord.per_lot_reserved_cash);
        let new_reserved_base = u128::from(ord.remaining_lots).saturating_mul(ord.order.lot_size);
        let prev_cash = ord.reserved_cash;
        let prev_base = ord.reserved_base;
        ord.reserved_cash = new_reserved_cash;
        ord.reserved_base = new_reserved_base;
        if ord.remaining_lots == 0 {
            ord.frag_loss_quanta = 0;
            ord.raw_loss_quanta = 0;
        } else {
            ord.frag_loss_quanta = new_reserved_cash;
        }

        let scope_chain = ord.scope_chain;
        let account = ord.account;
        if let Some(acct_res) = self.reserves.get_mut(&account) {
            acct_res.reserved_cash = acct_res
                .reserved_cash
                .saturating_sub(prev_cash)
                .saturating_add(new_reserved_cash);
            acct_res.reserved_base = acct_res
                .reserved_base
                .saturating_sub(prev_base)
                .saturating_add(new_reserved_base);
        }
        self.scope_orders.record_fill(&scope_chain);
    }

    fn release(&mut self, order_id: OrderId) {
        let Some(slot) = self.find_slot(order_id) else {
            return;
        };
        let ord = &mut self.live_orders[slot];
        if !ord.active {
            return;
        }
        ord.active = false;
        let account = ord.account;
        let prev_cash = ord.reserved_cash;
        let prev_base = ord.reserved_base;
        let scope_chain = ord.scope_chain;
        ord.reserved_cash = 0;
        ord.reserved_base = 0;

        if let Some(acct_res) = self.reserves.get_mut(&account) {
            acct_res.reserved_cash = acct_res.reserved_cash.saturating_sub(prev_cash);
            acct_res.reserved_base = acct_res.reserved_base.saturating_sub(prev_base);
        }
        self.scope_orders.record_release(&scope_chain);
        self.remove_slot(order_id);
    }

    fn closes_position(
        &self,
        account: AccountId,
        order: &NewOrderInput,
        account_exposure: &dyn AccountExposureView,
    ) -> Result<bool, RiskError> {
        let pos = account_exposure.position_lots(account, order.instrument_id)?;
        let q = i128::from(order.qty_lots);
        let signed_q = match order.side {
            Side::Buy => q,
            Side::Sell => -q,
        };
        Ok(i128::from(pos) + signed_q == 0 && pos != 0)
    }

    fn reconcile_scope_orders(&self, host_counts: &[(ScopeKey, u32)]) -> Result<(), RiskError> {
        self.scope_orders.reconcile_scope_orders(host_counts)
    }

    fn evaluate_privileged(
        &mut self,
        _cap: &PrivilegedCap,
        _origin: PrivilegedOrigin,
        ctx: &RiskContext,
        order: &NewOrderInput,
        account_exposure: &dyn AccountExposureView,
        fee_model: &dyn FeeModel,
    ) -> Result<AdmissionHold, RejectReason> {
        self.evaluate_and_build_hold(
            ctx,
            order,
            account_exposure,
            None,
            fee_model,
            None,
            None,
            TimestampNs(0),
            true,
            None,
        )
    }
}
