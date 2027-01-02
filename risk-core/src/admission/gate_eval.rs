//! Margin evaluation, line syncing, strict-cash buyback, and PLRU-4 rule caching.

use super::config::{
    AcctLineState, LiveOrder, PendingHold, RULE_BODY_NOOP, RULE_CACHE_WAYS, RuleCacheTag,
    ceil_scale_i128, order_cash_signed_cq, signed_value_cq,
};
use super::funding::FundingCandidate;
use super::gate::AdmissionGate;
use super::liquidation::DistanceCheck;
use super::open_order_class::check_reclassified_order;
use super::pending_ledger::PendingScopeLedger;
use super::pools::ScopeOrder;
use super::slot_table::mix_u64;
use super::tokens::AdmissionHold;
use crate::gate::is_per_instrument_reducing;
use crate::incremental::{Leverage, compute_order_risk_terms, per_lot_mark_delta_and_principal};
use crate::limits::{CompiledScopeRule, ScopeOrderLedger, compute_order_notional_with_ref};
use crate::traits::{
    AccountExposureView, FeeModel, MarginOracle, MarginQuery, RestingOrderExposure,
    ScopeExposureView, quantize_fee_quanta,
};
use crate::types::{
    AccountId, FeeTreatment, FillSubsetSemantics, InstrumentId, InstrumentKind, KillSwitchMode,
    NewOrderInput, OptionBuybackPolicy, OrderId, PositionEntry, ReferenceQuote, RejectReason,
    RiskContext, SellFeeBound, Side, StrictCashDefaultPolicy, TimestampNs,
};

impl AdmissionGate {
    /// Recomputes `d_lot`, `frag_loss_quanta`, `raw_loss_quanta` for a single order at `(new_mark, new_index)`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn recompute_order_loss_at_mark(
        &self,
        instrument: InstrumentId,
        kind: InstrumentKind,
        side: Side,
        qty_lots: u64,
        limit_ticks: u128,
        new_mark: u128,
        new_index: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
        per_lot_fee_slack: i128,
        sell_fee_bound: SellFeeBound,
        fee_model: &dyn FeeModel,
    ) -> Result<(i128, i128, i128), RejectReason> {
        if kind == InstrumentKind::Spot && side == Side::Buy {
            return Ok((0, 0, 0));
        }
        let (d_lot, _) = per_lot_mark_delta_and_principal(
            side,
            limit_ticks,
            new_mark,
            lot_size,
            contract_num,
            contract_den,
            self.pools.cash_quantum(self.pools.effective(instrument)),
        )
        .map_err(|_| RejectReason::ArithmeticOverflow)?;
        let qty_i128 = i128::from(qty_lots);
        let raw_loss = qty_i128
            .checked_mul(d_lot)
            .ok_or(RejectReason::ArithmeticOverflow)?;
        let frag_loss = match self.config.fee_treatment {
            FeeTreatment::RestingFeesIncluded => {
                let per_lot_comb = match (side, sell_fee_bound) {
                    (Side::Sell, SellFeeBound::RequiresCertifiedIntervalBound) => fee_model
                        .certified_max_loss_plus_fee_per_lot(
                            instrument,
                            Side::Sell,
                            limit_ticks,
                            new_mark,
                            new_index,
                        )
                        .map_err(|_| RejectReason::InvalidState)?
                        .ok_or(RejectReason::FeeUncertified)?,
                    _ => d_lot
                        .checked_add(per_lot_fee_slack)
                        .ok_or(RejectReason::ArithmeticOverflow)?,
                };
                qty_i128
                    .checked_mul(per_lot_comb.max(0))
                    .ok_or(RejectReason::ArithmeticOverflow)?
            }
            FeeTreatment::Adr0014 => raw_loss.max(0),
        };
        Ok((d_lot, frag_loss, raw_loss))
    }

    /// Refreshes resting & pending order losses on `(acct_slot, line_slot)` when mark/index changed.
    /// Walks only the intrusive lists on `line_slot` (`O(R_line)` instead of `O(R_account)`, #27).
    pub(super) fn refresh_line_orders_for_mark(
        &mut self,
        acct_slot: usize,
        line_slot: usize,
        new_mark: u128,
        new_index: u128,
        new_mark_seq: u64,
        fee_model: &dyn FeeModel,
    ) -> Result<(), RejectReason> {
        let (inst, live_cnt, pend_cnt, head_order, head_pending) = {
            let l = &self.acct_lines[line_slot];
            (
                l.instrument_id,
                l.live_order_count,
                l.pending_order_count,
                l.head_order_in_line,
                l.head_pending_in_line,
            )
        };
        if live_cnt == 0 && pend_cnt == 0 {
            {
                let l = &mut self.acct_lines[line_slot];
                l.resting_frag_loss = 0;
                l.resting_raw_loss_pos = 0;
                l.pending_frag_loss = 0;
                l.pending_raw_loss_pos = 0;
                l.mark_price_ticks = new_mark;
                l.index_price_ticks = new_index;
                l.last_mark_seq = new_mark_seq;
                l.pos_only_req_valid = false;
            }
            self.clear_line_dirty(acct_slot, line_slot);
            return Ok(());
        }

        let mut rest_frag = 0_i128;
        let mut rest_raw_pos = 0_i128;
        let mut cursor = head_order;
        while let Some(slot) = cursor {
            let (
                next_in_line,
                active,
                kind,
                side,
                remaining_lots,
                limit_price_ticks,
                cur_mark,
                cur_index,
                lot_size,
                contract_num,
                contract_den,
                per_lot_fee_slack,
                sell_fee_bound,
                old_d_lot,
                old_frag,
                old_raw,
            ) = {
                let ord = &self.live_orders[slot];
                (
                    ord.next_in_line,
                    ord.active,
                    ord.order.kind,
                    ord.order.side,
                    ord.remaining_lots,
                    ord.order.limit_price_ticks,
                    ord.order.mark_price_ticks,
                    ord.order.index_price_ticks,
                    ord.order.lot_size,
                    ord.order.contract_num,
                    ord.order.contract_den,
                    ord.per_lot_fee_slack,
                    ord.sell_fee_bound,
                    ord.d_lot,
                    ord.frag_loss_quanta,
                    ord.raw_loss_quanta,
                )
            };
            cursor = next_in_line;
            if !active || kind == InstrumentKind::Spot {
                continue;
            }
            let (d_lot, frag, raw) = if cur_mark == new_mark && cur_index == new_index {
                self.live_orders[slot].mark_seq = new_mark_seq;
                (old_d_lot, old_frag, old_raw)
            } else {
                let (d_lot, frag, raw) = match self.recompute_order_loss_at_mark(
                    inst,
                    kind,
                    side,
                    remaining_lots,
                    limit_price_ticks,
                    new_mark,
                    new_index,
                    lot_size,
                    contract_num,
                    contract_den,
                    per_lot_fee_slack,
                    sell_fee_bound,
                    fee_model,
                ) {
                    Ok(res) => res,
                    Err(e) => {
                        self.acct_lines[line_slot].cached_req_valid = false;
                        self.accounts[acct_slot].cached_total_valid = false;
                        return Err(e);
                    }
                };
                let mut_ord = &mut self.live_orders[slot];
                mut_ord.d_lot = d_lot;
                mut_ord.frag_loss_quanta = frag;
                mut_ord.raw_loss_quanta = raw;
                mut_ord.per_lot_frag_loss = if mut_ord.remaining_lots > 0 {
                    frag / i128::from(mut_ord.remaining_lots)
                } else {
                    0
                };
                mut_ord.order.mark_price_ticks = new_mark;
                mut_ord.order.index_price_ticks = new_index;
                mut_ord.mark_seq = new_mark_seq;
                (d_lot, frag, raw)
            };
            let _ = d_lot;
            rest_frag = rest_frag
                .checked_add(frag)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            rest_raw_pos = rest_raw_pos
                .checked_add(raw.max(0))
                .ok_or(RejectReason::ArithmeticOverflow)?;
        }

        // Refresh pending holds on this instrument (both new and resize holds, #6).
        let mut pend_frag = 0_i128;
        let mut pend_raw_pos = 0_i128;
        let mut pcursor = head_pending;
        while let Some(pslot) = pcursor {
            let (
                next_in_line,
                active,
                kind,
                side,
                qty_lots,
                limit_price_ticks,
                cur_mark,
                cur_index,
                lot_size,
                contract_num,
                contract_den,
                per_lot_fee_slack,
                sell_fee_bound,
                old_d_lot,
                old_frag,
                old_raw,
                is_new,
                delta_frag,
                delta_raw,
                linked_live_slot,
            ) = {
                let ph = &self.pending_holds[pslot];
                (
                    ph.next_in_line,
                    ph.active,
                    ph.kind,
                    ph.side,
                    ph.qty_lots,
                    ph.limit_price_ticks,
                    ph.mark_price_ticks,
                    ph.index_price_ticks,
                    ph.lot_size,
                    ph.contract_num,
                    ph.contract_den,
                    ph.per_lot_fee_slack,
                    ph.sell_fee_bound,
                    ph.d_lot,
                    ph.frag_loss_quanta,
                    ph.raw_loss_quanta,
                    ph.replaces_order.is_none(),
                    ph.delta_frag_loss,
                    ph.delta_raw_loss_pos,
                    ph.linked_live_slot,
                )
            };
            pcursor = next_in_line;
            if !active || kind == InstrumentKind::Spot {
                continue;
            }
            if is_new {
                let (d_lot, frag, raw) = if cur_mark == new_mark && cur_index == new_index {
                    self.pending_holds[pslot].mark_seq = new_mark_seq;
                    (old_d_lot, old_frag, old_raw)
                } else {
                    let (d_lot, frag, raw) = match self.recompute_order_loss_at_mark(
                        inst,
                        kind,
                        side,
                        qty_lots,
                        limit_price_ticks,
                        new_mark,
                        new_index,
                        lot_size,
                        contract_num,
                        contract_den,
                        per_lot_fee_slack,
                        sell_fee_bound,
                        fee_model,
                    ) {
                        Ok(res) => res,
                        Err(e) => {
                            self.acct_lines[line_slot].cached_req_valid = false;
                            self.accounts[acct_slot].cached_total_valid = false;
                            return Err(e);
                        }
                    };
                    let mut_ph = &mut self.pending_holds[pslot];
                    mut_ph.d_lot = d_lot;
                    mut_ph.frag_loss_quanta = frag;
                    mut_ph.raw_loss_quanta = raw;
                    mut_ph.delta_frag_loss = frag;
                    mut_ph.delta_raw_loss_pos = raw.max(0);
                    mut_ph.mark_price_ticks = new_mark;
                    mut_ph.index_price_ticks = new_index;
                    mut_ph.mark_seq = new_mark_seq;
                    (d_lot, frag, raw)
                };
                let _ = d_lot;
                pend_frag = pend_frag
                    .checked_add(frag)
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                pend_raw_pos = pend_raw_pos
                    .checked_add(raw.max(0))
                    .ok_or(RejectReason::ArithmeticOverflow)?;
            } else {
                let (new_df, new_dr) = if cur_mark == new_mark && cur_index == new_index {
                    self.pending_holds[pslot].mark_seq = new_mark_seq;
                    (delta_frag, delta_raw)
                } else {
                    let (d_lot, frag, raw) = match self.recompute_order_loss_at_mark(
                        inst,
                        kind,
                        side,
                        qty_lots,
                        limit_price_ticks,
                        new_mark,
                        new_index,
                        lot_size,
                        contract_num,
                        contract_den,
                        per_lot_fee_slack,
                        sell_fee_bound,
                        fee_model,
                    ) {
                        Ok(res) => res,
                        Err(e) => {
                            self.acct_lines[line_slot].cached_req_valid = false;
                            self.accounts[acct_slot].cached_total_valid = false;
                            return Err(e);
                        }
                    };
                    let (new_df, new_dr) = if let Some(live_slot) = linked_live_slot {
                        if self.live_orders[live_slot].active {
                            let live = &self.live_orders[live_slot];
                            if side == live.order.side {
                                (
                                    frag.checked_sub(live.frag_loss_quanta)
                                        .map_or(0, |v| v.max(0)),
                                    raw.max(0)
                                        .checked_sub(live.raw_loss_quanta.max(0))
                                        .map_or(0, |v| v.max(0)),
                                )
                            } else {
                                (frag, raw.max(0))
                            }
                        } else {
                            (delta_frag, delta_raw)
                        }
                    } else {
                        (delta_frag, delta_raw)
                    };
                    let mut_ph = &mut self.pending_holds[pslot];
                    mut_ph.d_lot = d_lot;
                    mut_ph.frag_loss_quanta = frag;
                    mut_ph.raw_loss_quanta = raw;
                    mut_ph.delta_frag_loss = new_df;
                    mut_ph.delta_raw_loss_pos = new_dr;
                    mut_ph.mark_price_ticks = new_mark;
                    mut_ph.index_price_ticks = new_index;
                    mut_ph.mark_seq = new_mark_seq;
                    (new_df, new_dr)
                };
                pend_frag = pend_frag
                    .checked_add(new_df)
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                pend_raw_pos = pend_raw_pos
                    .checked_add(new_dr)
                    .ok_or(RejectReason::ArithmeticOverflow)?;
            }
        }

        {
            let line = &mut self.acct_lines[line_slot];
            line.resting_frag_loss = rest_frag;
            line.resting_raw_loss_pos = rest_raw_pos;
            line.pending_frag_loss = pend_frag;
            line.pending_raw_loss_pos = pend_raw_pos;
            line.mark_price_ticks = new_mark;
            line.index_price_ticks = new_index;
            line.last_mark_seq = new_mark_seq;
            line.pos_only_req_valid = false;
        }
        self.clear_line_dirty(acct_slot, line_slot);
        Ok(())
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn compute_line_req_from_parts(
        &self,
        pool_idx: usize,
        kind: InstrumentKind,
        q_lots: i64,
        mark_price_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
        buys: u64,
        sells: u64,
        frag_loss: i128,
        raw_loss_pos: i128,
        cash_buy: i128,
        cash_sell: i128,
        cand_side: Option<Side>,
        leverage: Option<Leverage>,
    ) -> Result<i128, RejectReason> {
        if kind == InstrumentKind::Spot {
            return Ok(0);
        }
        let q = i128::from(q_lots);
        let tier_table = self.pools.tiers(pool_idx);
        match self.config.fill_subset_semantics {
            FillSubsetSemantics::WorstCaseFillSubset => {
                if q_lots == 0 && buys == 0 && sells == 0 && frag_loss == 0 && raw_loss_pos == 0 {
                    return Ok(0);
                }
                let worst_im = if q_lots >= 0 && buys > 0 && sells == 0 {
                    let qb = q
                        .checked_add(i128::from(buys))
                        .ok_or(RejectReason::ArithmeticOverflow)?;
                    tier_table
                        .im_for_lots_at(
                            leverage,
                            qb,
                            mark_price_ticks,
                            lot_size,
                            contract_num,
                            contract_den,
                        )
                        .map_err(|_| RejectReason::ArithmeticOverflow)?
                } else if q_lots <= 0 && sells > 0 && buys == 0 {
                    let qs = q
                        .checked_sub(i128::from(sells))
                        .ok_or(RejectReason::ArithmeticOverflow)?;
                    tier_table
                        .im_for_lots_at(
                            leverage,
                            qs,
                            mark_price_ticks,
                            lot_size,
                            contract_num,
                            contract_den,
                        )
                        .map_err(|_| RejectReason::ArithmeticOverflow)?
                } else {
                    let im_q = if q_lots == 0 {
                        0
                    } else {
                        tier_table
                            .im_for_lots_at(
                                leverage,
                                q,
                                mark_price_ticks,
                                lot_size,
                                contract_num,
                                contract_den,
                            )
                            .map_err(|_| RejectReason::ArithmeticOverflow)?
                    };
                    let im_b = if buys == 0 {
                        im_q
                    } else {
                        let qb = q
                            .checked_add(i128::from(buys))
                            .ok_or(RejectReason::ArithmeticOverflow)?;
                        tier_table
                            .im_for_lots_at(
                                leverage,
                                qb,
                                mark_price_ticks,
                                lot_size,
                                contract_num,
                                contract_den,
                            )
                            .map_err(|_| RejectReason::ArithmeticOverflow)?
                    };
                    let im_s = if sells == 0 {
                        im_q
                    } else {
                        let qs = q
                            .checked_sub(i128::from(sells))
                            .ok_or(RejectReason::ArithmeticOverflow)?;
                        tier_table
                            .im_for_lots_at(
                                leverage,
                                qs,
                                mark_price_ticks,
                                lot_size,
                                contract_num,
                                contract_den,
                            )
                            .map_err(|_| RejectReason::ArithmeticOverflow)?
                    };
                    im_q.max(im_b).max(im_s)
                };
                let loss = match self.config.fee_treatment {
                    FeeTreatment::RestingFeesIncluded => frag_loss,
                    FeeTreatment::Adr0014 => raw_loss_pos,
                };
                let _ = cand_side;
                worst_im
                    .checked_add(loss)
                    .ok_or(RejectReason::ArithmeticOverflow)
            }
            FillSubsetSemantics::AllOrdersFilled => {
                let cq = self.pools.cash_quantum(pool_idx);
                let net_lots = q
                    .checked_add(i128::from(buys))
                    .and_then(|v| v.checked_sub(i128::from(sells)))
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                let im_net = tier_table
                    .im_for_lots_at(
                        leverage,
                        net_lots,
                        mark_price_ticks,
                        lot_size,
                        contract_num,
                        contract_den,
                    )
                    .map_err(|_| RejectReason::ArithmeticOverflow)?;
                let value_old = signed_value_cq(
                    cq,
                    q,
                    mark_price_ticks,
                    lot_size,
                    contract_num,
                    contract_den,
                )?;
                let value_new = signed_value_cq(
                    cq,
                    net_lots,
                    mark_price_ticks,
                    lot_size,
                    contract_num,
                    contract_den,
                )?;
                let dv = cash_buy
                    .checked_add(cash_sell)
                    .and_then(|v| v.checked_add(value_new))
                    .and_then(|v| v.checked_sub(value_old))
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                im_net
                    .checked_sub(dv)
                    .ok_or(RejectReason::ArithmeticOverflow)
            }
        }
    }

    #[inline]
    pub(super) fn compute_stored_line_req(
        &self,
        line: &AcctLineState,
    ) -> Result<i128, RejectReason> {
        if line.live_order_count == 0 && line.pending_order_count == 0 && line.pos_only_req_valid {
            return Ok(line.pos_only_req);
        }
        let buys = line
            .resting_buys
            .checked_add(line.pending_buys)
            .ok_or(RejectReason::ArithmeticOverflow)?;
        let sells = line
            .resting_sells
            .checked_add(line.pending_sells)
            .ok_or(RejectReason::ArithmeticOverflow)?;
        let frag = line
            .resting_frag_loss
            .checked_add(line.pending_frag_loss)
            .ok_or(RejectReason::ArithmeticOverflow)?;
        let raw_pos = line
            .resting_raw_loss_pos
            .checked_add(line.pending_raw_loss_pos)
            .ok_or(RejectReason::ArithmeticOverflow)?;
        let cb = line
            .resting_cash_buy
            .checked_add(line.pending_cash_buy)
            .ok_or(RejectReason::ArithmeticOverflow)?;
        let cs = line
            .resting_cash_sell
            .checked_add(line.pending_cash_sell)
            .ok_or(RejectReason::ArithmeticOverflow)?;
        self.compute_line_req_from_parts(
            self.accounts[line.acct_slot].pool_idx,
            line.kind,
            line.pos_lots,
            line.mark_price_ticks,
            line.lot_size,
            line.contract_num,
            line.contract_den,
            buys,
            sells,
            frag,
            raw_pos,
            cb,
            cs,
            None,
            line.leverage,
        )
    }

    #[inline]
    pub(super) fn update_line_cached_req(&mut self, acct_slot: usize, line_slot: usize) {
        let (active, prev_valid, prev_req, is_pos_only, pos_only_valid, pos_only_req) = {
            let l = &self.acct_lines[line_slot];
            (
                l.active,
                l.cached_req_valid,
                l.cached_req,
                l.live_order_count == 0 && l.pending_order_count == 0,
                l.pos_only_req_valid,
                l.pos_only_req,
            )
        };
        if !active {
            return;
        }
        let new_req = if is_pos_only && pos_only_valid {
            pos_only_req
        } else {
            let Ok(r) = self.compute_stored_line_req(&self.acct_lines[line_slot]) else {
                self.acct_lines[line_slot].cached_req_valid = false;
                self.accounts[acct_slot].cached_total_valid = false;
                return;
            };
            r
        };
        if prev_valid && self.accounts[acct_slot].cached_total_valid {
            if let Some(updated_total) = self.accounts[acct_slot]
                .cached_total_req
                .checked_sub(prev_req)
                .and_then(|v| v.checked_add(new_req))
            {
                self.accounts[acct_slot].cached_total_req = updated_total;
            } else {
                self.accounts[acct_slot].cached_total_valid = false;
            }
        } else {
            self.accounts[acct_slot].cached_total_valid = false;
        }
        let l_mut = &mut self.acct_lines[line_slot];
        l_mut.cached_req = new_req;
        l_mut.cached_req_valid = true;
        if is_pos_only && !pos_only_valid {
            l_mut.pos_only_req = new_req;
            l_mut.pos_only_req_valid = true;
        }
    }

    #[inline]
    pub(super) fn ensure_account_total_valid(
        &mut self,
        acct_slot: usize,
    ) -> Result<i128, RejectReason> {
        if self.accounts[acct_slot].cached_total_valid {
            return Ok(self.accounts[acct_slot].cached_total_req);
        }
        let mut total = 0_i128;
        let mut cursor = self.accounts[acct_slot].head_line;
        while let Some(line_slot) = cursor {
            let (next_line, active, kind, cached_valid, cached_req) = {
                let l = &self.acct_lines[line_slot];
                (
                    l.next_line,
                    l.active,
                    l.kind,
                    l.cached_req_valid,
                    l.cached_req,
                )
            };
            cursor = next_line;
            if !active || kind == InstrumentKind::Spot {
                continue;
            }
            let req = if cached_valid {
                cached_req
            } else {
                let r = self.compute_stored_line_req(&self.acct_lines[line_slot])?;
                self.acct_lines[line_slot].cached_req = r;
                self.acct_lines[line_slot].cached_req_valid = true;
                r
            };
            total = total
                .checked_add(req)
                .ok_or(RejectReason::ArithmeticOverflow)?;
        }
        self.accounts[acct_slot].cached_total_req = total;
        self.accounts[acct_slot].cached_total_valid = true;
        Ok(total)
    }

    /// Flushes only the instrument lines on `acct_slot` whose mark changed since last evaluation (#27 N2).
    pub(super) fn flush_dirty_lines(
        &mut self,
        acct_slot: usize,
        fee_model: &dyn FeeModel,
    ) -> Result<(), RejectReason> {
        while let Some(line_slot) = self.accounts[acct_slot].head_dirty_line {
            self.clear_line_dirty(acct_slot, line_slot);
            if !self.acct_lines[line_slot].active {
                continue;
            }
            let inst = self.acct_lines[line_slot].instrument_id;
            if let Some(me) = self.get_mark_copy(inst) {
                let needs_refresh = {
                    let l = &self.acct_lines[line_slot];
                    l.mark_price_ticks != me.mark_price_ticks
                        || l.index_price_ticks != me.index_price_ticks
                        || l.last_mark_seq != me.seq
                };
                if needs_refresh {
                    if let Err(e) = self.refresh_line_orders_for_mark(
                        acct_slot,
                        line_slot,
                        me.mark_price_ticks,
                        me.index_price_ticks,
                        me.seq,
                        fee_model,
                    ) {
                        self.mark_line_dirty(acct_slot, line_slot);
                        return Err(e);
                    }
                    self.update_line_cached_req(acct_slot, line_slot);
                }
            }
            self.maybe_free_line(acct_slot, line_slot);
        }
        Ok(())
    }

    /// Synchronizes `positions` and any changed instrument marks into `acct_slot`'s lines.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sync_account_lines(
        &mut self,
        acct_slot: usize,
        account: AccountId,
        positions: &[PositionEntry],
        cand_inst: impl Into<Option<InstrumentId>>,
        cand_line_slot_opt: Option<usize>,
        cand_mark: u128,
        cand_index: u128,
        cand_mark_seq: u64,
        fee_model: &dyn FeeModel,
    ) -> Result<(), RejectReason> {
        let cand_inst = cand_inst.into();
        let eval_gen = self.accounts[acct_slot].eval_gen.wrapping_add(1);
        self.accounts[acct_slot].eval_gen = eval_gen;
        let mut visited_non_zero = 0_usize;

        for pos in positions {
            if pos.kind == InstrumentKind::Spot {
                continue;
            }
            if pos.lot_size == 0
                || pos.contract_num == 0
                || pos.contract_den == 0
                || pos.tick_size == 0
                || (pos.kind != InstrumentKind::Option && pos.mark_price_ticks == 0)
            {
                return Err(RejectReason::InvalidState);
            }
            let line_slot = if Some(pos.instrument_id) == cand_inst {
                if let Some(ls) = cand_line_slot_opt {
                    ls
                } else {
                    self.get_or_create_line_slot(
                        acct_slot,
                        account,
                        pos.instrument_id,
                        pos.kind,
                        pos.mark_price_ticks,
                        pos.index_price_ticks,
                        pos.lot_size,
                        pos.contract_num,
                        pos.contract_den,
                    )
                }
            } else {
                self.get_or_create_line_slot(
                    acct_slot,
                    account,
                    pos.instrument_id,
                    pos.kind,
                    pos.mark_price_ticks,
                    pos.index_price_ticks,
                    pos.lot_size,
                    pos.contract_num,
                    pos.contract_den,
                )
            };
            let (
                prev_seen_gen,
                prev_host_mark,
                prev_host_index,
                prev_mark,
                prev_index,
                prev_seq,
                prev_pos_lots,
                prev_kind,
                prev_lot_size,
                prev_contract_num,
                prev_contract_den,
                prev_cached_valid,
            ) = {
                let l = &mut self.acct_lines[line_slot];
                let out = (
                    l.last_seen_gen,
                    l.last_host_pos_mark,
                    l.last_host_pos_index,
                    l.mark_price_ticks,
                    l.index_price_ticks,
                    l.last_mark_seq,
                    l.pos_lots,
                    l.kind,
                    l.lot_size,
                    l.contract_num,
                    l.contract_den,
                    l.cached_req_valid,
                );
                l.last_seen_gen = eval_gen;
                out
            };

            if pos.position_lots != 0 && prev_seen_gen != eval_gen {
                visited_non_zero += 1;
            }

            let (eff_mark, eff_index, eff_seq) = if Some(pos.instrument_id) == cand_inst {
                (cand_mark, cand_index, cand_mark_seq)
            } else if pos.mark_price_ticks != prev_host_mark
                || pos.index_price_ticks != prev_host_index
            {
                let seq = self.record_mark(
                    pos.instrument_id,
                    pos.mark_price_ticks,
                    pos.index_price_ticks,
                );
                (pos.mark_price_ticks, pos.index_price_ticks, seq)
            } else if let Some(me) = self.get_mark(pos.instrument_id) {
                if me.seq >= prev_seq {
                    (me.mark_price_ticks, me.index_price_ticks, me.seq)
                } else {
                    (pos.mark_price_ticks, pos.index_price_ticks, prev_seq)
                }
            } else {
                (pos.mark_price_ticks, pos.index_price_ticks, prev_seq)
            };

            {
                let l = &mut self.acct_lines[line_slot];
                if l.last_host_pos_mark != pos.mark_price_ticks
                    || l.last_host_pos_index != pos.index_price_ticks
                {
                    l.last_host_pos_mark = pos.mark_price_ticks;
                    l.last_host_pos_index = pos.index_price_ticks;
                }
            }

            if prev_pos_lots == 0 && pos.position_lots != 0 {
                self.accounts[acct_slot].non_zero_pos_count += 1;
            } else if prev_pos_lots != 0 && pos.position_lots == 0 {
                self.accounts[acct_slot].non_zero_pos_count = self.accounts[acct_slot]
                    .non_zero_pos_count
                    .saturating_sub(1);
            }

            let mark_changed =
                eff_mark != prev_mark || eff_index != prev_index || eff_seq != prev_seq;
            let specs_changed = prev_pos_lots != pos.position_lots
                || prev_kind != pos.kind
                || prev_lot_size != pos.lot_size
                || prev_contract_num != pos.contract_num
                || prev_contract_den != pos.contract_den;

            if mark_changed {
                self.refresh_line_orders_for_mark(
                    acct_slot, line_slot, eff_mark, eff_index, eff_seq, fee_model,
                )?;
            }
            if specs_changed || mark_changed || !prev_cached_valid {
                let line_mut = &mut self.acct_lines[line_slot];
                line_mut.pos_lots = pos.position_lots;
                line_mut.kind = pos.kind;
                line_mut.lot_size = pos.lot_size;
                line_mut.contract_num = pos.contract_num;
                line_mut.contract_den = pos.contract_den;
                line_mut.mark_price_ticks = eff_mark;
                line_mut.index_price_ticks = eff_index;
                line_mut.last_mark_seq = eff_seq;
                if specs_changed || mark_changed {
                    line_mut.pos_only_req_valid = false;
                }
                self.sync_line_inst_watch(line_slot);
                self.update_line_cached_req(acct_slot, line_slot);
            }
        }

        // Only walk account's line list when a position was dropped from host's slice.
        if visited_non_zero != self.accounts[acct_slot].non_zero_pos_count {
            let mut cursor = self.accounts[acct_slot].head_line;
            while let Some(line_slot) = cursor {
                let (next_line, active, kind, pos_lots, seen_gen) = {
                    let l = &self.acct_lines[line_slot];
                    (l.next_line, l.active, l.kind, l.pos_lots, l.last_seen_gen)
                };
                cursor = next_line;
                if !active || kind == InstrumentKind::Spot {
                    continue;
                }
                if pos_lots != 0 && seen_gen != eval_gen {
                    self.acct_lines[line_slot].pos_lots = 0;
                    self.acct_lines[line_slot].pos_only_req_valid = false;
                    self.accounts[acct_slot].non_zero_pos_count = self.accounts[acct_slot]
                        .non_zero_pos_count
                        .saturating_sub(1);
                    self.update_line_cached_req(acct_slot, line_slot);
                    self.maybe_free_line(acct_slot, line_slot);
                }
            }
        }

        // Flush only dirty lines subscribed to marks that actually changed (#27 N2).
        if self.accounts[acct_slot].head_dirty_line.is_some() {
            self.flush_dirty_lines(acct_slot, fee_model)?;
        }

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn collect_resting_with_oracle(
        &mut self,
        acct_slot: usize,
        positions: &[PositionEntry],
        cand_inst: impl Into<Option<InstrumentId>>,
        cand_mark: u128,
        cand_index: u128,
        cand_mark_seq: u64,
        skip_order: Option<OrderId>,
        fee_model: &dyn FeeModel,
    ) -> Result<(), RejectReason> {
        let cand_inst = cand_inst.into();
        self.resting_scratch.clear();

        // Ensure marks from positions are reflected in dense/sparse marks for non-cand instruments.
        let account = self.accounts[acct_slot].account;
        for pos in positions {
            if Some(pos.instrument_id) != cand_inst {
                let line_opt = self.get_line_slot(account, pos.instrument_id);
                let host_changed = line_opt.is_none_or(|ls| {
                    let l = &self.acct_lines[ls];
                    pos.mark_price_ticks != l.last_host_pos_mark
                        || pos.index_price_ticks != l.last_host_pos_index
                });
                if host_changed {
                    self.record_mark(
                        pos.instrument_id,
                        pos.mark_price_ticks,
                        pos.index_price_ticks,
                    );
                    if let Some(ls) = line_opt {
                        let l = &mut self.acct_lines[ls];
                        l.last_host_pos_mark = pos.mark_price_ticks;
                        l.last_host_pos_index = pos.index_price_ticks;
                    }
                }
            }
        }

        let mut lcursor = self.accounts[acct_slot].head_line;
        while let Some(line_slot) = lcursor {
            let (next_line, line_active, line_inst, line_mark, line_index, line_seq, line_dirty) = {
                let l = &self.acct_lines[line_slot];
                (
                    l.next_line,
                    l.active,
                    l.instrument_id,
                    l.mark_price_ticks,
                    l.index_price_ticks,
                    l.last_mark_seq,
                    l.mark_dirty,
                )
            };
            lcursor = next_line;
            if !line_active {
                continue;
            }
            let (eff_mark, eff_index, eff_seq) = if Some(line_inst) == cand_inst {
                (cand_mark, cand_index, cand_mark_seq)
            } else if let Some(me) = self.get_mark_copy(line_inst) {
                if me.seq >= line_seq {
                    (me.mark_price_ticks, me.index_price_ticks, me.seq)
                } else {
                    (line_mark, line_index, line_seq)
                }
            } else {
                (line_mark, line_index, line_seq)
            };
            if line_dirty || eff_seq > line_seq || line_mark != eff_mark || line_index != eff_index
            {
                self.refresh_line_orders_for_mark(
                    acct_slot, line_slot, eff_mark, eff_index, eff_seq, fee_model,
                )?;
                self.update_line_cached_req(acct_slot, line_slot);
            }

            let (head_order, head_pending) = {
                let l = &self.acct_lines[line_slot];
                (l.head_order_in_line, l.head_pending_in_line)
            };

            let mut cursor = head_order;
            while let Some(slot) = cursor {
                let ord = &self.live_orders[slot];
                cursor = ord.next_in_line;
                if !ord.active || skip_order == Some(ord.order_id) {
                    continue;
                }
                self.resting_scratch.push(RestingOrderExposure {
                    instrument_id: line_inst,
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

            let mut pcursor = head_pending;
            while let Some(pslot) = pcursor {
                let ph = &self.pending_holds[pslot];
                pcursor = ph.next_in_line;
                if !ph.active || (skip_order.is_some() && ph.replaces_order == skip_order) {
                    continue;
                }
                if ph.replaces_order.is_none() {
                    self.resting_scratch.push(RestingOrderExposure {
                        instrument_id: line_inst,
                        kind: ph.kind,
                        side: ph.side,
                        qty_lots: ph.qty_lots,
                        limit_price_ticks: ph.limit_price_ticks,
                        mark_price_ticks: ph.mark_price_ticks,
                        index_price_ticks: ph.index_price_ticks,
                        lot_size: ph.lot_size,
                        contract_num: ph.contract_num,
                        contract_den: ph.contract_den,
                        tick_size: ph.tick_size,
                        frag_loss_quanta: ph.frag_loss_quanta,
                        raw_loss_quanta: ph.raw_loss_quanta,
                        res_excluded: ph.res_excluded,
                        res_quanta: ph.res_quanta,
                    });
                } else if ph.delta_buys > 0
                    || ph.delta_sells > 0
                    || ph.delta_frag_loss > 0
                    || ph.delta_raw_loss_pos > 0
                {
                    let delta_lots = ph.delta_buys.max(ph.delta_sells);
                    self.resting_scratch.push(RestingOrderExposure {
                        instrument_id: line_inst,
                        kind: ph.kind,
                        side: ph.side,
                        qty_lots: delta_lots,
                        limit_price_ticks: ph.limit_price_ticks,
                        mark_price_ticks: ph.mark_price_ticks,
                        index_price_ticks: ph.index_price_ticks,
                        lot_size: ph.lot_size,
                        contract_num: ph.contract_num,
                        contract_den: ph.contract_den,
                        tick_size: ph.tick_size,
                        frag_loss_quanta: ph.delta_frag_loss,
                        raw_loss_quanta: ph.delta_raw_loss_pos,
                        res_excluded: ph.res_excluded,
                        res_quanta: ph.delta_spot_res_cash,
                    });
                }
            }
        }

        Ok(())
    }

    /// Checks aggregate scope limits combining committed `ScopeOrderLedger` and
    /// unsettled `pending_holds` when `pending_holds` is non-empty.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn check_pending_scope_aggregates(
        pending_scope_ledger: &PendingScopeLedger,
        scope_orders: &ScopeOrderLedger,
        live_orders: &[LiveOrder],
        rule: &CompiledScopeRule,
        ctx: &RiskContext,
        order: &NewOrderInput,
        scope_exposure: &dyn ScopeExposureView,
        quote: Option<&ReferenceQuote>,
        old_slot_opt: Option<usize>,
    ) -> Result<(), RejectReason> {
        let order_notional = compute_order_notional_with_ref(order, quote)?;
        let replaces_existing = old_slot_opt.is_some();

        for &(scope_key, ref thr, _) in rule.aggregates.as_slice() {
            let (pend_open, pend_buy_notional, pend_sell_notional) =
                pending_scope_ledger.scope_totals(scope_key);
            let (pend_inst_buys, pend_inst_sells) =
                pending_scope_ledger.inst_lots(scope_key, order.instrument_id);

            if !order.is_cancel
                && !replaces_existing
                && thr.max_open_orders.is_some_and(|max| {
                    scope_orders
                        .open_orders(scope_key)
                        .saturating_add(pend_open)
                        >= max
                })
            {
                return Err(RejectReason::MaxOpenOrdersExceeded);
            }
            if let Some(limit) = thr.open_order_limit
                && !order.is_cancel
                && !replaces_existing
            {
                let open = scope_orders
                    .open_orders(scope_key)
                    .saturating_add(pend_open);
                limit.check(open, order.is_protective())?;
            }

            let old_live_opt = old_slot_opt.and_then(|s| {
                let o = &live_orders[s];
                (o.active && o.scope_chain.contains(&scope_key)).then_some(o)
            });

            let mut cached_scope_red: Option<bool> = None;
            let query_scope_pos = || -> Result<(i64, u64, u64, bool), RejectReason> {
                let s_pos = scope_exposure
                    .scope_position_lots(scope_key, order.instrument_id)
                    .map_err(|_| RejectReason::InvalidState)?;
                let (mut rest_b, mut rest_s) =
                    scope_orders.resting_lots(scope_key, order.instrument_id);
                if let Some(old_o) = old_live_opt
                    && old_o.order.instrument_id == order.instrument_id
                {
                    match old_o.order.side {
                        Side::Buy => rest_b = rest_b.saturating_sub(old_o.remaining_lots),
                        Side::Sell => rest_s = rest_s.saturating_sub(old_o.remaining_lots),
                    }
                }
                let tot_b = rest_b.saturating_add(pend_inst_buys);
                let tot_s = rest_s.saturating_add(pend_inst_sells);
                let same_side_resting = match order.side {
                    Side::Buy => tot_b,
                    Side::Sell => tot_s,
                };
                let scope_red = is_per_instrument_reducing(
                    order.kind,
                    order.side,
                    order.qty_lots,
                    i128::from(s_pos),
                    same_side_resting,
                );
                Ok((s_pos, tot_b, tot_s, scope_red))
            };

            if let Some(max_pos) = thr.max_position_abs {
                let (s_pos, tot_b, tot_s, scope_red) = query_scope_pos()?;
                cached_scope_red = Some(scope_red);
                if max_pos < 0 {
                    return Err(RejectReason::PositionLimitExceeded);
                }
                if !scope_red {
                    let cur_i128 = i128::from(s_pos);
                    let cand_pos = match order.side {
                        Side::Buy => cur_i128
                            .checked_add(i128::from(tot_b))
                            .and_then(|v| v.checked_add(i128::from(order.qty_lots))),
                        Side::Sell => cur_i128
                            .checked_sub(i128::from(tot_s))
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
                let (mut rest_buy, mut rest_sell) = scope_orders.scope_resting_notionals(scope_key);
                if let Some(old_o) = old_live_opt {
                    match old_o.order.side {
                        Side::Buy => rest_buy = rest_buy.saturating_sub(old_o.remaining_notional),
                        Side::Sell => {
                            rest_sell = rest_sell.saturating_sub(old_o.remaining_notional)
                        }
                    }
                }
                let proj_gross = cur_gross
                    .unsigned_abs()
                    .checked_add(rest_buy)
                    .and_then(|v| v.checked_add(rest_sell))
                    .and_then(|v| v.checked_add(pend_buy_notional))
                    .and_then(|v| v.checked_add(pend_sell_notional))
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
                let (mut rest_buy, mut rest_sell) = scope_orders.scope_resting_notionals(scope_key);
                if let Some(old_o) = old_live_opt {
                    match old_o.order.side {
                        Side::Buy => rest_buy = rest_buy.saturating_sub(old_o.remaining_notional),
                        Side::Sell => {
                            rest_sell = rest_sell.saturating_sub(old_o.remaining_notional)
                        }
                    }
                }
                let tot_buy = rest_buy
                    .checked_add(pend_buy_notional)
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                let tot_sell = rest_sell
                    .checked_add(pend_sell_notional)
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                let tot_buy_i128 =
                    i128::try_from(tot_buy).map_err(|_| RejectReason::ArithmeticOverflow)?;
                let tot_sell_i128 =
                    i128::try_from(tot_sell).map_err(|_| RejectReason::ArithmeticOverflow)?;
                let order_i128 =
                    i128::try_from(order_notional).map_err(|_| RejectReason::ArithmeticOverflow)?;
                let cand_net = match order.side {
                    Side::Buy => cur_net
                        .checked_add(tot_buy_i128)
                        .and_then(|v| v.checked_add(order_i128)),
                    Side::Sell => cur_net
                        .checked_sub(tot_sell_i128)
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
        }
        let _ = ctx;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn evaluate_and_build_hold(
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
        positions_version: Option<u64>,
        prefetched_positions: Option<&[PositionEntry]>,
    ) -> Result<AdmissionHold, RejectReason> {
        if order.is_cancel || ctx.instrument != order.instrument_id {
            return Err(RejectReason::InvalidState);
        }
        if order.qty_lots == 0 {
            return Err(RejectReason::ZeroQuantity);
        }
        if order.lot_size == 0
            || order.contract_num == 0
            || order.contract_den == 0
            || order.tick_size == 0
            || (order.kind != InstrumentKind::Option && order.mark_price_ticks == 0)
        {
            return Err(RejectReason::InvalidState);
        }

        let pool_idx = self.pools.resolve(order.instrument_id)?;
        let pool = self.pools.entries[pool_idx].pool;
        let cash_quantum = pool.cash_quantum;
        let isolated = match self.isolated_slot(ctx.account, order.instrument_id) {
            Some(_) if order.kind == InstrumentKind::Spot => {
                return Err(RejectReason::MarginModeUnsupported);
            }
            Some(_) => Some(Self::isolated_figures(
                account_exposure,
                ctx.account,
                order.instrument_id,
            )?),
            None => None,
        };
        let existing_acct_slot = self.bucket_slot(ctx.account, order.instrument_id, pool_idx);
        let can_skip_positions_read = isolated.is_none()
            && oracle.is_none()
            && positions_version.is_some_and(|ver| {
                existing_acct_slot
                    .is_some_and(|s| self.accounts[s].last_positions_version == Some(ver))
            });
        let positions_opt = if let Some(host) = &isolated {
            Some(host.position.as_slice())
        } else if can_skip_positions_read {
            None
        } else if let Some(prefetched) = prefetched_positions {
            Some(prefetched)
        } else {
            Some(
                account_exposure
                    .pool_open_positions(ctx.account, pool.id)
                    .map_err(|_| RejectReason::InvalidState)?,
            )
        };
        let (collateral, cash, cur_pos) = if let Some(host) = &isolated {
            // The position pays from its own balance; the pool backs only what orders open.
            (
                host.collateral_quanta,
                host.collateral_quanta,
                host.position_lots(),
            )
        } else {
            if let Some(positions) = positions_opt {
                self.check_positions_pool(ctx.account, positions, pool_idx)?;
            }
            let collateral = account_exposure
                .pool_collateral_quanta(ctx.account, pool.id)
                .map_err(|_| RejectReason::InvalidState)?;
            let cash = account_exposure
                .pool_cash_quanta(ctx.account, pool.id)
                .map_err(|_| RejectReason::InvalidState)?;
            let cur_pos = account_exposure
                .position_lots(ctx.account, order.instrument_id)
                .map_err(|_| RejectReason::InvalidState)?;
            let reserved = self.isolated_order_reserves(
                ctx.account,
                pool_idx,
                None,
                account_exposure,
                fee_model,
                oracle,
            )?;
            (
                collateral
                    .checked_sub(reserved)
                    .ok_or(RejectReason::ArithmeticOverflow)?,
                cash.checked_sub(reserved)
                    .ok_or(RejectReason::ArithmeticOverflow)?,
                cur_pos,
            )
        };

        let cand_mark_seq = self.record_mark(
            order.instrument_id,
            order.mark_price_ticks,
            order.index_price_ticks,
        );
        self.funding
            .note_index_price(order.instrument_id, quote, now);
        let acct_slot = match existing_acct_slot {
            Some(s) => s,
            None => self.get_or_create_bucket_slot(ctx.account, order.instrument_id, pool_idx),
        };

        let old_slot_opt = if let Some(old_id) = replaces_order {
            let Some(old_slot) = self.find_slot(old_id) else {
                return Err(RejectReason::InvalidState);
            };
            let old = &self.live_orders[old_slot];
            if !old.active || old.has_pending_resize() {
                return Err(RejectReason::InvalidState);
            }
            Some(old_slot)
        } else {
            None
        };

        // Compute existing spot-buy reservation (committed + pending, excluding replaced live order if Spot Buy).
        let old_spot_res = old_slot_opt.map_or(0, |s| {
            let o = &self.live_orders[s];
            if o.res_excluded && o.order.kind == InstrumentKind::Spot && o.order.side == Side::Buy {
                o.reserved_cash
            } else {
                0
            }
        });
        let existing_res = self.accounts[acct_slot]
            .spot_res_cash
            .checked_add(self.accounts[acct_slot].pending_spot_res_cash)
            .and_then(|v| v.checked_sub(old_spot_res))
            .ok_or(RejectReason::ArithmeticOverflow)?;

        let old_buyback_res = old_slot_opt.map_or(0, |s| self.live_orders[s].buyback_reserved_cash);
        let existing_buyback_res = self.accounts[acct_slot]
            .committed_buyback_cash
            .checked_add(self.accounts[acct_slot].pending_buyback_cash)
            .and_then(|v| v.checked_sub(old_buyback_res))
            .ok_or(RejectReason::ArithmeticOverflow)?;

        // Compute resting reducing lots for `order.instrument_id` in O(1) from AcctLineState!
        let mut cand_line_slot_opt = self.get_line_slot_for_acct(acct_slot, order.instrument_id);
        let (line_buys_with_pending, line_sells_with_pending) = if let Some(ls) = cand_line_slot_opt
        {
            let l = &self.acct_lines[ls];
            let mut b = l
                .resting_buys
                .checked_add(l.pending_buys)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let mut s = l
                .resting_sells
                .checked_add(l.pending_sells)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            if let Some(old_slot) = old_slot_opt {
                let old = &self.live_orders[old_slot];
                if old.order.instrument_id == order.instrument_id {
                    match old.order.side {
                        Side::Buy => b = b.saturating_sub(old.remaining_lots),
                        Side::Sell => s = s.saturating_sub(old.remaining_lots),
                    }
                }
            }
            (b, s)
        } else {
            (0, 0)
        };

        let resting_reducing = if cur_pos < 0 {
            line_buys_with_pending
        } else if cur_pos > 0 {
            line_sells_with_pending
        } else {
            0
        };

        let body_idx_opt = self.get_or_compile_rule(ctx);
        let min_liquidation_distance = body_idx_opt.filter(|_| !is_privileged).and_then(|i| {
            self.rule_cache_bodies[i]
                .scalar
                .min_liquidation_distance_bps
        });
        let (rule_kill_switch, rule_is_noop, rule_has_aggregates) = match body_idx_opt {
            None => (KillSwitchMode::Active, true, false),
            Some(body_idx) => {
                let rule = &self.rule_cache_bodies[body_idx];
                (
                    rule.scalar.mode_at(now),
                    false,
                    !rule.aggregates.as_slice().is_empty(),
                )
            }
        };

        // Scope limits see the notional in the unit of the default pool.
        let scope_terms = self.pools.scope_order(pool_idx, order)?;
        let unvalued = matches!(scope_terms, ScopeOrder::Unvalued);
        let scope_order = match &scope_terms {
            ScopeOrder::Converted(converted) => converted,
            ScopeOrder::Native | ScopeOrder::Unvalued => order,
        };

        if !is_privileged
            && !rule_is_noop
            && let (Some(scope_view), Some(body_idx)) = (scope_exposure, body_idx_opt)
        {
            // A halted or restricted scope keeps its own reason.
            if rule_kill_switch != KillSwitchMode::Halted
                && !self.rule_cache_bodies[body_idx].scalar.restricted
            {
                self.check_scope_valuations(body_idx, unvalued, old_slot_opt)?;
            }
            let replaced_info = old_slot_opt.map(|s| {
                let o = &self.live_orders[s];
                (o.order.side, o.remaining_lots, o.remaining_notional)
            });
            let verdict = self.hierarchy.evaluate_compiled_with_replaced(
                ctx,
                &self.rule_cache_bodies[body_idx],
                scope_order,
                i128::from(cur_pos),
                resting_reducing,
                scope_view,
                &self.scope_orders,
                quote,
                now,
                replaced_info,
            );
            if let crate::types::RiskVerdict::Rejected(reason) = verdict {
                return Err(reason);
            }
            if self.active_pending_count > 0 && rule_has_aggregates {
                self.flush_unflushed_pending_to_scope_ledger();
                Self::check_pending_scope_aggregates(
                    &self.pending_scope_ledger,
                    &self.scope_orders,
                    &self.live_orders,
                    &self.rule_cache_bodies[body_idx],
                    ctx,
                    scope_order,
                    scope_view,
                    quote,
                    old_slot_opt,
                )?;
            }
            if rule_has_aggregates
                && old_slot_opt.is_some_and(|s| {
                    self.live_orders[s].order.is_protective() != order.is_protective()
                })
            {
                self.flush_unflushed_pending_to_scope_ledger();
                check_reclassified_order(
                    &self.rule_cache_bodies[body_idx],
                    &self.scope_orders,
                    &self.pending_scope_ledger,
                    order.is_protective(),
                )?;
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
            cash_quantum,
            self.config.fee_treatment,
            fee_model,
        )?;
        let d_lot = cand_raw_loss / i128::from(order.qty_lots);
        let sell_fee_bound = if order.side == Side::Sell && order.kind != InstrumentKind::Spot {
            fee_model.sell_fee_bound(order.instrument_id)
        } else {
            SellFeeBound::NonIncreasing
        };
        let per_lot_fee_slack = match self.config.fee_treatment {
            FeeTreatment::RestingFeesIncluded => {
                let fee_ind = cand_fee_term / i128::from(order.qty_lots);
                match (order.side, sell_fee_bound) {
                    (Side::Buy, _) | (Side::Sell, SellFeeBound::NonIncreasing) => fee_ind,
                    (Side::Sell, SellFeeBound::BoundedByNotionalDelta) => {
                        let cq = i128::try_from(cash_quantum)
                            .map_err(|_| RejectReason::ArithmeticOverflow)?;
                        fee_ind
                            .checked_add(cq)
                            .ok_or(RejectReason::ArithmeticOverflow)?
                    }
                    (Side::Sell, SellFeeBound::RequiresCertifiedIntervalBound) => 0,
                }
            }
            FeeTreatment::Adr0014 => 0,
        };

        let order_notional = if unvalued {
            0
        } else {
            compute_order_notional_with_ref(scope_order, quote)?
        };

        if !is_privileged && !is_reducing_inst {
            self.check_max_leverage(
                acct_slot,
                order,
                cur_pos,
                line_buys_with_pending,
                line_sells_with_pending,
                old_slot_opt,
            )?;
            self.check_funding_limits(ctx.account, order, cur_pos, now)?;
        }

        // Common OptionBuybackPolicy::StrictCash precondition BEFORE reducing exemption.
        let mut cand_buyback_res = 0_i128;
        if is_short_option_buyback
            && let OptionBuybackPolicy::StrictCash(policy) = self.config.option_buyback_policy
        {
            let exempt = match policy {
                StrictCashDefaultPolicy::AllowPrivilegedOnly => is_privileged,
                StrictCashDefaultPolicy::AllowInReduceOnly => {
                    is_privileged || rule_kill_switch == KillSwitchMode::ReduceOnly
                }
                StrictCashDefaultPolicy::DenyAlways => false,
            };
            if !exempt {
                let prem_raw = u128::from(order.qty_lots)
                    .checked_mul(order.limit_price_ticks)
                    .and_then(|v| v.checked_mul(order.lot_size))
                    .and_then(|v| v.checked_mul(order.contract_num))
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                let premium = quantize_fee_quanta(prem_raw, order.contract_den, cash_quantum, true)
                    .map_err(|_| RejectReason::ArithmeticOverflow)?;
                let cash_needed = premium
                    .checked_add(cand_fee_term)
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                let free_cash = cash
                    .checked_sub(existing_res)
                    .and_then(|v| v.checked_sub(existing_buyback_res))
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                if free_cash < cash_needed {
                    return Err(RejectReason::InsufficientCash);
                }
                cand_buyback_res = cash_needed;
            }
        }

        // Spot checks: buys reserve cash principal+fees; sells reserve base inventory per (account, asset).
        let is_spot_buy = order.kind == InstrumentKind::Spot && order.side == Side::Buy;
        let is_spot_sell = order.kind == InstrumentKind::Spot && order.side == Side::Sell;
        let mut reserved_base = 0_u128;
        let mut reserved_cash = cand_res;
        if is_spot_buy {
            let free_cash = cash
                .checked_sub(existing_res)
                .and_then(|v| v.checked_sub(existing_buyback_res))
                .ok_or(RejectReason::ArithmeticOverflow)?;
            if free_cash < cand_res {
                return Err(RejectReason::InsufficientCash);
            }
            if !is_privileged {
                let avail_after_spot_res = collateral
                    .checked_sub(existing_res)
                    .and_then(|v| v.checked_sub(cand_res))
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                if let Some(oracle_impl) = oracle {
                    let positions = positions_opt.unwrap_or(&[]);
                    self.accounts[acct_slot].last_positions_version = None;
                    self.collect_resting_with_oracle(
                        acct_slot,
                        positions,
                        order.instrument_id,
                        order.mark_price_ticks,
                        order.index_price_ticks,
                        cand_mark_seq,
                        replaces_order,
                        fee_model,
                    )?;
                    let query = MarginQuery {
                        account: ctx.account,
                        collateral_quanta: collateral,
                        fee_treatment: self.config.fee_treatment,
                        positions,
                        resting_orders: &self.resting_scratch,
                        candidate: None,
                        leverages: self.leverages.of_account(acct_slot),
                        pool,
                    };
                    let res = oracle_impl
                        .evaluate_margin(&query)
                        .map_err(|_| RejectReason::InvalidState)?;
                    let funding =
                        self.bucket_funding_reserve(acct_slot, Some(positions), None, None)?;
                    if avail_after_spot_res < funding.add_to_required(res.required_with_orders)? {
                        return Err(RejectReason::InsufficientCollateral);
                    }
                } else {
                    if let Some(positions) = positions_opt {
                        self.sync_account_lines(
                            acct_slot,
                            ctx.account,
                            positions,
                            order.instrument_id,
                            cand_line_slot_opt,
                            order.mark_price_ticks,
                            order.index_price_ticks,
                            cand_mark_seq,
                            fee_model,
                        )?;
                        self.accounts[acct_slot].last_positions_version = positions_version;
                        cand_line_slot_opt = cand_line_slot_opt
                            .filter(|&ls| {
                                let l = &self.acct_lines[ls];
                                l.active
                                    && l.account == ctx.account
                                    && l.instrument_id == order.instrument_id
                            })
                            .or_else(|| self.get_line_slot(ctx.account, order.instrument_id));
                    } else if self.accounts[acct_slot].head_dirty_line.is_some() {
                        self.flush_dirty_lines(acct_slot, fee_model)?;
                        cand_line_slot_opt = cand_line_slot_opt.filter(|&ls| {
                            let l = &self.acct_lines[ls];
                            l.active
                                && l.account == ctx.account
                                && l.instrument_id == order.instrument_id
                        });
                    }
                    let acct_req_total = self.ensure_account_total_valid(acct_slot)?;
                    let funding = self.bucket_funding_reserve(acct_slot, None, None, None)?;
                    if avail_after_spot_res < funding.add_to_required(acct_req_total)? {
                        return Err(RejectReason::InsufficientCollateral);
                    }
                }
            }
        }
        if is_spot_sell {
            let base_needed = u128::from(order.qty_lots)
                .checked_mul(order.lot_size)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let base_avail = account_exposure
                .base_quanta(ctx.account, order.instrument_id.0)
                .map_err(|_| RejectReason::InvalidState)?;
            let old_base = old_slot_opt.map_or(0, |s| {
                let o = &self.live_orders[s];
                if o.order.kind == InstrumentKind::Spot
                    && o.order.side == Side::Sell
                    && o.order.instrument_id == order.instrument_id
                {
                    o.reserved_base
                } else {
                    0
                }
            });
            let already_res = cand_line_slot_opt
                .map_or(0, |ls| {
                    let l = &self.acct_lines[ls];
                    l.committed_base.saturating_add(l.pending_base)
                })
                .saturating_sub(old_base);
            let already_res_i128 =
                i128::try_from(already_res).map_err(|_| RejectReason::ArithmeticOverflow)?;
            let free_base = base_avail
                .checked_sub(already_res_i128)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let base_needed_i128 =
                i128::try_from(base_needed).map_err(|_| RejectReason::ArithmeticOverflow)?;
            if free_base < base_needed_i128 {
                return Err(RejectReason::InsufficientCollateral);
            }
            reserved_base = base_needed;
        }

        // Margin / collateral check with risk-reducing exemptions & lazy oracle evaluation.
        let res_excluded = is_spot_buy;
        let mut precomputed_line_req: Option<(i128, i128)> = None;
        let mut pool_equity_after: Option<i128> = None;
        if !is_spot_buy && !is_spot_sell {
            let lhs_fee = match self.config.fee_treatment {
                FeeTreatment::RestingFeesIncluded => 0,
                FeeTreatment::Adr0014 => cand_fee_term,
            };
            let funding = match &isolated {
                Some(host) if !is_privileged && !is_reducing_inst => Some(self.isolated_funding(
                    acct_slot,
                    host,
                    order,
                    (line_buys_with_pending, line_sells_with_pending),
                    account_exposure,
                    fee_model,
                    oracle,
                )?),
                _ => None,
            };
            let free_collateral = funding
                .map_or(collateral, |f| f.pool_free)
                .checked_sub(existing_res)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let avail_after_res = free_collateral
                .checked_sub(lhs_fee)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let adds_exposure = !is_privileged && !is_reducing_inst;
            let funding_candidate = FundingCandidate {
                order,
                position_lots: cur_pos,
                orders: (line_buys_with_pending, line_sells_with_pending),
            };
            let funding_fresh_at = adds_exposure.then_some(now);

            if let Some(oracle_impl) = oracle {
                let positions = positions_opt.unwrap_or(&[]);
                self.accounts[acct_slot].last_positions_version = None;
                self.collect_resting_with_oracle(
                    acct_slot,
                    positions,
                    order.instrument_id,
                    order.mark_price_ticks,
                    order.index_price_ticks,
                    cand_mark_seq,
                    replaces_order,
                    fee_model,
                )?;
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
                    leverages: self.leverages.of_account(acct_slot),
                    pool,
                };
                let res_after = oracle_impl
                    .evaluate_margin(&query_after)
                    .map_err(|_| RejectReason::InvalidState)?;
                self.resting_scratch.pop();

                let required_after = self
                    .bucket_funding_reserve(
                        acct_slot,
                        Some(positions),
                        Some(funding_candidate),
                        funding_fresh_at,
                    )
                    .and_then(|reserve| {
                        Ok((
                            reserve.add_to_positions(res_after.initial_margin_positions_only)?,
                            reserve.add_to_required(res_after.required_with_orders)?,
                        ))
                    });
                let req_delta_free = match required_after {
                    Ok((position_margin, required)) => {
                        let available = match &funding {
                            Some(f) => f.with_position_margin(avail_after_res, position_margin)?,
                            None => avail_after_res,
                        };
                        if let Some(f) = funding.filter(|_| min_liquidation_distance.is_some()) {
                            pool_equity_after =
                                Some(f.pool_equity_after(required, position_margin, lhs_fee)?);
                        }
                        available >= required
                    }
                    Err(reason) if adds_exposure => return Err(reason),
                    // A reduction does not raise the reserve: it passes on the margin alone.
                    Err(_) => false,
                };
                if !req_delta_free {
                    if is_privileged {
                        // Privileged closeout/intervention exempt from collateral check.
                    } else if is_reducing_inst {
                        // Lazy "before" evaluation ONLY when failing free-collateral and risk-reducing (#27)!
                        let query_before = MarginQuery {
                            account: ctx.account,
                            collateral_quanta: collateral,
                            fee_treatment: self.config.fee_treatment,
                            positions,
                            resting_orders: &self.resting_scratch,
                            candidate: None,
                            leverages: self.leverages.of_account(acct_slot),
                            pool,
                        };
                        let res_before = oracle_impl
                            .evaluate_margin(&query_before)
                            .map_err(|_| RejectReason::InvalidState)?;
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
                // Built-in additive margin evaluator (#1, #2, #4, #7, #10, #17, #27).
                let exempt_additive = if is_privileged {
                    true
                } else if is_reducing_inst {
                    if is_short_option_buyback {
                        match self.config.option_buyback_policy {
                            OptionBuybackPolicy::PerInstrumentExemption => true,
                            OptionBuybackPolicy::CollateralDelta
                            | OptionBuybackPolicy::StrictCash(_) => {
                                let loss_check = match self.config.fee_treatment {
                                    FeeTreatment::RestingFeesIncluded => cand_frag_loss,
                                    FeeTreatment::Adr0014 => cand_raw_loss
                                        .max(0)
                                        .checked_add(lhs_fee)
                                        .ok_or(RejectReason::ArithmeticOverflow)?,
                                };
                                loss_check <= free_collateral.max(0)
                            }
                        }
                    } else {
                        true
                    }
                } else {
                    false
                };

                if let Some(positions) = positions_opt {
                    self.sync_account_lines(
                        acct_slot,
                        ctx.account,
                        positions,
                        order.instrument_id,
                        cand_line_slot_opt,
                        order.mark_price_ticks,
                        order.index_price_ticks,
                        cand_mark_seq,
                        fee_model,
                    )?;
                    self.accounts[acct_slot].last_positions_version = positions_version;
                    cand_line_slot_opt = cand_line_slot_opt
                        .filter(|&ls| {
                            let l = &self.acct_lines[ls];
                            l.active
                                && l.account == ctx.account
                                && l.instrument_id == order.instrument_id
                        })
                        .or_else(|| self.get_line_slot(ctx.account, order.instrument_id));
                } else if self.accounts[acct_slot].head_dirty_line.is_some() {
                    self.flush_dirty_lines(acct_slot, fee_model)?;
                    cand_line_slot_opt = cand_line_slot_opt.filter(|&ls| {
                        let l = &self.acct_lines[ls];
                        l.active
                            && l.account == ctx.account
                            && l.instrument_id == order.instrument_id
                    });
                }

                if !exempt_additive {
                    let (cand_req_total, new_line_req) = self.eval_additive_candidate_req(
                        acct_slot,
                        cand_line_slot_opt,
                        order,
                        cand_mark_seq,
                        cand_frag_loss,
                        cand_raw_loss,
                        old_slot_opt,
                        fee_model,
                    )?;
                    let reserve = self.bucket_funding_reserve(
                        acct_slot,
                        None,
                        Some(funding_candidate),
                        funding_fresh_at,
                    )?;
                    let required = reserve.add_to_required(cand_req_total)?;
                    let avail_after_res = match &funding {
                        Some(f) => {
                            let position_margin = reserve.add_to_positions(
                                self.position_margin_at(acct_slot, order, cur_pos)?,
                            )?;
                            let available =
                                f.with_position_margin(avail_after_res, position_margin)?;
                            if min_liquidation_distance.is_some() {
                                pool_equity_after = Some(f.pool_equity_after(
                                    required,
                                    position_margin,
                                    lhs_fee,
                                )?);
                            }
                            available
                        }
                        None => avail_after_res,
                    };
                    if avail_after_res < required {
                        return Err(RejectReason::InsufficientCollateral);
                    }
                    if replaces_order.is_none() {
                        precomputed_line_req = Some((cand_req_total, new_line_req));
                    }
                }
            }

            reserved_cash = match self.config.fee_treatment {
                FeeTreatment::RestingFeesIncluded => cand_frag_loss,
                FeeTreatment::Adr0014 => cand_raw_loss
                    .max(0)
                    .checked_add(cand_fee_term)
                    .ok_or(RejectReason::ArithmeticOverflow)?,
            };
        }

        if let Some(min_bps) = min_liquidation_distance {
            self.check_liquidation_distance(&DistanceCheck {
                account: ctx.account,
                acct_slot,
                order,
                exposure: RestingOrderExposure {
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
                },
                mark_seq: cand_mark_seq,
                position_lots: cur_pos,
                equity: collateral,
                pool_after: pool_equity_after,
                is_isolated: isolated.is_some(),
                is_reducing: is_reducing_inst,
                replaces: replaces_order,
                min_bps,
                positions: positions_opt,
                view: account_exposure,
                fee_model,
            })?;
        }

        // Validate that recording the pending hold & later commit will never overflow.
        let cand_cash_move = if !is_spot_buy
            && !is_spot_sell
            && self.config.fill_subset_semantics == FillSubsetSemantics::AllOrdersFilled
        {
            order_cash_signed_cq(
                cash_quantum,
                order.side,
                order.qty_lots,
                order.limit_price_ticks,
                order.lot_size,
                order.contract_num,
                order.contract_den,
            )?
        } else {
            0
        };

        let (
            delta_open_orders,
            delta_reserved_cash,
            delta_reserved_base,
            delta_spot_res_cash,
            delta_buys,
            delta_sells,
            delta_frag_loss,
            delta_raw_loss_pos,
            delta_cash_buy,
            delta_cash_sell,
        ) = if let Some(old_slot) = old_slot_opt {
            let (
                old_reserved_cash,
                old_reserved_base,
                old_kind,
                old_side,
                old_rem_lots,
                old_limit_ticks,
                old_mark_ticks,
                old_index_ticks,
                old_lot_size,
                old_contract_num,
                old_contract_den,
                old_per_lot_slack,
                old_sell_bound,
                old_d_lot,
                old_frag,
                old_raw,
                old_cash_net,
            ) = {
                let o = &self.live_orders[old_slot];
                (
                    o.reserved_cash,
                    o.reserved_base,
                    o.order.kind,
                    o.order.side,
                    o.remaining_lots,
                    o.order.limit_price_ticks,
                    o.order.mark_price_ticks,
                    o.order.index_price_ticks,
                    o.order.lot_size,
                    o.order.contract_num,
                    o.order.contract_den,
                    o.per_lot_fee_slack,
                    o.sell_fee_bound,
                    o.d_lot,
                    o.frag_loss_quanta,
                    o.raw_loss_quanta,
                    o.cash_net_quanta,
                )
            };
            let d_cash = reserved_cash
                .checked_sub(old_reserved_cash)
                .map_or(0, |v| v.max(0));
            let d_base = reserved_base.saturating_sub(old_reserved_base);
            let d_spot = if is_spot_buy {
                reserved_cash
                    .checked_sub(old_spot_res)
                    .map_or(0, |v| v.max(0))
            } else {
                0
            };
            if is_spot_buy || is_spot_sell {
                (0, d_cash, d_base, d_spot, 0, 0, 0, 0, 0, 0)
            } else {
                let (_, old_frag_at_cur, old_raw_at_cur) = if old_mark_ticks
                    == order.mark_price_ticks
                    && old_index_ticks == order.index_price_ticks
                {
                    (old_d_lot, old_frag, old_raw)
                } else {
                    self.recompute_order_loss_at_mark(
                        order.instrument_id,
                        old_kind,
                        old_side,
                        old_rem_lots,
                        old_limit_ticks,
                        order.mark_price_ticks,
                        order.index_price_ticks,
                        old_lot_size,
                        old_contract_num,
                        old_contract_den,
                        old_per_lot_slack,
                        old_sell_bound,
                        fee_model,
                    )?
                };
                if order.side == old_side {
                    let db = if order.side == Side::Buy {
                        order.qty_lots.saturating_sub(old_rem_lots)
                    } else {
                        0
                    };
                    let ds = if order.side == Side::Sell {
                        order.qty_lots.saturating_sub(old_rem_lots)
                    } else {
                        0
                    };
                    let df = cand_frag_loss
                        .checked_sub(old_frag_at_cur)
                        .map_or(0, |v| v.max(0));
                    let dr = cand_raw_loss
                        .max(0)
                        .checked_sub(old_raw_at_cur.max(0))
                        .map_or(0, |v| v.max(0));
                    let (dcb, dcs) = if self.config.fill_subset_semantics
                        == FillSubsetSemantics::AllOrdersFilled
                    {
                        let diff = cand_cash_move
                            .checked_sub(old_cash_net)
                            .ok_or(RejectReason::ArithmeticOverflow)?;
                        match order.side {
                            Side::Buy => (
                                if order.qty_lots > old_rem_lots {
                                    diff
                                } else {
                                    diff.min(0)
                                },
                                0,
                            ),
                            Side::Sell => (
                                0,
                                if order.qty_lots > old_rem_lots {
                                    diff
                                } else {
                                    diff.min(0)
                                },
                            ),
                        }
                    } else {
                        (0, 0)
                    };
                    (0, d_cash, d_base, d_spot, db, ds, df, dr, dcb, dcs)
                } else {
                    let db = if order.side == Side::Buy {
                        order.qty_lots
                    } else {
                        0
                    };
                    let ds = if order.side == Side::Sell {
                        order.qty_lots
                    } else {
                        0
                    };
                    let (dcb, dcs) = match order.side {
                        Side::Buy => (cand_cash_move, 0),
                        Side::Sell => (0, cand_cash_move),
                    };
                    (
                        0,
                        d_cash,
                        d_base,
                        d_spot,
                        db,
                        ds,
                        cand_frag_loss,
                        cand_raw_loss.max(0),
                        dcb,
                        dcs,
                    )
                }
            }
        } else {
            let (db, ds, df, dr, dcb, dcs) = if is_spot_buy || is_spot_sell {
                (0, 0, 0, 0, 0, 0)
            } else {
                let (dcb, dcs) = match order.side {
                    Side::Buy => (cand_cash_move, 0),
                    Side::Sell => (0, cand_cash_move),
                };
                (
                    if order.side == Side::Buy {
                        order.qty_lots
                    } else {
                        0
                    },
                    if order.side == Side::Sell {
                        order.qty_lots
                    } else {
                        0
                    },
                    cand_frag_loss,
                    cand_raw_loss.max(0),
                    dcb,
                    dcs,
                )
            };
            (
                1,
                reserved_cash,
                reserved_base,
                if is_spot_buy { reserved_cash } else { 0 },
                db,
                ds,
                df,
                dr,
                dcb,
                dcs,
            )
        };

        let delta_buyback_cash = if old_slot_opt.is_some() {
            cand_buyback_res
                .checked_sub(old_buyback_res)
                .map_or(0, |v| v.max(0))
        } else {
            cand_buyback_res
        };

        // Checked arithmetic pre-flight for account & line totals (#17).
        {
            let acct = &self.accounts[acct_slot];
            let _ = acct
                .reserved_cash
                .checked_add(acct.pending_reserved_cash)
                .and_then(|v| v.checked_add(delta_reserved_cash))
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let _ = acct
                .reserved_base
                .checked_add(acct.pending_reserved_base)
                .and_then(|v| v.checked_add(delta_reserved_base))
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let _ = acct
                .spot_res_cash
                .checked_add(acct.pending_spot_res_cash)
                .and_then(|v| v.checked_add(delta_spot_res_cash))
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let _ = acct
                .committed_buyback_cash
                .checked_add(acct.pending_buyback_cash)
                .and_then(|v| v.checked_add(delta_buyback_cash))
                .ok_or(RejectReason::ArithmeticOverflow)?;
        }

        if !is_privileged {
            self.check_open_interest(
                ctx.account,
                order,
                cur_pos,
                cand_line_slot_opt,
                delta_buys,
                delta_sells,
                now,
            )?;
        }

        let line_slot = match cand_line_slot_opt {
            Some(ls) => ls,
            None => self.get_or_create_line_slot(
                acct_slot,
                ctx.account,
                order.instrument_id,
                order.kind,
                order.mark_price_ticks,
                order.index_price_ticks,
                order.lot_size,
                order.contract_num,
                order.contract_den,
            ),
        };
        {
            let l = &self.acct_lines[line_slot];
            let _ = l
                .resting_buys
                .checked_add(l.pending_buys)
                .and_then(|v| v.checked_add(delta_buys))
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let _ = l
                .resting_sells
                .checked_add(l.pending_sells)
                .and_then(|v| v.checked_add(delta_sells))
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let _ = l
                .resting_frag_loss
                .checked_add(l.pending_frag_loss)
                .and_then(|v| v.checked_add(delta_frag_loss))
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let _ = l
                .resting_raw_loss_pos
                .checked_add(l.pending_raw_loss_pos)
                .and_then(|v| v.checked_add(delta_raw_loss_pos))
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let _ = l
                .resting_cash_buy
                .checked_add(l.pending_cash_buy)
                .and_then(|v| v.checked_add(delta_cash_buy))
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let _ = l
                .resting_cash_sell
                .checked_add(l.pending_cash_sell)
                .and_then(|v| v.checked_add(delta_cash_sell))
                .ok_or(RejectReason::ArithmeticOverflow)?;
        }

        let per_lot_reserved_cash =
            if is_spot_buy || self.config.fee_treatment == FeeTreatment::RestingFeesIncluded {
                if order.qty_lots > 0 {
                    reserved_cash / i128::from(order.qty_lots)
                } else {
                    0
                }
            } else {
                d_lot.max(0)
            };
        let fee_reserve_ceiling =
            if is_spot_buy || self.config.fee_treatment == FeeTreatment::RestingFeesIncluded {
                0
            } else {
                cand_fee_term
            };

        let next_pslot = self
            .free_pending_slots
            .last()
            .copied()
            .unwrap_or(self.pending_holds.len());
        let (token, next_gen) = self.mint_token(next_pslot)?;

        // Apply pending hold deltas and register in pending_holds (#5).
        {
            let acct = &mut self.accounts[acct_slot];
            acct.pending_reserved_cash += delta_reserved_cash;
            acct.pending_reserved_base += delta_reserved_base;
            acct.pending_spot_res_cash += delta_spot_res_cash;
            acct.pending_buyback_cash += delta_buyback_cash;
            acct.pending_open_orders = acct.pending_open_orders.saturating_add(delta_open_orders);
        }
        let needs_line_dirty = {
            let l = &mut self.acct_lines[line_slot];
            let prev_order_count = l.live_order_count.saturating_add(l.pending_order_count);
            l.pending_buys += delta_buys;
            l.pending_sells += delta_sells;
            l.pending_frag_loss += delta_frag_loss;
            l.pending_raw_loss_pos += delta_raw_loss_pos;
            l.pending_cash_buy += delta_cash_buy;
            l.pending_cash_sell += delta_cash_sell;
            l.pending_base += delta_reserved_base;
            l.pending_order_count = l.pending_order_count.saturating_add(1);
            l.tracked_position = Some(i128::from(cur_pos));
            l.kind = order.kind;
            l.lot_size = order.lot_size;
            l.contract_num = order.contract_num;
            l.contract_den = order.contract_den;
            if prev_order_count == 0 || l.last_mark_seq == cand_mark_seq {
                l.mark_price_ticks = order.mark_price_ticks;
                l.index_price_ticks = order.index_price_ticks;
                l.last_mark_seq = cand_mark_seq;
                false
            } else {
                cand_mark_seq > l.last_mark_seq
            }
        };
        if needs_line_dirty {
            self.mark_line_dirty(acct_slot, line_slot);
        }
        self.sync_line_inst_watch(line_slot);
        if let Some((tot, l_req)) = precomputed_line_req {
            self.acct_lines[line_slot].cached_req = l_req;
            self.acct_lines[line_slot].cached_req_valid = true;
            self.accounts[acct_slot].cached_total_req = tot;
            self.accounts[acct_slot].cached_total_valid = true;
        } else {
            self.update_line_cached_req(acct_slot, line_slot);
        }

        let scope_chain = ctx.scope_chain();
        let extra_not = if replaces_order.is_none() {
            order_notional
        } else {
            old_slot_opt.map_or(0, |s| {
                order_notional.saturating_sub(self.live_orders[s].remaining_notional)
            })
        };
        let (scope_delta_buys, scope_delta_sells) = if replaces_order.is_none() {
            match order.side {
                Side::Buy => (order.qty_lots, 0),
                Side::Sell => (0, order.qty_lots),
            }
        } else {
            (delta_buys, delta_sells)
        };
        let old_phead = self.acct_lines[line_slot].head_pending_in_line;
        let old_rhead = old_slot_opt.and_then(|s| self.live_orders[s].pending_resize_head);
        let pending = PendingHold {
            token,
            next_gen,
            account: ctx.account,
            acct_slot,
            instrument: order.instrument_id,
            line_slot,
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
            order_notional,
            scope_chain,
            frag_loss_quanta: cand_frag_loss,
            raw_loss_quanta: cand_raw_loss,
            d_lot,
            per_lot_fee_slack,
            sell_fee_bound,
            res_excluded,
            res_quanta: cand_res,
            buyback_reserved_cash: cand_buyback_res,
            replaces_order,
            delta_open_orders,
            reserved_cash,
            reserved_base,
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
            mark_seq: cand_mark_seq,
            applied_scope_notional: extra_not,
            inst_lots_slots: [usize::MAX; 6],
            in_pending_scope_ledger: false,
            active: true,
            prev_in_line: None,
            next_in_line: old_phead,
            prev_resize_for_live: None,
            next_resize_for_live: old_rhead,
            linked_live_slot: old_slot_opt,
            unvalued,
        };
        self.pools.may_hold_unvalued |= unvalued;
        let pslot = self.alloc_pending_slot(pending);
        debug_assert_eq!(pslot, next_pslot);
        if let Some(prev_ph) = old_phead {
            self.pending_holds[prev_ph].prev_in_line = Some(pslot);
        }
        self.acct_lines[line_slot].head_pending_in_line = Some(pslot);
        if let Some(old_slot) = old_slot_opt {
            if let Some(prev_r) = old_rhead {
                self.pending_holds[prev_r].prev_resize_for_live = Some(pslot);
            }
            self.live_orders[old_slot].pending_resize_head = Some(pslot);
        }
        if self.active_pending_count == 0 {
            self.unflushed_pending_slot = Some(pslot);
        } else {
            self.flush_unflushed_pending_to_scope_ledger();
            let inst_lots_slots = self.pending_scope_ledger.add_pending(
                &scope_chain,
                order.instrument_id,
                order.side,
                delta_open_orders,
                scope_delta_buys,
                scope_delta_sells,
                extra_not,
            );
            self.pending_holds[pslot].inst_lots_slots = inst_lots_slots;
            self.pending_holds[pslot].in_pending_scope_ledger = true;
        }
        self.active_pending_count += 1;

        Ok(AdmissionHold {
            gate_id: self.gate_id,
            logical_gate_id: self.config.logical_gate_id,
            token,
            pending_slot: pslot,
            account: ctx.account,
            acct_slot,
            instrument: order.instrument_id,
            line_slot,
            scope_chain,
            order: *order,
            reserved_cash,
            reserved_base,
            res_excluded,
            per_lot_reserved_cash,
            per_lot_fee_slack,
            sell_fee_bound,
            fee_reserve_ceiling,
            order_notional,
            buyback_reserved_cash: cand_buyback_res,
            is_resize: replaces_order.is_some(),
            replaces_order,
            pool: pool.id,
            unvalued,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn compute_strict_cash_buyback_res(
        &self,
        cash_quantum: u128,
        qty_lots: u64,
        initial_qty_lots: u64,
        limit_price_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
        per_lot_fee_slack: i128,
        initial_fee_reserve: i128,
    ) -> Result<i128, RejectReason> {
        if qty_lots == 0 {
            return Ok(0);
        }
        let prem_raw = u128::from(qty_lots)
            .checked_mul(limit_price_ticks)
            .and_then(|v| v.checked_mul(lot_size))
            .and_then(|v| v.checked_mul(contract_num))
            .ok_or(RejectReason::ArithmeticOverflow)?;
        let premium = quantize_fee_quanta(prem_raw, contract_den, cash_quantum, true)
            .map_err(|_| RejectReason::ArithmeticOverflow)?;
        let fee_res = match self.config.fee_treatment {
            FeeTreatment::RestingFeesIncluded => i128::from(qty_lots)
                .checked_mul(per_lot_fee_slack)
                .ok_or(RejectReason::ArithmeticOverflow)?,
            FeeTreatment::Adr0014 => {
                ceil_scale_i128(initial_fee_reserve, qty_lots, initial_qty_lots)?
            }
        };
        premium
            .checked_add(fee_res)
            .ok_or(RejectReason::ArithmeticOverflow)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn eval_additive_candidate_req(
        &mut self,
        acct_slot: usize,
        line_slot_opt: Option<usize>,
        cand: &NewOrderInput,
        cand_mark_seq: u64,
        cand_frag_loss: i128,
        cand_raw_loss: i128,
        old_slot_opt: Option<usize>,
        fee_model: &dyn FeeModel,
    ) -> Result<(i128, i128), RejectReason> {
        let (
            q_lots,
            old_line_req,
            mut buys,
            mut sells,
            mut frag_loss,
            mut raw_loss_pos,
            mut cash_buy,
            mut cash_sell,
        ) = if let Some(ls) = line_slot_opt {
            let (is_idle, line_mark, line_index, line_seq, line_dirty) = {
                let l = &self.acct_lines[ls];
                (
                    l.live_order_count == 0 && l.pending_order_count == 0 && l.pos_lots == 0,
                    l.mark_price_ticks,
                    l.index_price_ticks,
                    l.last_mark_seq,
                    l.mark_dirty,
                )
            };
            if is_idle {
                (0, 0, 0, 0, 0, 0, 0, 0)
            } else {
                if line_dirty
                    || line_mark != cand.mark_price_ticks
                    || line_index != cand.index_price_ticks
                    || line_seq != cand_mark_seq
                {
                    self.refresh_line_orders_for_mark(
                        acct_slot,
                        ls,
                        cand.mark_price_ticks,
                        cand.index_price_ticks,
                        cand_mark_seq,
                        fee_model,
                    )?;
                    self.update_line_cached_req(acct_slot, ls);
                }
                let (
                    pos_lots,
                    cached_valid,
                    cached_req,
                    r_buys,
                    p_buys,
                    r_sells,
                    p_sells,
                    r_frag,
                    p_frag,
                    r_raw,
                    p_raw,
                    r_cb,
                    p_cb,
                    r_cs,
                    p_cs,
                ) = {
                    let l = &self.acct_lines[ls];
                    (
                        l.pos_lots,
                        l.cached_req_valid,
                        l.cached_req,
                        l.resting_buys,
                        l.pending_buys,
                        l.resting_sells,
                        l.pending_sells,
                        l.resting_frag_loss,
                        l.pending_frag_loss,
                        l.resting_raw_loss_pos,
                        l.pending_raw_loss_pos,
                        l.resting_cash_buy,
                        l.pending_cash_buy,
                        l.resting_cash_sell,
                        l.pending_cash_sell,
                    )
                };
                let l_req = if cached_valid {
                    cached_req
                } else {
                    let r = self.compute_stored_line_req(&self.acct_lines[ls])?;
                    self.acct_lines[ls].cached_req = r;
                    self.acct_lines[ls].cached_req_valid = true;
                    r
                };
                (
                    pos_lots,
                    l_req,
                    r_buys
                        .checked_add(p_buys)
                        .ok_or(RejectReason::ArithmeticOverflow)?,
                    r_sells
                        .checked_add(p_sells)
                        .ok_or(RejectReason::ArithmeticOverflow)?,
                    r_frag
                        .checked_add(p_frag)
                        .ok_or(RejectReason::ArithmeticOverflow)?,
                    r_raw
                        .checked_add(p_raw)
                        .ok_or(RejectReason::ArithmeticOverflow)?,
                    r_cb.checked_add(p_cb)
                        .ok_or(RejectReason::ArithmeticOverflow)?,
                    r_cs.checked_add(p_cs)
                        .ok_or(RejectReason::ArithmeticOverflow)?,
                )
            }
        } else {
            (0, 0, 0, 0, 0, 0, 0, 0)
        };

        // Refresh total_before in case refresh_line_orders_for_mark updated cached_total_req.
        let total_before = self.ensure_account_total_valid(acct_slot)?;

        if let Some(old_slot) = old_slot_opt {
            let cur_old = &self.live_orders[old_slot];
            if cur_old.order.instrument_id == cand.instrument_id
                && cur_old.order.kind != InstrumentKind::Spot
            {
                match cur_old.order.side {
                    Side::Buy => buys = buys.saturating_sub(cur_old.remaining_lots),
                    Side::Sell => sells = sells.saturating_sub(cur_old.remaining_lots),
                }
                frag_loss = frag_loss
                    .checked_sub(cur_old.frag_loss_quanta)
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                raw_loss_pos = raw_loss_pos
                    .checked_sub(cur_old.raw_loss_quanta.max(0))
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                match cur_old.order.side {
                    Side::Buy => {
                        cash_buy = cash_buy
                            .checked_sub(cur_old.cash_net_quanta)
                            .ok_or(RejectReason::ArithmeticOverflow)?;
                    }
                    Side::Sell => {
                        cash_sell = cash_sell
                            .checked_sub(cur_old.cash_net_quanta)
                            .ok_or(RejectReason::ArithmeticOverflow)?;
                    }
                }
            }
        }

        match cand.side {
            Side::Buy => {
                buys = buys
                    .checked_add(cand.qty_lots)
                    .ok_or(RejectReason::ArithmeticOverflow)?;
            }
            Side::Sell => {
                sells = sells
                    .checked_add(cand.qty_lots)
                    .ok_or(RejectReason::ArithmeticOverflow)?;
            }
        }
        frag_loss = frag_loss
            .checked_add(cand_frag_loss)
            .ok_or(RejectReason::ArithmeticOverflow)?;
        raw_loss_pos = raw_loss_pos
            .checked_add(cand_raw_loss.max(0))
            .ok_or(RejectReason::ArithmeticOverflow)?;

        if self.config.fill_subset_semantics == FillSubsetSemantics::AllOrdersFilled {
            let cm = order_cash_signed_cq(
                self.pools.cash_quantum(self.accounts[acct_slot].pool_idx),
                cand.side,
                cand.qty_lots,
                cand.limit_price_ticks,
                cand.lot_size,
                cand.contract_num,
                cand.contract_den,
            )?;
            match cand.side {
                Side::Buy => {
                    cash_buy = cash_buy
                        .checked_add(cm)
                        .ok_or(RejectReason::ArithmeticOverflow)?;
                }
                Side::Sell => {
                    cash_sell = cash_sell
                        .checked_add(cm)
                        .ok_or(RejectReason::ArithmeticOverflow)?;
                }
            }
        }

        let new_line_req = self.compute_line_req_from_parts(
            self.accounts[acct_slot].pool_idx,
            cand.kind,
            q_lots,
            cand.mark_price_ticks,
            cand.lot_size,
            cand.contract_num,
            cand.contract_den,
            buys,
            sells,
            frag_loss,
            raw_loss_pos,
            cash_buy,
            cash_sell,
            Some(cand.side),
            self.leverages.get(acct_slot, cand.instrument_id),
        )?;

        let total_after = total_before
            .checked_sub(old_line_req)
            .and_then(|v| v.checked_add(new_line_req))
            .ok_or(RejectReason::ArithmeticOverflow)?;
        Ok((total_after, new_line_req))
    }

    #[inline]
    pub(super) fn invalidate_rule_cache_bodies(&mut self, epoch: u64) {
        let next_gen = self.rule_cache_generation.wrapping_add(1);
        if next_gen == 0 {
            self.rule_cache_tags.fill(RuleCacheTag::default());
            self.rule_cache_lru.fill(0);
            self.rule_cache_generation = 1;
        } else {
            self.rule_cache_generation = next_gen;
        }
        self.rule_cache_body_epoch = epoch;
        self.rule_cache_bodies_len = 0;
        self.rule_cache_free_bodies.clear();
    }

    #[inline]
    pub(super) const fn plru4_touch(state: u8, way: usize) -> u8 {
        match way {
            0 => (state & 0b100) | 0b011,
            1 => (state & 0b100) | 0b001,
            2 => (state & 0b010) | 0b100,
            _ => state & 0b010,
        }
    }

    #[inline]
    pub(super) const fn plru4_victim(state: u8) -> usize {
        if (state & 1) == 0 {
            ((state >> 1) & 1) as usize
        } else {
            2 | (((state >> 2) & 1) as usize)
        }
    }

    #[inline]
    pub(super) fn ctx_cache_set(ctx: &RiskContext, mask: usize) -> usize {
        let h = mix_u64(
            ctx.venue.0
                ^ mix_u64(ctx.account.0).rotate_left(13)
                ^ mix_u64(ctx.strategy.0).rotate_left(29)
                ^ mix_u64(ctx.underlying.0).rotate_left(41)
                ^ mix_u64(ctx.instrument.0).rotate_left(53),
        );
        (h as usize) & mask
    }

    #[inline]
    pub(super) fn get_or_compile_rule(&mut self, ctx: &RiskContext) -> Option<usize> {
        let set = Self::ctx_cache_set(ctx, self.rule_cache_mask);
        let base = set << 2;
        let epoch = self.hierarchy.config_epoch();
        let cache_gen = self.rule_cache_generation;
        let tags = &self.rule_cache_tags[base..base + RULE_CACHE_WAYS];
        for (way, tag) in tags.iter().enumerate() {
            if tag.valid != 0 && tag.cache_gen == cache_gen && tag.epoch == epoch && tag.ctx == *ctx
            {
                self.rule_cache_lru[set] = Self::plru4_touch(self.rule_cache_lru[set], way);
                return (tag.body_idx != RULE_BODY_NOOP).then_some(tag.body_idx as usize);
            }
        }
        self.compile_and_cache_rule(ctx, set, base, epoch)
    }

    #[cold]
    #[inline(never)]
    pub(super) fn compile_and_cache_rule(
        &mut self,
        ctx: &RiskContext,
        set: usize,
        base: usize,
        epoch: u64,
    ) -> Option<usize> {
        if self.rule_cache_body_epoch != epoch {
            self.invalidate_rule_cache_bodies(epoch);
        }
        let cache_gen = self.rule_cache_generation;
        let victim_way = {
            let tags = &self.rule_cache_tags[base..base + RULE_CACHE_WAYS];
            let mut free_way = None;
            for (way, tag) in tags.iter().enumerate() {
                if tag.valid == 0 || tag.cache_gen != cache_gen || tag.epoch != epoch {
                    free_way = Some(way);
                    break;
                }
            }
            free_way.unwrap_or_else(|| Self::plru4_victim(self.rule_cache_lru[set]))
        };

        let compiled = self.hierarchy.compile_rule(ctx);
        let is_noop = compiled.scalar.kill_switch == KillSwitchMode::Active
            && !compiled.scalar.restricted
            && compiled.scalar.max_order_qty.is_none()
            && compiled.scalar.max_order_notional.is_none()
            && compiled.scalar.price_band_bps.is_none()
            && compiled.scalar.max_md_age_ns.is_none()
            && !compiled.scalar.reference_prices.is_active()
            && compiled.scalar.min_liquidation_distance_bps.is_none()
            && compiled.scalar.market.is_clear()
            && compiled.aggregates.as_slice().is_empty();

        let idx = base + victim_way;
        let old_tag = self.rule_cache_tags[idx];
        let old_live_body = if old_tag.valid != 0
            && old_tag.cache_gen == cache_gen
            && old_tag.body_idx != RULE_BODY_NOOP
        {
            Some(old_tag.body_idx)
        } else {
            None
        };

        let body_idx = if is_noop {
            if let Some(old_idx) = old_live_body {
                self.rule_cache_free_bodies.push(old_idx);
            }
            RULE_BODY_NOOP
        } else if let Some(old_idx) = old_live_body {
            self.rule_cache_bodies[old_idx as usize] = compiled;
            old_idx
        } else if let Some(free_idx) = self.rule_cache_free_bodies.pop() {
            self.rule_cache_bodies[free_idx as usize] = compiled;
            free_idx
        } else {
            let slot = self.rule_cache_bodies_len;
            let idx_u32 = u32::try_from(slot).expect("rule cache body count exceeds u32::MAX - 1");
            assert!(idx_u32 != RULE_BODY_NOOP);
            if slot < self.rule_cache_bodies.len() {
                self.rule_cache_bodies[slot] = compiled;
            } else {
                self.rule_cache_bodies.push(compiled);
            }
            self.rule_cache_bodies_len = slot + 1;
            idx_u32
        };

        self.rule_cache_tags[idx] = RuleCacheTag {
            ctx: *ctx,
            cache_gen,
            epoch,
            body_idx,
            valid: 1,
        };
        self.rule_cache_lru[set] = Self::plru4_touch(self.rule_cache_lru[set], victim_way);
        if is_noop {
            None
        } else {
            Some(body_idx as usize)
        }
    }
}
