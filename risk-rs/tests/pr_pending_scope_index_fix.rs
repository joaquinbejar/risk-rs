//! Regression tests for issue #41 (`fix/indexed-pending-scope-holds`):
//! O(1) per-scope and per-(scope, instrument) pending-hold indexing in `AdmissionGate`.
#![allow(clippy::too_many_arguments)]

use std::collections::BTreeMap;
use std::time::Instant;

use proptest::prelude::*;
use risk_rs::limits::compute_order_notional_with_ref;
use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    AdmissionHold, InstrumentId, InstrumentKind, LinearTierTable, NewOrderInput, OrderId,
    OrderShape, PositionEntry, PrivilegedOrigin, ReferenceQuote, RejectReason, RiskContext,
    RiskError, RiskVerdict, ScopeAggregateThresholds, ScopeExposureView, ScopeKey, ScopeLimits,
    Side, StrategyId, TimestampNs, UnderlyingId, VenueId, ZeroFeeModel, is_per_instrument_reducing,
};

#[derive(Default, Clone)]
struct TestHost {
    collateral: i128,
    positions: BTreeMap<AccountId, Vec<PositionEntry>>,
    scope_pos: BTreeMap<(ScopeKey, InstrumentId), i64>,
    scope_gross: BTreeMap<ScopeKey, i128>,
    scope_net: BTreeMap<ScopeKey, i128>,
    scope_equity: BTreeMap<ScopeKey, i128>,
}

impl TestHost {
    fn with_collateral(collateral: i128) -> Self {
        Self {
            collateral,
            ..Self::default()
        }
    }
}

impl AccountExposureView for TestHost {
    fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(self.collateral)
    }
    fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(self.collateral)
    }
    fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
        Ok(self.collateral)
    }
    fn position_lots(
        &self,
        account: AccountId,
        instrument: InstrumentId,
    ) -> Result<i64, RiskError> {
        Ok(self
            .positions
            .get(&account)
            .and_then(|v| v.iter().find(|p| p.instrument_id == instrument))
            .map_or(0, |p| p.position_lots))
    }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn open_positions(&self, account: AccountId) -> Result<&[PositionEntry], RiskError> {
        Ok(self.positions.get(&account).map_or(&[], |v| v.as_slice()))
    }
}

impl ScopeExposureView for TestHost {
    fn scope_position_lots(
        &self,
        scope: ScopeKey,
        instrument: InstrumentId,
    ) -> Result<i64, RiskError> {
        Ok(*self.scope_pos.get(&(scope, instrument)).unwrap_or(&0))
    }
    fn scope_gross_notional(&self, scope: ScopeKey) -> Result<i128, RiskError> {
        Ok(*self.scope_gross.get(&scope).unwrap_or(&0))
    }
    fn scope_net_notional(&self, scope: ScopeKey) -> Result<i128, RiskError> {
        Ok(*self.scope_net.get(&scope).unwrap_or(&0))
    }
    fn scope_equity_quanta(&self, scope: ScopeKey) -> Result<Option<i128>, RiskError> {
        Ok(self.scope_equity.get(&scope).copied())
    }
}

fn make_ctx(venue: u64, account: u64, strategy: u64, underlying: u64, inst: u64) -> RiskContext {
    RiskContext {
        venue: VenueId(venue),
        account: AccountId(account),
        strategy: StrategyId(strategy),
        underlying: UnderlyingId(underlying),
        instrument: InstrumentId(inst),
    }
}

fn make_perp(inst: u64, side: Side, qty: u64, px: u128) -> NewOrderInput {
    NewOrderInput {
        instrument_id: InstrumentId(inst),
        kind: InstrumentKind::LinearFutureOrPerp,
        side,
        qty_lots: qty,
        limit_price_ticks: px,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks: px,
        index_price_ticks: px,
        tick_size: 1,
        is_cancel: false,
        reduce_only: false,
        trigger: false,
    }
}

fn make_spot(inst: u64, side: Side, qty: u64, px: u128) -> NewOrderInput {
    NewOrderInput {
        instrument_id: InstrumentId(inst),
        kind: InstrumentKind::Spot,
        side,
        qty_lots: qty,
        limit_price_ticks: px,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks: px,
        index_price_ticks: px,
        tick_size: 1,
        is_cancel: false,
        reduce_only: false,
        trigger: false,
    }
}

fn scale_order_notional(initial: u128, rem: u64, init: u64) -> u128 {
    if rem == 0 || initial == 0 {
        return 0;
    }
    if rem >= init || init == 0 {
        return initial;
    }
    let rem_u = u128::from(rem);
    let init_u = u128::from(init);
    let q = initial / init_u;
    let r = initial % init_u;
    let q_part = q.saturating_mul(rem_u);
    let r_num = r.saturating_mul(rem_u);
    let r_ceil = (r_num / init_u).saturating_add(u128::from(r_num % init_u != 0));
    q_part.saturating_add(r_ceil).min(initial)
}

#[derive(Clone, Debug)]
struct OracleLive {
    account: AccountId,
    scope_chain: [ScopeKey; 6],
    order: NewOrderInput,
    remaining_lots: u64,
    initial_qty_lots: u64,
    initial_order_notional: u128,
    remaining_notional: u128,
    pending_resize: bool,
}

#[derive(Debug)]
struct OraclePending {
    hold: AdmissionHold,
    account: AccountId,
    scope_chain: [ScopeKey; 6],
    order: NewOrderInput,
    order_notional: u128,
    replaces_order: Option<OrderId>,
    target_alive: bool,
    delta_open_orders: u32,
    delta_buys: u64,
    delta_sells: u64,
}

/// Explicit reference full-scan oracle reproducing pre-PR #41 `pending_holds` scan semantics.
struct FullScanOracle {
    live: BTreeMap<OrderId, OracleLive>,
    pending: Vec<OraclePending>,
    marks: BTreeMap<InstrumentId, (u128, u128)>,
}

impl FullScanOracle {
    fn new() -> Self {
        Self {
            live: BTreeMap::new(),
            pending: Vec::new(),
            marks: BTreeMap::new(),
        }
    }

    fn record_mark(&mut self, inst: InstrumentId, mark: u128, index: u128) {
        self.marks.insert(inst, (mark, index));
    }

    fn evaluate_scope_verdict(
        &self,
        gate: &AdmissionGate,
        ctx: &RiskContext,
        order: &NewOrderInput,
        host: &TestHost,
        quote: Option<&ReferenceQuote>,
        now: TimestampNs,
        replaces_order: Option<OrderId>,
    ) -> Result<(), RejectReason> {
        if let Some(old_id) = replaces_order {
            let Some(old_live) = self.live.get(&old_id) else {
                return Err(RejectReason::InvalidState);
            };
            if old_live.scope_chain != ctx.scope_chain() {
                return Err(RejectReason::InvalidState);
            }
        }
        let cur_pos = host
            .position_lots(ctx.account, order.instrument_id)
            .map_err(|_| RejectReason::InvalidState)?;
        let mut resting_buys_acct = 0_u64;
        let mut resting_sells_acct = 0_u64;
        for (oid, o) in &self.live {
            if o.account == ctx.account
                && o.order.instrument_id == order.instrument_id
                && o.order.kind != InstrumentKind::Spot
                && replaces_order != Some(*oid)
            {
                match o.order.side {
                    Side::Buy => resting_buys_acct += o.remaining_lots,
                    Side::Sell => resting_sells_acct += o.remaining_lots,
                }
            }
        }
        for p in &self.pending {
            if p.account == ctx.account && p.order.instrument_id == order.instrument_id {
                resting_buys_acct += p.delta_buys;
                resting_sells_acct += p.delta_sells;
            }
        }
        let resting_reducing = if cur_pos < 0 {
            resting_buys_acct
        } else if cur_pos > 0 {
            resting_sells_acct
        } else {
            0
        };

        let rule = gate.hierarchy().compile_rule(ctx);
        let replaced_info = replaces_order
            .and_then(|old_id| self.live.get(&old_id))
            .map(|o| (o.order.side, o.remaining_lots, o.remaining_notional));
        let base_verdict = gate.hierarchy().evaluate_compiled_with_replaced(
            ctx,
            &rule,
            order,
            i128::from(cur_pos),
            resting_reducing,
            host,
            gate.scope_orders(),
            quote,
            now,
            replaced_info,
        );
        if let RiskVerdict::Rejected(reason) = base_verdict {
            return Err(reason);
        }

        if self.pending.is_empty() || rule.aggregates.as_slice().is_empty() {
            return Ok(());
        }

        let order_notional = compute_order_notional_with_ref(order, quote)?;
        let replaces_existing = replaces_order.is_some();

        for &(scope_key, ref thr, _) in rule.aggregates.as_slice() {
            let mut pend_open = 0_u32;
            let mut pend_inst_buys = 0_u64;
            let mut pend_inst_sells = 0_u64;
            let mut pend_buy_notional = 0_u128;
            let mut pend_sell_notional = 0_u128;

            // Explicit O(N) full scan over all active unsettled pending holds.
            for ph in &self.pending {
                if !ph.scope_chain.contains(&scope_key) {
                    continue;
                }
                pend_open = pend_open.saturating_add(ph.delta_open_orders);
                if ph.replaces_order.is_none() {
                    if ph.order.instrument_id == order.instrument_id {
                        match ph.order.side {
                            Side::Buy => {
                                pend_inst_buys = pend_inst_buys.saturating_add(ph.order.qty_lots);
                            }
                            Side::Sell => {
                                pend_inst_sells = pend_inst_sells.saturating_add(ph.order.qty_lots);
                            }
                        }
                    }
                    match ph.order.side {
                        Side::Buy => {
                            pend_buy_notional = pend_buy_notional.saturating_add(ph.order_notional);
                        }
                        Side::Sell => {
                            pend_sell_notional =
                                pend_sell_notional.saturating_add(ph.order_notional);
                        }
                    }
                } else {
                    if ph.order.instrument_id == order.instrument_id {
                        pend_inst_buys = pend_inst_buys.saturating_add(ph.delta_buys);
                        pend_inst_sells = pend_inst_sells.saturating_add(ph.delta_sells);
                    }
                    if let Some(old_id) = ph.replaces_order
                        && ph.target_alive
                        && let Some(old_live) = self.live.get(&old_id)
                    {
                        let extra_not = ph
                            .order_notional
                            .saturating_sub(old_live.remaining_notional);
                        match ph.order.side {
                            Side::Buy => {
                                pend_buy_notional = pend_buy_notional.saturating_add(extra_not);
                            }
                            Side::Sell => {
                                pend_sell_notional = pend_sell_notional.saturating_add(extra_not);
                            }
                        }
                    }
                }
            }

            if !order.is_cancel
                && !replaces_existing
                && thr.max_open_orders.is_some_and(|max| {
                    gate.scope_orders()
                        .open_orders(scope_key)
                        .saturating_add(pend_open)
                        >= max
                })
            {
                return Err(RejectReason::MaxOpenOrdersExceeded);
            }

            let old_live_opt = replaces_order
                .and_then(|old_id| self.live.get(&old_id))
                .filter(|o| o.scope_chain.contains(&scope_key));

            let mut cached_scope_red: Option<bool> = None;
            let query_scope_pos = || -> Result<(i64, u64, u64, bool), RejectReason> {
                let s_pos = host
                    .scope_position_lots(scope_key, order.instrument_id)
                    .map_err(|_| RejectReason::InvalidState)?;
                let (mut rest_b, mut rest_s) = gate
                    .scope_orders()
                    .resting_lots(scope_key, order.instrument_id);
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
                let cur_gross = host
                    .scope_gross_notional(scope_key)
                    .map_err(|_| RejectReason::InvalidState)?;
                let (mut rest_buy, mut rest_sell) =
                    gate.scope_orders().scope_resting_notionals(scope_key);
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
                    let equity_opt = host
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
                let cur_net = host
                    .scope_net_notional(scope_key)
                    .map_err(|_| RejectReason::InvalidState)?;
                let (mut rest_buy, mut rest_sell) =
                    gate.scope_orders().scope_resting_notionals(scope_key);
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
        Ok(())
    }

    fn record_reserve(&mut self, hold: AdmissionHold, ctx: &RiskContext, order: &NewOrderInput) {
        let is_spot = order.kind == InstrumentKind::Spot;
        let (db, ds) = if is_spot {
            (0, 0)
        } else {
            match order.side {
                Side::Buy => (order.qty_lots, 0),
                Side::Sell => (0, order.qty_lots),
            }
        };
        let order_notional = compute_order_notional_with_ref(order, None).unwrap();
        self.pending.push(OraclePending {
            hold,
            account: ctx.account,
            scope_chain: ctx.scope_chain(),
            order: *order,
            order_notional,
            replaces_order: None,
            target_alive: false,
            delta_open_orders: 1,
            delta_buys: db,
            delta_sells: ds,
        });
    }

    fn record_resize(
        &mut self,
        hold: AdmissionHold,
        ctx: &RiskContext,
        old_id: OrderId,
        new_order: &NewOrderInput,
    ) {
        let is_spot = new_order.kind == InstrumentKind::Spot;
        let old = self.live.get_mut(&old_id).unwrap();
        old.pending_resize = true;
        let (db, ds) = if is_spot {
            (0, 0)
        } else if new_order.side == old.order.side {
            match new_order.side {
                Side::Buy => (new_order.qty_lots.saturating_sub(old.remaining_lots), 0),
                Side::Sell => (0, new_order.qty_lots.saturating_sub(old.remaining_lots)),
            }
        } else {
            match new_order.side {
                Side::Buy => (new_order.qty_lots, 0),
                Side::Sell => (0, new_order.qty_lots),
            }
        };
        let order_notional = compute_order_notional_with_ref(new_order, None).unwrap();
        self.pending.push(OraclePending {
            hold,
            account: ctx.account,
            scope_chain: ctx.scope_chain(),
            order: *new_order,
            order_notional,
            replaces_order: Some(old_id),
            target_alive: true,
            delta_open_orders: 0,
            delta_buys: db,
            delta_sells: ds,
        });
    }

    fn settle(&mut self, idx: usize) -> OraclePending {
        let p = self.pending.remove(idx);
        if let Some(old_id) = p.replaces_order
            && p.target_alive
            && let Some(old) = self.live.get_mut(&old_id)
        {
            old.pending_resize = false;
        }
        p
    }

    fn commit(&mut self, idx: usize, order_id: OrderId, gate: &mut AdmissionGate) {
        let p = self.settle(idx);
        gate.commit(p.hold, order_id);
        if let Some(old_id) = p.replaces_order {
            if !p.target_alive || !self.live.contains_key(&old_id) {
                return;
            }
            if old_id == order_id {
                if let Some(old) = self.live.get_mut(&old_id) {
                    old.scope_chain = p.scope_chain;
                    old.order = p.order;
                    old.remaining_lots = p.order.qty_lots;
                    old.initial_qty_lots = p.order.qty_lots;
                    old.initial_order_notional = p.order_notional;
                    old.remaining_notional = p.order_notional;
                    old.pending_resize = false;
                    return;
                }
            } else {
                for ph in &mut self.pending {
                    if ph.replaces_order == Some(old_id) {
                        ph.target_alive = false;
                    }
                }
                self.live.remove(&old_id);
            }
        }
        for ph in &mut self.pending {
            if ph.replaces_order == Some(order_id) {
                ph.target_alive = false;
            }
        }
        self.live.remove(&order_id);
        self.live.insert(
            order_id,
            OracleLive {
                account: p.account,
                scope_chain: p.scope_chain,
                order: p.order,
                remaining_lots: p.order.qty_lots,
                initial_qty_lots: p.order.qty_lots,
                initial_order_notional: p.order_notional,
                remaining_notional: p.order_notional,
                pending_resize: false,
            },
        );
    }

    fn try_commit(
        &mut self,
        idx: usize,
        order_id: OrderId,
        gate: &mut AdmissionGate,
    ) -> Result<(), RejectReason> {
        let missing_target = self.pending[idx].replaces_order.is_some_and(|old_id| {
            !self.pending[idx].target_alive || !self.live.contains_key(&old_id)
        });
        let is_dup =
            self.pending[idx].replaces_order != Some(order_id) && self.live.contains_key(&order_id);
        if missing_target || is_dup {
            let p = self.settle(idx);
            let res = gate.try_commit(p.hold, order_id);
            assert_eq!(res, Err(RejectReason::InvalidState));
            return res;
        }
        let p = self.settle(idx);
        gate.try_commit(p.hold, order_id)?;
        if let Some(old_id) = p.replaces_order {
            if old_id == order_id {
                if let Some(old) = self.live.get_mut(&old_id) {
                    old.scope_chain = p.scope_chain;
                    old.order = p.order;
                    old.remaining_lots = p.order.qty_lots;
                    old.initial_qty_lots = p.order.qty_lots;
                    old.initial_order_notional = p.order_notional;
                    old.remaining_notional = p.order_notional;
                    old.pending_resize = false;
                    return Ok(());
                }
            } else {
                for ph in &mut self.pending {
                    if ph.replaces_order == Some(old_id) {
                        ph.target_alive = false;
                    }
                }
                self.live.remove(&old_id);
            }
        }
        self.live.insert(
            order_id,
            OracleLive {
                account: p.account,
                scope_chain: p.scope_chain,
                order: p.order,
                remaining_lots: p.order.qty_lots,
                initial_qty_lots: p.order.qty_lots,
                initial_order_notional: p.order_notional,
                remaining_notional: p.order_notional,
                pending_resize: false,
            },
        );
        Ok(())
    }

    fn rollback(&mut self, idx: usize, gate: &mut AdmissionGate) {
        let p = self.settle(idx);
        gate.rollback(p.hold);
    }

    fn on_fill(&mut self, order_id: OrderId, filled_lots: u64, gate: &mut AdmissionGate) {
        gate.on_fill(order_id, filled_lots, 0, 0);
        if let Some(o) = self.live.get_mut(&order_id) {
            let filled = filled_lots.min(o.remaining_lots);
            if filled > 0 {
                o.remaining_lots -= filled;
                o.order.qty_lots = o.remaining_lots;
                o.remaining_notional = scale_order_notional(
                    o.initial_order_notional,
                    o.remaining_lots,
                    o.initial_qty_lots,
                );
                let new_remaining = o.remaining_lots;
                let old_side = o.order.side;
                for ph in &mut self.pending {
                    if ph.replaces_order == Some(order_id) && ph.target_alive {
                        let is_spot = ph.order.kind == InstrumentKind::Spot;
                        let (db, ds) = if is_spot {
                            (0, 0)
                        } else if ph.order.side == old_side {
                            match ph.order.side {
                                Side::Buy => (ph.order.qty_lots.saturating_sub(new_remaining), 0),
                                Side::Sell => (0, ph.order.qty_lots.saturating_sub(new_remaining)),
                            }
                        } else {
                            match ph.order.side {
                                Side::Buy => (ph.order.qty_lots, 0),
                                Side::Sell => (0, ph.order.qty_lots),
                            }
                        };
                        ph.delta_buys = db;
                        ph.delta_sells = ds;
                    }
                }
            }
        }
    }

    fn release(&mut self, order_id: OrderId, gate: &mut AdmissionGate) {
        gate.release(order_id);
        for ph in &mut self.pending {
            if ph.replaces_order == Some(order_id) {
                ph.target_alive = false;
            }
        }
        self.live.remove(&order_id);
    }
}

struct Rng64(u64);

impl Rng64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn gen_range(&mut self, upper: usize) -> usize {
        (self.next_u64() as usize) % upper
    }
}

fn configure_tight_scopes(
    gate: &mut AdmissionGate,
    host: &mut TestHost,
    accounts: &[u64],
    strategies: &[u64],
    venues: &[u64],
    underlyings: &[u64],
    instruments: &[u64],
) {
    let global_lim = ScopeLimits {
        aggregates: ScopeAggregateThresholds {
            max_open_orders: Some(24),
            max_position_abs: Some(120),
            max_gross_notional: Some(18_000),
            max_net_notional: Some(12_000),
            max_leverage_bps: Some(50_000),
            open_order_limit: None,
        },
        ..ScopeLimits::default()
    };
    gate.hierarchy_mut()
        .set_scope_limits(ScopeKey::Global, global_lim)
        .unwrap();
    host.scope_equity.insert(ScopeKey::Global, 4_000);

    for &v in venues {
        let k = ScopeKey::Venue(VenueId(v));
        gate.hierarchy_mut()
            .set_scope_limits(
                k,
                ScopeLimits {
                    aggregates: ScopeAggregateThresholds {
                        max_open_orders: Some(20),
                        max_position_abs: Some(100),
                        max_gross_notional: Some(15_000),
                        max_net_notional: Some(10_000),
                        max_leverage_bps: Some(40_000),
                        open_order_limit: None,
                    },
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
        host.scope_equity.insert(k, 3_500);
    }
    for &a in accounts {
        let k = ScopeKey::Account(AccountId(a));
        gate.hierarchy_mut()
            .set_scope_limits(
                k,
                ScopeLimits {
                    aggregates: ScopeAggregateThresholds {
                        max_open_orders: Some(10),
                        max_position_abs: Some(60),
                        max_gross_notional: Some(8_000),
                        max_net_notional: Some(5_000),
                        max_leverage_bps: Some(30_000),
                        open_order_limit: None,
                    },
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
        host.scope_equity.insert(k, 2_500);
    }
    for &s in strategies {
        let k = ScopeKey::Strategy(StrategyId(s));
        gate.hierarchy_mut()
            .set_scope_limits(
                k,
                ScopeLimits {
                    aggregates: ScopeAggregateThresholds {
                        max_open_orders: Some(8),
                        max_position_abs: Some(50),
                        max_gross_notional: Some(7_000),
                        max_net_notional: Some(4_500),
                        max_leverage_bps: Some(25_000),
                        open_order_limit: None,
                    },
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
        host.scope_equity.insert(k, 2_500);
    }
    for &u in underlyings {
        let k = ScopeKey::Underlying(UnderlyingId(u));
        gate.hierarchy_mut()
            .set_scope_limits(
                k,
                ScopeLimits {
                    aggregates: ScopeAggregateThresholds {
                        max_open_orders: Some(8),
                        max_position_abs: Some(50),
                        max_gross_notional: Some(7_000),
                        max_net_notional: Some(4_500),
                        max_leverage_bps: Some(25_000),
                        open_order_limit: None,
                    },
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
        host.scope_equity.insert(k, 2_500);
    }
    for &i in instruments {
        let k = ScopeKey::Instrument(InstrumentId(i));
        gate.hierarchy_mut()
            .set_scope_limits(
                k,
                ScopeLimits {
                    aggregates: ScopeAggregateThresholds {
                        max_open_orders: Some(8),
                        max_position_abs: Some(45),
                        max_gross_notional: Some(6_500),
                        max_net_notional: Some(4_000),
                        max_leverage_bps: Some(20_000),
                        open_order_limit: None,
                    },
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
        host.scope_equity.insert(k, 2_500);
    }
}

#[test]
fn differential_randomized_lifecycle_matches_full_scan_oracle() {
    struct FuzzConfig<'a> {
        accounts: &'a [u64],
        strategies: &'a [u64],
        venues: &'a [u64],
        underlyings: &'a [u64],
        instruments: &'a [u64],
        seed: u64,
    }
    let tiers = LinearTierTable::flat(10, 5, 1).unwrap();
    // Test across multiple seeds covering both dense (< 4_096) and sparse (>= 4_096) IDs.
    let configs = [
        FuzzConfig {
            accounts: &[1, 2, 3],
            strategies: &[1, 2],
            venues: &[1, 2],
            underlyings: &[1],
            instruments: &[1, 2],
            seed: 0xDEAD_BEEF_CAFE_0001,
        },
        FuzzConfig {
            accounts: &[1, 5_001, 5_002],
            strategies: &[1, 6_001],
            venues: &[1, 7_001],
            underlyings: &[1, 8_001],
            instruments: &[1, 9_001],
            seed: 0xFACE_B00C_1234_0002,
        },
    ];

    for cfg in &configs {
        let FuzzConfig {
            accounts,
            strategies,
            venues,
            underlyings,
            instruments,
            seed,
        } = *cfg;
        let mut rng = Rng64(seed);
        let (mut gate, cap) =
            AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
        let cap = cap.unwrap();
        let mut host = TestHost::with_collateral(10_000_000_000);
        configure_tight_scopes(
            &mut gate,
            &mut host,
            accounts,
            strategies,
            venues,
            underlyings,
            instruments,
        );

        // Pre-register half the combinations and leave others lazy to exercise both paths.
        for &a in accounts {
            let c = make_ctx(venues[0], a, strategies[0], underlyings[0], instruments[0]);
            gate.pre_register(AccountId(a), &c.scope_chain());
        }

        let mut oracle = FullScanOracle::new();
        let mut next_oid = 1_u64;
        let mut rejections_seen = 0_usize;
        let mut resizes_seen = 0_usize;
        let mut partial_fills_with_pending_resize = 0_usize;
        let mut releases_with_pending_resize = 0_usize;

        for step in 0..3_000_u64 {
            let a = accounts[rng.gen_range(accounts.len())];
            let s = strategies[rng.gen_range(strategies.len())];
            let v = venues[rng.gen_range(venues.len())];
            let u = underlyings[rng.gen_range(underlyings.len())];
            let inst = instruments[rng.gen_range(instruments.len())];
            let ctx = make_ctx(v, a, s, u, inst);
            let side = if rng.gen_range(2) == 0 {
                Side::Buy
            } else {
                Side::Sell
            };
            let qty = (rng.gen_range(12) + 1) as u64;
            let px = ((rng.gen_range(5) + 1) * 50) as u128;
            let ord = if step % 17 == 0 {
                make_spot(inst, side, qty, px)
            } else {
                make_perp(inst, side, qty, px)
            };

            let action = rng.gen_range(100);
            if action < 34 {
                // Reserve
                let expected = oracle.evaluate_scope_verdict(
                    &gate,
                    &ctx,
                    &ord,
                    &host,
                    None,
                    TimestampNs(step + 1),
                    None,
                );
                let actual = gate.reserve(
                    &ctx,
                    &ord,
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(step + 1),
                );
                oracle.record_mark(
                    ord.instrument_id,
                    ord.mark_price_ticks,
                    ord.index_price_ticks,
                );
                match (expected, actual) {
                    (Ok(()), Ok(hold)) => oracle.record_reserve(hold, &ctx, &ord),
                    (Err(e1), Err(e2)) => {
                        assert_eq!(e1, e2, "step={step}: reserve reject mismatch");
                        rejections_seen += 1;
                    }
                    (e1, e2) => {
                        panic!("step={step}: reserve verdict mismatch: oracle={e1:?}, gate={e2:?}")
                    }
                }
            } else if action < 52 && !oracle.live.is_empty() {
                // Resize an active live order (sometimes changing side or strategy/venue!)
                let keys: Vec<OrderId> = oracle.live.keys().copied().collect();
                let target_oid = keys[rng.gen_range(keys.len())];
                let old_live = oracle.live.get(&target_oid).unwrap().clone();
                if old_live.pending_resize {
                    continue;
                }
                let r_ctx = make_ctx(
                    if rng.gen_range(4) == 0 {
                        venues[rng.gen_range(venues.len())]
                    } else {
                        old_live.scope_chain[1].raw_id_or_1()
                    },
                    old_live.account.0,
                    if rng.gen_range(3) == 0 {
                        strategies[rng.gen_range(strategies.len())]
                    } else {
                        old_live.scope_chain[3].raw_id_or_1()
                    },
                    old_live.scope_chain[4].raw_id_or_1(),
                    old_live.order.instrument_id.0,
                );
                let new_side = if rng.gen_range(5) == 0 {
                    match old_live.order.side {
                        Side::Buy => Side::Sell,
                        Side::Sell => Side::Buy,
                    }
                } else {
                    old_live.order.side
                };
                let new_qty = (rng.gen_range(16) + 1) as u64;
                let new_px = ((rng.gen_range(5) + 1) * 50) as u128;
                let old_shape = OrderShape {
                    side: old_live.order.side,
                    qty_lots: old_live.remaining_lots,
                    limit_price_ticks: old_live.order.limit_price_ticks,
                    reduce_only: false,
                    trigger: false,
                };
                let new_shape = OrderShape {
                    side: new_side,
                    qty_lots: new_qty,
                    limit_price_ticks: new_px,
                    reduce_only: false,
                    trigger: false,
                };
                let (cur_mark, cur_index) = oracle
                    .marks
                    .get(&old_live.order.instrument_id)
                    .copied()
                    .unwrap_or((
                        old_live.order.mark_price_ticks,
                        old_live.order.index_price_ticks,
                    ));
                let next_ord = NewOrderInput {
                    side: new_side,
                    qty_lots: new_qty,
                    limit_price_ticks: new_px,
                    mark_price_ticks: cur_mark,
                    index_price_ticks: cur_index,
                    ..old_live.order
                };

                let expected = oracle.evaluate_scope_verdict(
                    &gate,
                    &r_ctx,
                    &next_ord,
                    &host,
                    None,
                    TimestampNs(step + 1),
                    Some(target_oid),
                );
                let actual = gate.resize(
                    &r_ctx,
                    target_oid,
                    &old_shape,
                    &new_shape,
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(step + 1),
                );
                match (expected, actual) {
                    (Ok(()), Ok(hold)) => {
                        oracle.record_resize(hold, &r_ctx, target_oid, &next_ord);
                        resizes_seen += 1;
                    }
                    (Err(e1), Err(e2)) => {
                        assert_eq!(e1, e2, "step={step}: resize reject mismatch");
                        rejections_seen += 1;
                    }
                    (e1, e2) => {
                        panic!("step={step}: resize verdict mismatch: oracle={e1:?}, gate={e2:?}")
                    }
                }
            } else if action < 68 && !oracle.pending.is_empty() {
                // Commit or try_commit (including in-place resize, new OrderId, and occasional duplicate!)
                let idx = rng.gen_range(oracle.pending.len());
                let p_replaces = oracle.pending[idx].replaces_order;
                if let Some(old_id) = p_replaces {
                    if rng.gen_range(5) == 0 {
                        // Commit resize under a new OrderId (triggers release of old_id inside commit)
                        next_oid += 1;
                        oracle.commit(idx, OrderId(next_oid), &mut gate);
                    } else {
                        oracle.commit(idx, old_id, &mut gate);
                    }
                } else if rng.gen_range(8) == 0 && !oracle.live.is_empty() {
                    // Duplicate live OrderId via try_commit vs commit
                    let keys: Vec<OrderId> = oracle.live.keys().copied().collect();
                    let dup_oid = keys[rng.gen_range(keys.len())];
                    if rng.gen_range(2) == 0 {
                        let _ = oracle.try_commit(idx, dup_oid, &mut gate);
                    } else {
                        oracle.commit(idx, dup_oid, &mut gate);
                    }
                } else {
                    next_oid += 1;
                    let oid = OrderId(next_oid);
                    if rng.gen_range(2) == 0 {
                        oracle.try_commit(idx, oid, &mut gate).unwrap();
                    } else {
                        oracle.commit(idx, oid, &mut gate);
                    }
                }
            } else if action < 78 && !oracle.pending.is_empty() {
                // Rollback
                let idx = rng.gen_range(oracle.pending.len());
                oracle.rollback(idx, &mut gate);
            } else if action < 90 && !oracle.live.is_empty() {
                // Partial or full fill (explicitly including live orders with pending_resize!)
                let pending_resize_oids: Vec<OrderId> = oracle
                    .live
                    .iter()
                    .filter_map(|(oid, o)| o.pending_resize.then_some(*oid))
                    .collect();
                let target_oid = if !pending_resize_oids.is_empty() && rng.gen_range(2) == 0 {
                    partial_fills_with_pending_resize += 1;
                    pending_resize_oids[rng.gen_range(pending_resize_oids.len())]
                } else {
                    let keys: Vec<OrderId> = oracle.live.keys().copied().collect();
                    keys[rng.gen_range(keys.len())]
                };
                let rem = oracle.live.get(&target_oid).unwrap().remaining_lots;
                let fill_qty = if rem == 0 {
                    0
                } else if rng.gen_range(3) == 0 {
                    rem
                } else {
                    (rng.gen_range(rem as usize) + 1) as u64
                };
                oracle.on_fill(target_oid, fill_qty, &mut gate);
            } else if action < 97 && !oracle.live.is_empty() {
                // Release (explicitly including live orders with pending_resize!)
                let pending_resize_oids: Vec<OrderId> = oracle
                    .live
                    .iter()
                    .filter_map(|(oid, o)| o.pending_resize.then_some(*oid))
                    .collect();
                let target_oid = if !pending_resize_oids.is_empty() && rng.gen_range(2) == 0 {
                    releases_with_pending_resize += 1;
                    pending_resize_oids[rng.gen_range(pending_resize_oids.len())]
                } else {
                    let keys: Vec<OrderId> = oracle.live.keys().copied().collect();
                    keys[rng.gen_range(keys.len())]
                };
                oracle.release(target_oid, &mut gate);
            } else {
                // Privileged reserve + immediate commit/rollback
                let priv_ord = make_perp(inst, side, 2, 50);
                if let Ok(hold) = gate.evaluate_privileged(
                    &cap,
                    PrivilegedOrigin::LiquidationCloseout,
                    &ctx,
                    &priv_ord,
                    &host,
                    &ZeroFeeModel,
                ) {
                    oracle.record_mark(
                        priv_ord.instrument_id,
                        priv_ord.mark_price_ticks,
                        priv_ord.index_price_ticks,
                    );
                    oracle.record_reserve(hold, &ctx, &priv_ord);
                }
            }
        }

        // Drain all remaining pending holds and live orders cleanly.
        while !oracle.pending.is_empty() {
            oracle.rollback(0, &mut gate);
        }
        let remaining_oids: Vec<OrderId> = oracle.live.keys().copied().collect();
        for oid in remaining_oids {
            oracle.release(oid, &mut gate);
        }
        assert!(rejections_seen > 10, "expected frequent scope rejections");
        assert!(resizes_seen > 10, "expected resizes exercised");
        assert!(
            partial_fills_with_pending_resize > 0,
            "expected partial fills on live orders with unsettled pending resizes"
        );
        assert!(
            releases_with_pending_resize > 0,
            "expected releases on live orders with unsettled pending resizes"
        );
        assert_eq!(gate.scope_orders().open_orders(ScopeKey::Global), 0);
    }
}

trait ScopeKeyExt {
    fn raw_id_or_1(self) -> u64;
}

impl ScopeKeyExt for ScopeKey {
    fn raw_id_or_1(self) -> u64 {
        match self {
            ScopeKey::Global => 0,
            ScopeKey::Venue(v) => v.0,
            ScopeKey::Account(a) => a.0,
            ScopeKey::Strategy(s) => s.0,
            ScopeKey::Underlying(u) => u.0,
            ScopeKey::Instrument(i) => i.0,
        }
    }
}

#[test]
fn partial_fill_of_live_order_with_unsettled_pending_resize_updates_scope_notional() {
    let tiers = LinearTierTable::flat(10, 5, 1).unwrap();
    let (mut gate, _) = AdmissionGate::new(AdmissionGateConfig::default(), tiers).unwrap();
    let ctx = make_ctx(1, 1, 1, 1, 1);
    let mut host = TestHost::with_collateral(10_000_000);
    host.scope_equity
        .insert(ScopeKey::Account(AccountId(1)), 1_000_000);

    gate.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Account(AccountId(1)),
            ScopeLimits {
                aggregates: ScopeAggregateThresholds {
                    max_gross_notional: Some(2_500),
                    ..ScopeAggregateThresholds::default()
                },
                ..ScopeLimits::default()
            },
        )
        .unwrap();

    // Commit 10 lots @ 100 => resting_notional = 1_000.
    let ord10 = make_perp(1, Side::Buy, 10, 100);
    let h1 = gate
        .reserve(
            &ctx,
            &ord10,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    gate.commit(h1, OrderId(1));

    // Pending resize up to 12 lots @ 100 => applied_scope_notional = 1_200 - 1_000 = 200.
    // (1_000 + 1_200 = 2_200 <= 2_500 passes HierarchicalGate::evaluate_compiled)
    let h_res = gate
        .resize(
            &ctx,
            OrderId(1),
            &OrderShape {
                side: Side::Buy,
                qty_lots: 10,
                limit_price_ticks: 100,
                reduce_only: false,
                trigger: false,
            },
            &OrderShape {
                side: Side::Buy,
                qty_lots: 12,
                limit_price_ticks: 100,
                reduce_only: false,
                trigger: false,
            },
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap();

    // Keep an active pending hold of 1_000 so total resting + pending = 1_000 + 200 + 1_000 = 2_200.
    let h_pend2 = gate
        .reserve(
            &ctx,
            &make_perp(1, Side::Buy, 10, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap();

    // Another order of 400 (2_200 + 400 = 2_600 > 2_500) must be rejected; 300 passes.
    assert_eq!(
        gate.reserve(
            &ctx,
            &make_perp(1, Side::Buy, 4, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(3),
        )
        .unwrap_err(),
        RejectReason::GrossNotionalExceeded
    );
    let h_ok = gate
        .reserve(
            &ctx,
            &make_perp(1, Side::Buy, 3, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(3),
        )
        .unwrap();
    gate.rollback(h_ok);

    // Partial fill of 6 lots on OrderId(1) while resize is still pending:
    // remaining_notional drops 1_000 -> 400, so resize extra_not grows 200 -> 800.
    // Total resting + pending notional MUST remain 400 + 800 + 1_000 = 2_200!
    gate.on_fill(OrderId(1), 6, 0, 0);

    assert_eq!(
        gate.reserve(
            &ctx,
            &make_perp(1, Side::Buy, 4, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(4),
        )
        .unwrap_err(),
        RejectReason::GrossNotionalExceeded
    );
    let h_ok2 = gate
        .reserve(
            &ctx,
            &make_perp(1, Side::Buy, 3, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(4),
        )
        .unwrap();
    gate.rollback(h_ok2);

    // Rolling back the resize removes all 800 extra notional, leaving 400 + 1_000 = 1_400 (1_100 headroom).
    gate.rollback(h_res);
    let h_after_rb = gate
        .reserve(
            &ctx,
            &make_perp(1, Side::Buy, 11, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(5),
        )
        .unwrap();
    gate.rollback(h_after_rb);
    gate.rollback(h_pend2);
    gate.release(OrderId(1));
}

#[test]
fn release_and_duplicate_commit_while_resize_hold_pending_match_full_scan() {
    let tiers = LinearTierTable::flat(10, 5, 1).unwrap();
    let (mut gate, _) = AdmissionGate::new(AdmissionGateConfig::default(), tiers).unwrap();
    let ctx = make_ctx(1, 1, 1, 1, 1);
    let mut host = TestHost::with_collateral(10_000_000);
    host.scope_equity
        .insert(ScopeKey::Account(AccountId(1)), 1_000_000);

    gate.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Account(AccountId(1)),
            ScopeLimits {
                aggregates: ScopeAggregateThresholds {
                    max_position_abs: Some(15),
                    max_gross_notional: Some(2_000),
                    ..ScopeAggregateThresholds::default()
                },
                ..ScopeLimits::default()
            },
        )
        .unwrap();

    // Live order 5 lots @ 100 (notional 500), pending resize to 8 lots @ 100 (extra notional 300, delta_buys 3).
    // (5 + 8 = 13 <= 15 and 500 + 800 = 1_300 <= 2_000 pass HierarchicalGate::evaluate_compiled)
    let h1 = gate
        .reserve(
            &ctx,
            &make_perp(1, Side::Buy, 5, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    gate.commit(h1, OrderId(1));

    let h_res = gate
        .resize(
            &ctx,
            OrderId(1),
            &OrderShape {
                side: Side::Buy,
                qty_lots: 5,
                limit_price_ticks: 100,
                reduce_only: false,
                trigger: false,
            },
            &OrderShape {
                side: Side::Buy,
                qty_lots: 8,
                limit_price_ticks: 100,
                reduce_only: false,
                trigger: false,
            },
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap();

    // Release OrderId(1) while h_res is still pending:
    // Full scan sees find_slot(OrderId(1)) == None -> 0 notional from h_res, but still delta_buys = 3!
    gate.release(OrderId(1));

    // Notional capacity is now full 2_000, while position capacity has 3 pending buy lots -> 12 lots allowed, 13 rejected.
    assert_eq!(
        gate.reserve(
            &ctx,
            &make_perp(1, Side::Buy, 13, 50),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(3),
        )
        .unwrap_err(),
        RejectReason::PositionLimitExceeded
    );
    let h_12 = gate
        .reserve(
            &ctx,
            &make_perp(1, Side::Buy, 12, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(3),
        )
        .unwrap();
    gate.rollback(h_12);

    // Commit a new order reusing OrderId(1), then rollback old h_res -> must not panic or corrupt new OrderId(1).
    let h_new = gate
        .reserve(
            &ctx,
            &make_perp(1, Side::Buy, 4, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(4),
        )
        .unwrap();
    gate.commit(h_new, OrderId(1));
    gate.rollback(h_res);

    // Now duplicate-OrderId commit on OrderId(1) while another resize hold is pending on OrderId(1).
    let h_res2 = gate
        .resize(
            &ctx,
            OrderId(1),
            &OrderShape {
                side: Side::Buy,
                qty_lots: 4,
                limit_price_ticks: 100,
                reduce_only: false,
                trigger: false,
            },
            &OrderShape {
                side: Side::Buy,
                qty_lots: 9,
                limit_price_ticks: 100,
                reduce_only: false,
                trigger: false,
            },
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(5),
        )
        .unwrap();
    let h_dup = gate
        .reserve(
            &ctx,
            &make_perp(1, Side::Buy, 1, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(6),
        )
        .unwrap();
    // Duplicate commit releases old OrderId(1) first, clearing h_res2's applied notional.
    gate.commit(h_dup, OrderId(1));
    gate.rollback(h_res2);

    // OrderId(1) is now the duplicate commit of 1 lot @ 100, leaving 14 lots / 1_900 notional headroom.
    let h_14 = gate
        .reserve(
            &ctx,
            &make_perp(1, Side::Buy, 14, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(7),
        )
        .unwrap();
    gate.rollback(h_14);
    gate.release(OrderId(1));
}

#[test]
fn all_five_scope_aggregate_thresholds_enforced_with_pending_holds() {
    let tiers = LinearTierTable::flat(10, 5, 1).unwrap();
    let ctx = make_ctx(1, 1, 1, 1, 1);

    // 1. max_open_orders
    {
        let (mut gate, _) =
            AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
        let host = TestHost::with_collateral(10_000_000);
        gate.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Account(AccountId(1)),
                ScopeLimits {
                    aggregates: ScopeAggregateThresholds {
                        max_open_orders: Some(2),
                        ..ScopeAggregateThresholds::default()
                    },
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
        let h1 = gate
            .reserve(
                &ctx,
                &make_perp(1, Side::Buy, 1, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();
        let h2 = gate
            .reserve(
                &ctx,
                &make_perp(1, Side::Buy, 1, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();
        assert_eq!(
            gate.reserve(
                &ctx,
                &make_perp(1, Side::Buy, 1, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1)
            )
            .unwrap_err(),
            RejectReason::MaxOpenOrdersExceeded
        );
        gate.rollback(h2);
        gate.rollback(h1);
    }

    // 2. max_position_abs
    {
        let (mut gate, _) =
            AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
        let host = TestHost::with_collateral(10_000_000);
        gate.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Strategy(StrategyId(1)),
                ScopeLimits {
                    aggregates: ScopeAggregateThresholds {
                        max_position_abs: Some(10),
                        ..ScopeAggregateThresholds::default()
                    },
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
        let h1 = gate
            .reserve(
                &ctx,
                &make_perp(1, Side::Buy, 7, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();
        assert_eq!(
            gate.reserve(
                &ctx,
                &make_perp(1, Side::Buy, 4, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1)
            )
            .unwrap_err(),
            RejectReason::PositionLimitExceeded
        );
        gate.rollback(h1);
    }

    // 3. max_gross_notional
    {
        let (mut gate, _) =
            AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
        let host = TestHost::with_collateral(10_000_000);
        gate.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Venue(VenueId(1)),
                ScopeLimits {
                    aggregates: ScopeAggregateThresholds {
                        max_gross_notional: Some(1_000),
                        ..ScopeAggregateThresholds::default()
                    },
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
        let h1 = gate
            .reserve(
                &ctx,
                &make_perp(1, Side::Buy, 6, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();
        assert_eq!(
            gate.reserve(
                &ctx,
                &make_perp(1, Side::Sell, 5, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1)
            )
            .unwrap_err(),
            RejectReason::GrossNotionalExceeded
        );
        gate.rollback(h1);
    }

    // 4. max_net_notional
    {
        let (mut gate, _) =
            AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
        let host = TestHost::with_collateral(10_000_000);
        gate.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Underlying(UnderlyingId(1)),
                ScopeLimits {
                    aggregates: ScopeAggregateThresholds {
                        max_net_notional: Some(900),
                        ..ScopeAggregateThresholds::default()
                    },
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
        let h1 = gate
            .reserve(
                &ctx,
                &make_perp(1, Side::Sell, 5, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();
        assert_eq!(
            gate.reserve(
                &ctx,
                &make_perp(1, Side::Sell, 5, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1)
            )
            .unwrap_err(),
            RejectReason::NetNotionalExceeded
        );
        gate.rollback(h1);
    }

    // 5. max_leverage_bps
    {
        let (mut gate, _) = AdmissionGate::new(AdmissionGateConfig::default(), tiers).unwrap();
        let mut host = TestHost::with_collateral(10_000_000);
        host.scope_equity
            .insert(ScopeKey::Instrument(InstrumentId(1)), 500);
        gate.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Instrument(InstrumentId(1)),
                ScopeLimits {
                    aggregates: ScopeAggregateThresholds {
                        max_leverage_bps: Some(20_000), // 2.0x => max gross 1_000
                        ..ScopeAggregateThresholds::default()
                    },
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
        let h1 = gate
            .reserve(
                &ctx,
                &make_perp(1, Side::Buy, 6, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();
        assert_eq!(
            gate.reserve(
                &ctx,
                &make_perp(1, Side::Buy, 5, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1)
            )
            .unwrap_err(),
            RejectReason::LeverageExceeded
        );
        gate.rollback(h1);
    }
}

#[test]
fn complexity_and_isolation_independent_of_unrelated_pending_and_freed_slab() {
    let tiers = LinearTierTable::flat(10, 5, 1).unwrap();
    let ctx = make_ctx(1, 1, 1, 1, 1);
    let ord = make_perp(1, Side::Buy, 5, 100);
    let mut host = TestHost::with_collateral(1_000_000_000_000);
    host.scope_equity
        .insert(ScopeKey::Global, 1_000_000_000_000);
    host.scope_equity
        .insert(ScopeKey::Account(AccountId(1)), 1_000_000_000_000);

    let setup_gate = |unrelated_pending: usize, freed_slab: usize| {
        let (mut gate, _) = AdmissionGate::new(
            AdmissionGateConfig {
                initial_order_capacity: 6_144,
                ..AdmissionGateConfig::default()
            },
            tiers.clone(),
        )
        .unwrap();
        gate.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Global,
                ScopeLimits {
                    aggregates: ScopeAggregateThresholds {
                        max_open_orders: Some(1_000_000),
                        max_position_abs: Some(1_000_000_000),
                        max_gross_notional: Some(10_u128.pow(15)),
                        max_net_notional: Some(10_u128.pow(15)),
                        max_leverage_bps: Some(100_000),
                        open_order_limit: None,
                    },
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
        gate.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Account(AccountId(1)),
                ScopeLimits {
                    aggregates: ScopeAggregateThresholds {
                        max_open_orders: Some(100_000),
                        max_position_abs: Some(1_000_000),
                        max_gross_notional: Some(10_u128.pow(12)),
                        max_net_notional: Some(10_u128.pow(12)),
                        max_leverage_bps: Some(50_000),
                        open_order_limit: None,
                    },
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
        gate.pre_register(AccountId(1), &ctx.scope_chain());
        let h_rel = gate
            .reserve(
                &ctx,
                &ord,
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();
        let mut kept = vec![h_rel];
        let mut freed = Vec::with_capacity(freed_slab);
        for i in 0..(unrelated_pending + freed_slab) {
            let acct = AccountId(100 + ((i as u64) % 1_000));
            let c_u = make_ctx(1, acct.0, 1, 1, 1);
            gate.pre_register(acct, &c_u.scope_chain());
            let h = gate
                .reserve(
                    &c_u,
                    &ord,
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(1),
                )
                .unwrap();
            if i < unrelated_pending {
                kept.push(h);
            } else {
                freed.push(h);
            }
        }
        for h in freed {
            gate.rollback(h);
        }
        (gate, kept)
    };

    let (mut gate_base, kept_base) = setup_gate(0, 0);
    let (mut gate_heavy, kept_heavy) = setup_gate(2_000, 4_096);

    // Warm up
    for _ in 0..50 {
        let h = gate_base
            .reserve(
                &ctx,
                &ord,
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(2),
            )
            .unwrap();
        gate_base.rollback(h);
        let h2 = gate_heavy
            .reserve(
                &ctx,
                &ord,
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(2),
            )
            .unwrap();
        gate_heavy.rollback(h2);
    }

    let iters = 1_000;
    let t0 = Instant::now();
    for _ in 0..iters {
        let h = gate_base
            .reserve(
                &ctx,
                &ord,
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(2),
            )
            .unwrap();
        gate_base.rollback(h);
    }
    let dt_base = t0.elapsed();

    let t1 = Instant::now();
    for _ in 0..iters {
        let h = gate_heavy
            .reserve(
                &ctx,
                &ord,
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(2),
            )
            .unwrap();
        gate_heavy.rollback(h);
    }
    let dt_heavy = t1.elapsed();

    for h in kept_base {
        gate_base.rollback(h);
    }
    for h in kept_heavy {
        gate_heavy.rollback(h);
    }

    // With O(1) indexed pending scope holds, 2,000 unrelated pending holds + 4,096 freed slab
    // slots must stay close to baseline (an O(N) scan of 6,096 slots x 2 scopes is > 50x slower).
    let ratio = dt_heavy.as_secs_f64() / dt_base.as_secs_f64().max(1e-9);
    assert!(
        ratio < 8.0,
        "scoped reserve scaled with unrelated pending holds/freed slab: base={dt_base:?}, heavy={dt_heavy:?}, ratio={ratio:.2}"
    );
}

fn run_indexed_pending_scope_ledger_case(
    seed: u64,
    sparse_mode: bool,
) -> Result<(), proptest::test_runner::TestCaseError> {
    let tiers = LinearTierTable::flat(10, 5, 1).unwrap();
    let (mut gate, _) = AdmissionGate::new(AdmissionGateConfig::default(), tiers).unwrap();
    let mut host = TestHost::with_collateral(10_000_000_000);
    let accounts = if sparse_mode {
        [1_u64, 5_010]
    } else {
        [1_u64, 2]
    };
    let strategies = if sparse_mode {
        [1_u64, 6_010]
    } else {
        [1_u64, 2]
    };
    let venues = if sparse_mode {
        [1_u64, 7_010]
    } else {
        [1_u64, 2]
    };
    let underlyings = [1_u64];
    let instruments = if sparse_mode {
        [1_u64, 9_010]
    } else {
        [1_u64, 2]
    };
    configure_tight_scopes(
        &mut gate,
        &mut host,
        &accounts,
        &strategies,
        &venues,
        &underlyings,
        &instruments,
    );
    gate.register_scope(ScopeKey::Global);
    gate.register_scope_instrument(
        ScopeKey::Account(AccountId(accounts[0])),
        InstrumentId(instruments[0]),
    );
    gate.register_scope_chain(
        &make_ctx(
            venues[0],
            accounts[1],
            strategies[0],
            underlyings[0],
            instruments[0],
        )
        .scope_chain(),
        InstrumentId(instruments[0]),
    );

    let mut rng = Rng64(seed | 1);
    let mut oracle = FullScanOracle::new();
    let mut next_oid = 1_u64;

    let drain_pending = |oracle: &mut FullScanOracle, gate: &mut AdmissionGate| {
        while !oracle.pending.is_empty() {
            oracle.rollback(0, gate);
        }
    };

    for step in 0..120_u64 {
        let a = accounts[rng.gen_range(accounts.len())];
        let s = strategies[rng.gen_range(strategies.len())];
        let v = venues[rng.gen_range(venues.len())];
        let inst = instruments[rng.gen_range(instruments.len())];
        let ctx = make_ctx(v, a, s, 1, inst);
        let side = if rng.gen_range(2) == 0 {
            Side::Buy
        } else {
            Side::Sell
        };
        let qty = (rng.gen_range(12) + 1) as u64;
        let px = ((rng.gen_range(4) + 1) * 50) as u128;
        let ord = make_perp(inst, side, qty, px);

        match rng.gen_range(6) {
            0 | 1 => {
                let expected = oracle.evaluate_scope_verdict(
                    &gate,
                    &ctx,
                    &ord,
                    &host,
                    None,
                    TimestampNs(step + 1),
                    None,
                );
                let actual = gate.reserve(
                    &ctx,
                    &ord,
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(step + 1),
                );
                oracle.record_mark(
                    ord.instrument_id,
                    ord.mark_price_ticks,
                    ord.index_price_ticks,
                );
                match (expected, actual) {
                    (Ok(()), Ok(hold)) => oracle.record_reserve(hold, &ctx, &ord),
                    (Err(e1), Err(e2)) => {
                        if e1 != e2 {
                            drain_pending(&mut oracle, &mut gate);
                            prop_assert_eq!(e1, e2);
                        }
                    }
                    (e1, e2) => {
                        let actual_err = e2.as_ref().err().copied();
                        if let Ok(hold) = e2 {
                            gate.rollback(hold);
                        }
                        drain_pending(&mut oracle, &mut gate);
                        prop_assert!(
                            false,
                            "reserve mismatch (seed={seed}, sparse={sparse_mode}, step={step}): {e1:?} vs {actual_err:?}"
                        );
                    }
                }
            }
            2 if !oracle.live.is_empty() => {
                let keys: Vec<OrderId> = oracle.live.keys().copied().collect();
                let oid = keys[rng.gen_range(keys.len())];
                let old_live = oracle.live.get(&oid).unwrap().clone();
                if old_live.pending_resize {
                    continue;
                }
                let r_ctx = make_ctx(
                    old_live.scope_chain[1].raw_id_or_1(),
                    old_live.account.0,
                    old_live.scope_chain[3].raw_id_or_1(),
                    1,
                    old_live.order.instrument_id.0,
                );
                let (cm, ci) = oracle
                    .marks
                    .get(&old_live.order.instrument_id)
                    .copied()
                    .unwrap_or((
                        old_live.order.mark_price_ticks,
                        old_live.order.index_price_ticks,
                    ));
                let next_ord = NewOrderInput {
                    side,
                    qty_lots: qty,
                    limit_price_ticks: px,
                    mark_price_ticks: cm,
                    index_price_ticks: ci,
                    ..old_live.order
                };
                let expected = oracle.evaluate_scope_verdict(
                    &gate,
                    &r_ctx,
                    &next_ord,
                    &host,
                    None,
                    TimestampNs(step + 1),
                    Some(oid),
                );
                let actual = gate.resize(
                    &r_ctx,
                    oid,
                    &OrderShape {
                        side: old_live.order.side,
                        qty_lots: old_live.remaining_lots,
                        limit_price_ticks: old_live.order.limit_price_ticks,
                        reduce_only: false,
                        trigger: false,
                    },
                    &OrderShape {
                        side,
                        qty_lots: qty,
                        limit_price_ticks: px,
                        reduce_only: false,
                        trigger: false,
                    },
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(step + 1),
                );
                match (expected, actual) {
                    (Ok(()), Ok(hold)) => oracle.record_resize(hold, &r_ctx, oid, &next_ord),
                    (Err(e1), Err(e2)) => {
                        if e1 != e2 {
                            drain_pending(&mut oracle, &mut gate);
                            prop_assert_eq!(e1, e2);
                        }
                    }
                    (e1, e2) => {
                        let actual_err = e2.as_ref().err().copied();
                        if let Ok(hold) = e2 {
                            gate.rollback(hold);
                        }
                        drain_pending(&mut oracle, &mut gate);
                        prop_assert!(
                            false,
                            "resize mismatch (seed={seed}, sparse={sparse_mode}, step={step}): {e1:?} vs {actual_err:?}"
                        );
                    }
                }
            }
            3 if !oracle.pending.is_empty() => {
                let idx = rng.gen_range(oracle.pending.len());
                if let Some(old_id) = oracle.pending[idx].replaces_order {
                    oracle.commit(idx, old_id, &mut gate);
                } else {
                    next_oid += 1;
                    let _ = oracle.try_commit(idx, OrderId(next_oid), &mut gate);
                }
            }
            4 if !oracle.pending.is_empty() => {
                let idx = rng.gen_range(oracle.pending.len());
                oracle.rollback(idx, &mut gate);
            }
            _ if !oracle.live.is_empty() => {
                let keys: Vec<OrderId> = oracle.live.keys().copied().collect();
                let oid = keys[rng.gen_range(keys.len())];
                let rem = oracle.live.get(&oid).unwrap().remaining_lots;
                if rem > 0 && rng.gen_range(2) == 0 {
                    let fill = (rng.gen_range(rem as usize) + 1) as u64;
                    oracle.on_fill(oid, fill, &mut gate);
                } else {
                    oracle.release(oid, &mut gate);
                }
            }
            _ => {}
        }
    }

    drain_pending(&mut oracle, &mut gate);
    let rem_oids: Vec<OrderId> = oracle.live.keys().copied().collect();
    for oid in rem_oids {
        oracle.release(oid, &mut gate);
    }
    prop_assert_eq!(gate.scope_orders().open_orders(ScopeKey::Global), 0);
    Ok(())
}

#[test]
fn regression_pending_resize_on_fill_oracle_seeds() {
    for seed in [
        14_798_727_575_170_344_606_u64,
        11_195_237_879_678_078_634_u64,
    ] {
        for sparse_mode in [false, true] {
            run_indexed_pending_scope_ledger_case(seed, sparse_mode).unwrap();
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]
    #[test]
    fn prop_indexed_pending_scope_ledger_matches_full_scan_oracle(
        seed in any::<u64>(),
        sparse_mode in any::<bool>(),
    ) {
        run_indexed_pending_scope_ledger_case(seed, sparse_mode)?;
    }
}
