//! Commit, rollback, token rebind, and versioned reserve/resize lifecycle methods.

#[cfg(doc)]
use super::config::AdmissionGateConfig;
use super::engine::AdmissionEngine;
use super::gate::AdmissionGate;
use super::tokens::{AdmissionHold, HoldToken, ReplayToken};
use crate::traits::{AccountExposureView, FeeModel, MarginOracle, ScopeExposureView};
use crate::types::{
    InstrumentKind, NewOrderInput, OrderId, OrderShape, ReferenceQuote, RejectReason, RiskContext,
    Side, TimestampNs,
};

/// Outcome of attempting to commit an [`AdmissionHold`] via
/// [`AdmissionGate::commit_with_outcome`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum CommitOutcome {
    /// The hold was valid and committed into resting state under `order_id`.
    Committed,
    /// The hold's pending slot generation or token was stale (already settled or
    /// superseded), so the hold was forgotten without mutating resting state.
    RolledBackStale,
    /// The hold was produced by `resize`, but its target original order is no
    /// longer active (or its slot changed via ABA reuse), so the hold was rolled back.
    RolledBackResizeTargetMissing,
    /// Another live resting order already occupies `order_id` (and this hold is not
    /// an in-place resize of that `order_id`), so the hold was rolled back.
    RolledBackDuplicateOrderId,
}

impl AdmissionGate {
    /// Commits a settled [`AdmissionHold`] into resting state under `order_id`,
    /// distinguishing committed vs. specific same-gate rollback reasons while returning
    /// foreign-gate holds intact.
    ///
    /// # Errors
    /// Returns `Err(hold)` intact (without consuming or rolling back the hold) when
    /// `hold.gate_id() != self.gate_id()`, so the owning [`AdmissionGate`] can still
    /// commit or roll it back.
    #[allow(clippy::result_large_err)]
    pub fn commit_with_outcome(
        &mut self,
        hold: AdmissionHold,
        order_id: OrderId,
    ) -> Result<CommitOutcome, AdmissionHold> {
        if hold.gate_id != self.gate_id {
            return Err(hold);
        }
        let pslot = hold.pending_slot;
        let is_valid_pending = self
            .pending_holds
            .get(pslot)
            .is_some_and(|p| p.active && p.token == hold.token);
        if !is_valid_pending {
            core::mem::forget(hold);
            return Ok(CommitOutcome::RolledBackStale);
        }
        if let Some(target_id) = hold.replaces_order {
            let linked_slot = self.pending_holds[pslot].linked_live_slot;
            let target_ok = self
                .find_slot(target_id)
                .is_some_and(|s| self.live_orders[s].active && linked_slot == Some(s));
            if !target_ok {
                self.rollback(hold);
                return Ok(CommitOutcome::RolledBackResizeTargetMissing);
            }
        }
        if hold.replaces_order != Some(order_id) && self.find_slot(order_id).is_some() {
            self.rollback(hold);
            return Ok(CommitOutcome::RolledBackDuplicateOrderId);
        }
        self.commit(hold, order_id);
        Ok(CommitOutcome::Committed)
    }

    /// Commits a settled [`AdmissionHold`] into resting state under `order_id`,
    /// returning `Err(RejectReason::InvalidState)` and rolling back `hold` if
    /// `order_id` is already live (unless `hold` is an in-place resize of `order_id`),
    /// if `hold` belongs to a different [`AdmissionGate`] (#46), or if the target order
    /// of a resize is no longer active (#47).
    ///
    /// # Errors
    /// Returns [`RejectReason::InvalidState`] on foreign gate hold, duplicate live
    /// `order_id`, or missing/inactive target order during a resize.
    pub fn try_commit(
        &mut self,
        hold: AdmissionHold,
        order_id: OrderId,
    ) -> Result<(), RejectReason> {
        match self.try_commit_or_return(hold, order_id) {
            Ok(()) => Ok(()),
            Err((hold_opt, reason)) => {
                if let Some(foreign_hold) = hold_opt {
                    core::mem::forget(foreign_hold);
                }
                Err(reason)
            }
        }
    }

    /// Commits a settled [`AdmissionHold`] into resting state under `order_id`,
    /// returning `Err((Some(hold), RejectReason::InvalidState))` untouched if `hold`
    /// belongs to a different [`AdmissionGate`] (#70), or rolling back `hold` on `self`
    /// and returning `Err((None, RejectReason::InvalidState))` if `hold` is stale, its
    /// resize target is inactive, or `order_id` is already live.
    ///
    /// # Errors
    /// Returns `(Some(hold), RejectReason::InvalidState)` on foreign gate mismatch, or
    /// `(None, RejectReason::InvalidState)` on same-gate state validation errors.
    #[allow(clippy::result_large_err)]
    pub fn try_commit_or_return(
        &mut self,
        hold: AdmissionHold,
        order_id: OrderId,
    ) -> Result<(), (Option<AdmissionHold>, RejectReason)> {
        match self.commit_with_outcome(hold, order_id) {
            Ok(CommitOutcome::Committed) => Ok(()),
            Ok(
                CommitOutcome::RolledBackStale
                | CommitOutcome::RolledBackResizeTargetMissing
                | CommitOutcome::RolledBackDuplicateOrderId,
            ) => Err((None, RejectReason::InvalidState)),
            Err(foreign_hold) => Err((Some(foreign_hold), RejectReason::InvalidState)),
        }
    }

    /// Rolls back an unsettled [`AdmissionHold`] if it belongs to this [`AdmissionGate`],
    /// returning `Err((hold, RejectReason::InvalidState))` untouched on foreign `gate_id`
    /// mismatch (#70).
    ///
    /// # Errors
    /// Returns `(hold, RejectReason::InvalidState)` when `hold` was issued by a different gate.
    #[allow(clippy::result_large_err)]
    pub fn try_rollback(
        &mut self,
        hold: AdmissionHold,
    ) -> Result<(), (AdmissionHold, RejectReason)> {
        if hold.gate_id != self.gate_id {
            return Err((hold, RejectReason::InvalidState));
        }
        self.rollback(hold);
        Ok(())
    }

    /// Rolls back an unsettled pending hold on this [`AdmissionGate`] identified by its
    /// process-local [`HoldToken`], returning `true` if a matching active pending hold on
    /// this gate was found and settled (`O(1)` via self-locating gate-bound token;
    /// **I10**: 0 heap allocations, #70, #78, #92, #94, #110).
    ///
    /// Returns `false` immediately without touching local holds when `token.gate_id()`
    /// does not match `self.gate_id()`.
    ///
    /// Because `HoldToken::from_parts` is `pub(crate)` (and [`HoldToken`] fields are
    /// private without a `Deserialize` impl), external callers cannot construct a raw
    /// [`HoldToken`] directly and must obtain one from [`AdmissionHold::token`],
    /// [`AdmissionGate::rebind_token`], or [`AdmissionGate::rebind_replay_token`].
    /// Meanwhile, [`ReplayToken::from_parts`] (and [`ReplayToken`]'s `Deserialize` impl
    /// under `serde`) is intentionally public so hosts can persist and reconstruct durable
    /// journal entries; therefore [`AdmissionGateConfig::logical_gate_id`] binding guards
    /// against misrouted journal entries and accidental cross-gate replays rather than
    /// adversarial callers that deliberately construct or relabel a [`ReplayToken`] (#110).
    pub fn rollback_token(&mut self, token: HoldToken) -> bool {
        if token.gate_id != self.gate_id {
            return false;
        }
        self.rollback_raw_token_inner(token.raw_token)
    }

    /// Rolls back an unsettled pending hold on this [`AdmissionGate`] identified by its
    /// durable [`ReplayToken`], returning `true` if a matching active pending hold on this
    /// gate was found and settled (`O(1)`, zero heap allocations, #110).
    ///
    /// Checks `token.logical_gate_id() == self.config.logical_gate_id` **first** before
    /// inspecting any pending slot, returning `false` immediately on logical gate mismatch.
    ///
    /// Without [`AdmissionGateConfig::logical_gate_id`] (`None`), every unbound gate
    /// accepts every other unbound gate's [`ReplayToken`] and raw token (`None == None`),
    /// whereas setting `logical_gate_id: Some(id)` enforces logical gate binding across all
    /// rollback and rebind APIs. Because [`ReplayToken::from_parts`] (and
    /// [`ReplayToken`]'s `Deserialize` impl under `serde`) is intentionally public so
    /// hosts can persist and reconstruct durable journal entries (unlike
    /// `HoldToken::from_parts`, which is `pub(crate)`), this binding guards against
    /// misrouted journal entries and accidental cross-gate replays rather than adversarial
    /// callers that deliberately construct or relabel a [`ReplayToken`].
    pub fn rollback_replay_token(&mut self, token: ReplayToken) -> bool {
        if token.logical_gate_id != self.config.logical_gate_id {
            return false;
        }
        self.rollback_raw_token_inner(token.raw_token)
    }

    /// Rolls back an unsettled pending hold on an **unbound single-gate replica** using a
    /// pure history-only `raw_token` (`(slot_gen << 24) | pslot`) (#110).
    ///
    /// Returns `false` immediately whenever [`AdmissionGateConfig::logical_gate_id`] is
    /// `Some(_)`, enforcing logical gate binding across all rollback and rebind APIs.
    ///
    /// Without [`AdmissionGateConfig::logical_gate_id`] (`None`), every unbound gate
    /// accepts every other unbound gate's [`ReplayToken`] and raw token; multi-gate hosts
    /// should configure [`AdmissionGateConfig::logical_gate_id`] and use [`ReplayToken`]
    /// with [`AdmissionGate::rollback_replay_token`] or
    /// [`AdmissionGate::rebind_replay_token`].
    pub fn rollback_replayed_token(&mut self, raw_token: u64) -> bool {
        if self.config.logical_gate_id.is_some() {
            return false;
        }
        self.rollback_raw_token_inner(raw_token)
    }

    #[inline]
    pub(super) fn rollback_raw_token_inner(&mut self, raw_token: u64) -> bool {
        let pslot = (raw_token & 0x00FF_FFFF) as usize;
        if !self
            .pending_holds
            .get(pslot)
            .is_some_and(|p| p.active && p.token == raw_token)
        {
            return false;
        }
        self.settle_pending_hold(pslot, raw_token, true, true)
    }

    /// Binds an unbound replayed `raw_token` to this gate's process-local `gate_id` so it
    /// can be passed to [`AdmissionGate::rollback_token`] (#110).
    ///
    /// Returns `None` immediately whenever [`AdmissionGateConfig::logical_gate_id`] is
    /// `Some(_)`, and returns `Some(HoldToken::from_parts(self.gate_id, raw_token))`
    /// only when `self.config.logical_gate_id` is `None`.
    ///
    /// Without [`AdmissionGateConfig::logical_gate_id`] (`None`), every unbound gate
    /// accepts every other unbound gate's [`ReplayToken`] and raw token; multi-gate hosts
    /// should configure [`AdmissionGateConfig::logical_gate_id`] and use [`ReplayToken`]
    /// with [`AdmissionGate::rollback_replay_token`] or
    /// [`AdmissionGate::rebind_replay_token`].
    #[must_use]
    pub const fn rebind_token(&self, raw_token: u64) -> Option<HoldToken> {
        if self.config.logical_gate_id.is_some() {
            return None;
        }
        Some(HoldToken::from_parts(self.gate_id, raw_token))
    }

    /// Binds a durable [`ReplayToken`] to this gate's process-local `gate_id` so it can
    /// be passed to [`AdmissionGate::rollback_token`], verifying logical gate binding
    /// (#110).
    ///
    /// Checks `token.logical_gate_id() == self.config.logical_gate_id` **first**; returns
    /// `Some(HoldToken::from_parts(self.gate_id, token.raw_token()))` on match, else
    /// `None`.
    ///
    /// Without [`AdmissionGateConfig::logical_gate_id`] (`None`), every unbound gate
    /// accepts every other unbound gate's [`ReplayToken`] and raw token (`None == None`),
    /// whereas setting `logical_gate_id: Some(id)` enforces logical gate binding across all
    /// rollback and rebind APIs. Because [`ReplayToken::from_parts`] (and
    /// [`ReplayToken`]'s `Deserialize` impl under `serde`) is intentionally public so
    /// hosts can persist and reconstruct durable journal entries (unlike
    /// `HoldToken::from_parts`, which is `pub(crate)`), this binding guards against
    /// misrouted journal entries and accidental cross-gate replays rather than adversarial
    /// callers that deliberately construct or relabel a [`ReplayToken`].
    #[must_use]
    pub const fn rebind_replay_token(&self, token: ReplayToken) -> Option<HoldToken> {
        let matches = match (self.config.logical_gate_id, token.logical_gate_id) {
            (Some(expected), Some(actual)) => expected == actual,
            (None, None) => true,
            _ => false,
        };
        if matches {
            Some(HoldToken::from_parts(self.gate_id, token.raw_token))
        } else {
            None
        }
    }

    #[cold]
    pub(super) fn flush_unflushed_pending_to_scope_ledger(&mut self) {
        let Some(pslot) = self.unflushed_pending_slot.take() else {
            return;
        };
        let (
            active,
            in_ledger,
            scope_chain,
            instrument,
            side,
            delta_open,
            qty_lots,
            replaces_order,
            delta_buys,
            delta_sells,
            applied_notional,
        ) = {
            let ph = &self.pending_holds[pslot];
            (
                ph.active,
                ph.in_pending_scope_ledger,
                ph.scope_chain,
                ph.instrument,
                ph.side,
                ph.delta_open_orders,
                ph.qty_lots,
                ph.replaces_order,
                ph.delta_buys,
                ph.delta_sells,
                ph.applied_scope_notional,
            )
        };
        if !active || in_ledger {
            return;
        }
        let (scope_buys, scope_sells) = if replaces_order.is_none() {
            match side {
                Side::Buy => (qty_lots, 0),
                Side::Sell => (0, qty_lots),
            }
        } else {
            (delta_buys, delta_sells)
        };
        let inst_lots_slots = self.pending_scope_ledger.add_pending(
            &scope_chain,
            instrument,
            side,
            delta_open,
            scope_buys,
            scope_sells,
            applied_notional,
        );
        self.pending_holds[pslot].inst_lots_slots = inst_lots_slots;
        self.pending_holds[pslot].in_pending_scope_ledger = true;
    }

    #[inline]
    pub(super) fn settle_pending_hold(
        &mut self,
        pslot: usize,
        token: u64,
        recompute_cache: bool,
        allow_free_line: bool,
    ) -> bool {
        let Some(ph_ref) = self.pending_holds.get(pslot) else {
            return false;
        };
        if !ph_ref.active || ph_ref.token != token {
            return false;
        }
        let (
            acct_slot,
            line_slot,
            instrument,
            side,
            qty_lots,
            replaces_order,
            delta_open_orders,
            delta_reserved_cash,
            delta_reserved_base,
            delta_spot_res_cash,
            delta_buyback_cash,
            delta_buys,
            delta_sells,
            delta_frag_loss,
            delta_raw_loss_pos,
            delta_cash_buy,
            delta_cash_sell,
            applied_scope_notional,
            inst_lots_slots,
            in_ledger,
            prev_in_line,
            next_in_line,
            prev_resize_for_live,
            next_resize_for_live,
            linked_live_slot,
            scope_chain,
        ) = (
            ph_ref.acct_slot,
            ph_ref.line_slot,
            ph_ref.instrument,
            ph_ref.side,
            ph_ref.qty_lots,
            ph_ref.replaces_order,
            ph_ref.delta_open_orders,
            ph_ref.delta_reserved_cash,
            ph_ref.delta_reserved_base,
            ph_ref.delta_spot_res_cash,
            ph_ref.delta_buyback_cash,
            ph_ref.delta_buys,
            ph_ref.delta_sells,
            ph_ref.delta_frag_loss,
            ph_ref.delta_raw_loss_pos,
            ph_ref.delta_cash_buy,
            ph_ref.delta_cash_sell,
            ph_ref.applied_scope_notional,
            ph_ref.inst_lots_slots,
            ph_ref.in_pending_scope_ledger,
            ph_ref.prev_in_line,
            ph_ref.next_in_line,
            ph_ref.prev_resize_for_live,
            ph_ref.next_resize_for_live,
            ph_ref.linked_live_slot,
            ph_ref.scope_chain,
        );
        if in_ledger {
            let (scope_buys, scope_sells) = if replaces_order.is_none() {
                match side {
                    Side::Buy => (qty_lots, 0),
                    Side::Sell => (0, qty_lots),
                }
            } else {
                (delta_buys, delta_sells)
            };
            self.pending_scope_ledger.sub_pending(
                &scope_chain,
                instrument,
                side,
                delta_open_orders,
                scope_buys,
                scope_sells,
                applied_scope_notional,
                &inst_lots_slots,
            );
        } else if self.unflushed_pending_slot == Some(pslot) {
            self.unflushed_pending_slot = None;
        }
        if let Some(live_slot) = linked_live_slot {
            if let Some(prev_r) = prev_resize_for_live {
                self.pending_holds[prev_r].next_resize_for_live = next_resize_for_live;
            } else {
                self.live_orders[live_slot].pending_resize_head = next_resize_for_live;
            }
            if let Some(next_r) = next_resize_for_live {
                self.pending_holds[next_r].prev_resize_for_live = prev_resize_for_live;
            }
        }
        {
            let p = &mut self.pending_holds[pslot];
            p.active = false;
            p.in_pending_scope_ledger = false;
            p.prev_in_line = None;
            p.next_in_line = None;
            p.applied_scope_notional = 0;
            p.prev_resize_for_live = None;
            p.next_resize_for_live = None;
            p.linked_live_slot = None;
        }

        if let Some(prev_s) = prev_in_line {
            self.pending_holds[prev_s].next_in_line = next_in_line;
        } else {
            self.acct_lines[line_slot].head_pending_in_line = next_in_line;
        }
        if let Some(next_s) = next_in_line {
            self.pending_holds[next_s].prev_in_line = prev_in_line;
        }

        {
            let acct = &mut self.accounts[acct_slot];
            acct.pending_reserved_cash -= delta_reserved_cash;
            acct.pending_reserved_base -= delta_reserved_base;
            acct.pending_spot_res_cash -= delta_spot_res_cash;
            acct.pending_buyback_cash -= delta_buyback_cash;
            acct.pending_open_orders = acct.pending_open_orders.saturating_sub(delta_open_orders);
        }

        {
            let l = &mut self.acct_lines[line_slot];
            l.pending_buys -= delta_buys;
            l.pending_sells -= delta_sells;
            l.pending_frag_loss -= delta_frag_loss;
            l.pending_raw_loss_pos -= delta_raw_loss_pos;
            l.pending_cash_buy -= delta_cash_buy;
            l.pending_cash_sell -= delta_cash_sell;
            l.pending_base -= delta_reserved_base;
            l.pending_order_count = l.pending_order_count.saturating_sub(1);
        }
        if recompute_cache {
            self.update_line_cached_req(acct_slot, line_slot);
        }
        if allow_free_line {
            self.maybe_free_line(acct_slot, line_slot);
        }

        self.free_pending_slots.push(pslot);
        self.active_pending_count = self.active_pending_count.saturating_sub(1);
        true
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_live_order_to_line_slot(
        &mut self,
        acct_slot: usize,
        line_slot: usize,
        kind: InstrumentKind,
        side: Side,
        remaining_lots: u64,
        reserved_base: u128,
        frag_loss_quanta: i128,
        raw_loss_quanta: i128,
        cash_net_quanta: i128,
        mark_price_ticks: u128,
        index_price_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
        mark_seq: u64,
        add: bool,
        update_cache: bool,
        allow_free: bool,
    ) {
        let is_non_spot = kind != InstrumentKind::Spot;
        {
            let l = &mut self.acct_lines[line_slot];
            if add {
                let prev_order_count = l.live_order_count.saturating_add(l.pending_order_count);
                l.live_order_count = l.live_order_count.saturating_add(1);
                l.committed_base += reserved_base;
                if is_non_spot {
                    match side {
                        Side::Buy => {
                            l.resting_buys += remaining_lots;
                            l.resting_cash_buy += cash_net_quanta;
                        }
                        Side::Sell => {
                            l.resting_sells += remaining_lots;
                            l.resting_cash_sell += cash_net_quanta;
                        }
                    }
                    l.resting_frag_loss += frag_loss_quanta;
                    l.resting_raw_loss_pos += raw_loss_quanta.max(0);
                }
                l.kind = kind;
                l.lot_size = lot_size;
                l.contract_num = contract_num;
                l.contract_den = contract_den;
                if prev_order_count == 0 || l.last_mark_seq == mark_seq {
                    l.mark_price_ticks = mark_price_ticks;
                    l.index_price_ticks = index_price_ticks;
                    l.last_mark_seq = mark_seq;
                }
            } else {
                l.live_order_count = l.live_order_count.saturating_sub(1);
                l.committed_base = l.committed_base.saturating_sub(reserved_base);
                if is_non_spot {
                    match side {
                        Side::Buy => {
                            l.resting_buys = l.resting_buys.saturating_sub(remaining_lots);
                            l.resting_cash_buy -= cash_net_quanta;
                        }
                        Side::Sell => {
                            l.resting_sells = l.resting_sells.saturating_sub(remaining_lots);
                            l.resting_cash_sell -= cash_net_quanta;
                        }
                    }
                    l.resting_frag_loss -= frag_loss_quanta;
                    l.resting_raw_loss_pos -= raw_loss_quanta.max(0);
                }
            }
        }
        if add {
            self.sync_line_inst_watch(line_slot);
        }
        if update_cache {
            self.update_line_cached_req(acct_slot, line_slot);
        }
        if !add && allow_free {
            self.maybe_free_line(acct_slot, line_slot);
        }
    }

    #[inline]
    pub(super) fn mint_token(&mut self, pslot: usize) -> Result<(u64, u64), RejectReason> {
        if pslot >= (1 << 24) {
            return Err(RejectReason::ArithmeticOverflow);
        }
        let mut slot_gen = self.pending_holds.get(pslot).map_or(1, |p| p.next_gen);
        let mut raw_token = ((slot_gen & 0x0000_00FF_FFFF_FFFF) << 24) | (pslot as u64);
        if raw_token == 0 {
            slot_gen = slot_gen.wrapping_add(1);
            raw_token = ((slot_gen & 0x0000_00FF_FFFF_FFFF) << 24) | (pslot as u64);
        }
        let next_gen = slot_gen.wrapping_add(1);
        if let Some(slot) = self.pending_holds.get_mut(pslot) {
            slot.next_gen = next_gen;
        }
        Ok((raw_token, next_gen))
    }

    /// Reserves collateral/limits for a candidate new order, skipping the host
    /// `open_positions` sweep when `positions_version` matches the account's last
    /// synchronized version (**I10**, #27).
    ///
    /// # Errors
    /// Returns [`RejectReason`] when risk, collateral, or input invariants reject the order.
    #[allow(clippy::too_many_arguments)]
    pub fn reserve_with_positions_version(
        &mut self,
        ctx: &RiskContext,
        order: &NewOrderInput,
        account_exposure: &dyn AccountExposureView,
        scope_exposure: &dyn ScopeExposureView,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
        quote: Option<&ReferenceQuote>,
        now: TimestampNs,
        positions_version: u64,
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
            Some(positions_version),
            None,
        )
    }

    /// Evaluates an in-flight replace from host-supplied `old` shape to `new_shape`,
    /// skipping the host `open_positions` sweep when `positions_version` matches the
    /// account's last synchronized version (**I10**, #27).
    ///
    /// # Errors
    /// Returns [`RejectReason`] when risk, collateral, or input invariants reject the resize.
    #[allow(clippy::too_many_arguments)]
    pub fn resize_with_positions_version(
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
        positions_version: u64,
    ) -> Result<AdmissionHold, RejectReason> {
        self.resize_inner(
            ctx,
            order_id,
            old,
            new_shape,
            account_exposure,
            scope_exposure,
            fee_model,
            oracle,
            quote,
            now,
            Some(positions_version),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn resize_inner(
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
        positions_version: Option<u64>,
    ) -> Result<AdmissionHold, RejectReason> {
        let Some(slot) = self.find_slot(order_id) else {
            return Err(RejectReason::InvalidState);
        };
        let (
            prev,
            live_active,
            has_pending_resize,
            live_acct,
            live_acct_slot,
            live_line_slot,
            live_mark_seq,
            live_rem_lots,
            live_scope_chain,
        ) = {
            let live = &self.live_orders[slot];
            (
                live.order,
                live.active,
                live.has_pending_resize(),
                live.account,
                live.acct_slot,
                live.line_slot,
                live.mark_seq,
                live.remaining_lots,
                live.scope_chain,
            )
        };
        if !live_active
            || has_pending_resize
            || ctx.account != live_acct
            || ctx.instrument != prev.instrument_id
            || ctx.scope_chain() != live_scope_chain
            || old.side != prev.side
            || old.qty_lots != live_rem_lots
            || old.limit_price_ticks != prev.limit_price_ticks
            || old.reduce_only != prev.reduce_only
            || old.trigger != prev.trigger
            || new_shape.qty_lots == 0
        {
            return Err(RejectReason::InvalidState);
        }

        let can_skip_positions_read = oracle.is_none()
            && positions_version.is_some_and(|ver| {
                self.accounts[live_acct_slot].last_positions_version == Some(ver)
            });
        let host;
        let (cur_mark, cur_index, prefetched_positions) = if let Some(q) = quote {
            (q.mark_ticks.unwrap_or(q.index_ticks), q.index_ticks, None)
        } else if can_skip_positions_read {
            let (m, idx) = if let Some(me) = self.get_mark(prev.instrument_id) {
                (me.mark_price_ticks, me.index_price_ticks)
            } else if let Some(l) = self.acct_lines.get(live_line_slot).filter(|l| {
                l.active
                    && l.account == live_acct
                    && l.instrument_id == prev.instrument_id
                    && l.last_mark_seq >= live_mark_seq
                    && (l.kind == InstrumentKind::Option || l.mark_price_ticks != 0)
            }) {
                (l.mark_price_ticks, l.index_price_ticks)
            } else {
                (prev.mark_price_ticks, prev.index_price_ticks)
            };
            (m, idx, None)
        } else {
            let positions = if self.accounts[live_acct_slot].isolated_instrument.is_some() {
                host = Self::isolated_figures(account_exposure, ctx.account, prev.instrument_id)?;
                host.position.as_slice()
            } else {
                let pool_idx = self.accounts[live_acct_slot].pool_idx;
                account_exposure
                    .pool_open_positions(ctx.account, self.pools.entries[pool_idx].pool.id)
                    .map_err(|_| RejectReason::InvalidState)?
            };
            let pos_for_inst = positions
                .iter()
                .find(|p| p.instrument_id == prev.instrument_id);
            let (m, idx) = if let Some(pos) = pos_for_inst.filter(|p| {
                p.mark_price_ticks != prev.mark_price_ticks
                    || p.index_price_ticks != prev.index_price_ticks
            }) {
                (pos.mark_price_ticks, pos.index_price_ticks)
            } else if let Some(me) = self.get_mark(prev.instrument_id) {
                (me.mark_price_ticks, me.index_price_ticks)
            } else if let Some(pos) = pos_for_inst {
                (pos.mark_price_ticks, pos.index_price_ticks)
            } else {
                (prev.mark_price_ticks, prev.index_price_ticks)
            };
            (m, idx, Some(positions))
        };

        let next_order = NewOrderInput {
            side: new_shape.side,
            qty_lots: new_shape.qty_lots,
            limit_price_ticks: new_shape.limit_price_ticks,
            mark_price_ticks: cur_mark,
            index_price_ticks: cur_index,
            reduce_only: new_shape.reduce_only,
            trigger: new_shape.trigger,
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
            positions_version,
            prefetched_positions,
        )?;
        self.scope_orders.record_message(&ctx.scope_chain());
        Ok(hold)
    }
}
