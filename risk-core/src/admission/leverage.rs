//! Leverage chosen per `(account, instrument)` in the admission gate.

use super::gate::AdmissionGate;
use crate::incremental::{InstrumentLeverage, Leverage};
use crate::traits::{AccountExposureView, FeeModel, MarginOracle, MarginQuery, MarginResult};
use crate::types::{
    AccountId, InstrumentId, InstrumentKind, NewOrderInput, PositionEntry, RejectReason, Side,
};

/// Chosen leverages by account slot, that is, by `(account, pool)`. Slots are never reused.
#[derive(Debug, Clone, Default)]
pub(super) struct LeverageBook {
    by_slot: Vec<Vec<InstrumentLeverage>>,
}

impl LeverageBook {
    /// Entries of one account, sorted by instrument.
    #[inline]
    pub(super) fn of_account(&self, acct_slot: usize) -> &[InstrumentLeverage] {
        self.by_slot.get(acct_slot).map_or(&[], Vec::as_slice)
    }

    #[inline]
    pub(super) fn get(&self, acct_slot: usize, instrument: InstrumentId) -> Option<Leverage> {
        InstrumentLeverage::find(self.of_account(acct_slot), instrument)
    }

    pub(super) fn store(
        &mut self,
        acct_slot: usize,
        instrument: InstrumentId,
        leverage: Option<Leverage>,
    ) {
        if acct_slot >= self.by_slot.len() {
            if leverage.is_none() {
                return;
            }
            self.by_slot.resize_with(acct_slot + 1, Vec::new);
        }
        InstrumentLeverage::store(&mut self.by_slot[acct_slot], instrument, leverage);
    }

    /// Removes and returns the entry, without touching any line.
    pub(super) fn take(&mut self, acct_slot: usize, instrument: InstrumentId) -> Option<Leverage> {
        let chosen = self.get(acct_slot, instrument)?;
        self.store(acct_slot, instrument, None);
        Some(chosen)
    }
}

impl AdmissionGate {
    /// Maximum leverage of the tier that the larger of `q + buys` and `q - sells` falls in.
    /// `None` lots stand for an overflowed sum.
    fn max_leverage_of_worst_side(
        &self,
        acct_slot: usize,
        q: i128,
        buys: Option<u64>,
        sells: Option<u64>,
        (mark_ticks, lot_size): (u128, u128),
        (contract_num, contract_den): (u128, u128),
    ) -> Result<Leverage, RejectReason> {
        let (Some(buys), Some(sells)) = (buys, sells) else {
            return Err(RejectReason::ArithmeticOverflow);
        };
        let long = (q + i128::from(buys)).unsigned_abs();
        let short = (q - i128::from(sells)).unsigned_abs();
        let worst =
            i128::try_from(long.max(short)).map_err(|_| RejectReason::ArithmeticOverflow)?;
        self.pools
            .tiers(self.accounts[acct_slot].pool_idx)
            .max_leverage_for_lots(worst, mark_ticks, lot_size, contract_num, contract_den)
            .map_err(|_| RejectReason::ArithmeticOverflow)
    }

    /// Leverage that `account` chose for `instrument`, or `None` when the tier table applies.
    #[must_use]
    pub fn leverage(&self, account: AccountId, instrument: InstrumentId) -> Option<Leverage> {
        let pool_idx = self.pools.effective(instrument);
        self.leverages
            .get(self.bucket_slot(account, instrument, pool_idx)?, instrument)
    }

    /// Carries the chosen leverages of `instrument` from one pool to another, for every account.
    ///
    /// A leverage above the maximum of the tiers of the new pool is kept: orders that add
    /// exposure are rejected until the account lowers it.
    pub(super) fn move_leverages(
        &mut self,
        instrument: InstrumentId,
        from_pool: usize,
        to_pool: usize,
    ) {
        for slot in 0..self.accounts.len() {
            // The leverage of an isolated position stays in its bucket.
            if self.accounts[slot].pool_idx != from_pool
                || self.accounts[slot].isolated_instrument.is_some()
            {
                continue;
            }
            if let Some(chosen) = self.leverages.take(slot, instrument) {
                let account = self.accounts[slot].account;
                let target = self.get_or_create_account_slot(account, to_pool);
                self.leverages.store(target, instrument, Some(chosen));
            }
        }
    }

    /// Every chosen leverage, to save the state of the gate.
    ///
    /// Restore the entries with [`Self::restore_leverage`].
    pub fn leverages(&self) -> impl Iterator<Item = (AccountId, InstrumentLeverage)> + '_ {
        self.accounts.iter().enumerate().flat_map(|(slot, acct)| {
            self.leverages
                .of_account(slot)
                .iter()
                .map(|entry| (acct.account, *entry))
        })
    }

    /// Sets a leverage without checking the collateral nor the maximum of the tier.
    ///
    /// Use it only to restore saved state or to replay a change that [`Self::set_leverage`]
    /// already accepted.
    pub fn restore_leverage(
        &mut self,
        account: AccountId,
        instrument: InstrumentId,
        leverage: Option<Leverage>,
    ) {
        let pool_idx = self.pools.effective(instrument);
        let acct_slot = self.get_or_create_bucket_slot(account, instrument, pool_idx);
        self.apply_leverage(acct_slot, instrument, leverage);
    }

    /// Chooses the leverage of `account` on `instrument`, or returns it to the tier table with
    /// `None`.
    ///
    /// The initial margin of the position, the resting orders, the pending holds and every later
    /// candidate becomes `notional / leverage`. The maintenance margin does not change.
    ///
    /// A change that raises the requirement needs enough free collateral for the whole collateral
    /// pool of the instrument, resting orders and pending holds included. A change that lowers it
    /// is accepted even if the pool is below its requirement. Tiers, positions and collateral are
    /// those of that pool; other pools of the account are neither read nor changed. The leverage
    /// follows the instrument when it moves to another pool.
    ///
    /// For an isolated position, its own balance has to cover the new requirement of the
    /// position, and the free collateral of the pool that of its orders.
    ///
    /// # Errors
    /// Returns:
    /// - [`RejectReason::LeverageAboveMaximum`] if `leverage` exceeds the maximum of the first
    ///   tier, or the maximum of the tier of the current exposure. A leverage lower than the
    ///   present one is accepted even if it is still above the maximum of a tier that the mark
    ///   reached later.
    /// - [`RejectReason::InsufficientCollateral`] if the free collateral does not cover the new
    ///   requirement, or [`RejectReason::IsolatedMarginInsufficient`] if the balance of an
    ///   isolated position does not.
    /// - [`RejectReason::InstrumentPoolUnassigned`] if pools are in use and the instrument has
    ///   none, or [`RejectReason::CollateralPoolMismatch`] if the host view mixes pools.
    /// - [`RejectReason::InvalidState`] or [`RejectReason::ArithmeticOverflow`] if the host view
    ///   fails or a figure does not fit.
    ///
    /// The chosen leverage and every requirement stay as they were after an error.
    pub fn set_leverage(
        &mut self,
        account: AccountId,
        instrument: InstrumentId,
        leverage: Option<Leverage>,
        account_exposure: &dyn AccountExposureView,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
    ) -> Result<(), RejectReason> {
        let previous = self.leverage(account, instrument);
        if previous == leverage {
            return Ok(());
        }
        let pool_idx = self.pools.resolve(instrument)?;
        let pool = self.pools.entries[pool_idx].pool.id;
        let highest = self.pools.tiers(pool_idx).highest_max_leverage();
        if leverage.is_some_and(|chosen| chosen > highest) {
            return Err(RejectReason::LeverageAboveMaximum);
        }
        let isolated_slot = self.isolated_slot(account, instrument);
        let host;
        let (positions, collateral, pool_free) = if let Some(slot) = isolated_slot {
            host = Self::isolated_figures(account_exposure, account, instrument)?;
            let pool_free =
                self.pool_free_for_isolated(slot, account_exposure, fee_model, oracle)?;
            (
                host.position.as_slice(),
                host.collateral_quanta,
                Some(pool_free),
            )
        } else {
            let positions = account_exposure
                .pool_open_positions(account, pool)
                .map_err(|_| RejectReason::InvalidState)?;
            self.check_positions_pool(account, positions, pool_idx)?;
            let reserved = self.isolated_order_reserves(
                account,
                pool_idx,
                None,
                account_exposure,
                fee_model,
                oracle,
            )?;
            let collateral = account_exposure
                .pool_collateral_quanta(account, pool)
                .map_err(|_| RejectReason::InvalidState)?
                .checked_sub(reserved)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            (positions, collateral, None)
        };

        let acct_slot = self.get_or_create_bucket_slot(account, instrument, pool_idx);
        if let Some((mark, index, seq)) = self.leverage_mark(acct_slot, positions, instrument) {
            // The lines follow the host positions from here on, as in any reserve.
            self.accounts[acct_slot].last_positions_version = None;
            let line_slot = self.get_line_slot_for_acct(acct_slot, instrument);
            self.sync_account_lines(
                acct_slot, account, positions, instrument, line_slot, mark, index, seq, fee_model,
            )?;
            self.check_leverage_change(
                acct_slot, instrument, previous, leverage, positions, collateral, pool_free, mark,
                index, seq, fee_model, oracle,
            )?;
        }
        self.apply_leverage(acct_slot, instrument, leverage);
        Ok(())
    }

    /// Mark to value `instrument` at, or `None` when the account has no exposure on it.
    fn leverage_mark(
        &mut self,
        acct_slot: usize,
        positions: &[PositionEntry],
        instrument: InstrumentId,
    ) -> Option<(u128, u128, u64)> {
        let line = self
            .get_line_slot_for_acct(acct_slot, instrument)
            .map(|slot| self.acct_lines[slot])
            .filter(Self::is_line_non_empty);
        if let Some(pos) = positions
            .iter()
            .rfind(|pos| pos.instrument_id == instrument && pos.kind != InstrumentKind::Spot)
        {
            let host_moved = line.is_none_or(|l| {
                l.last_host_pos_mark != pos.mark_price_ticks
                    || l.last_host_pos_index != pos.index_price_ticks
            });
            if host_moved {
                let (mark, index) = (pos.mark_price_ticks, pos.index_price_ticks);
                return Some((mark, index, self.record_mark(instrument, mark, index)));
            }
        }
        let line = line.filter(|l| l.kind != InstrumentKind::Spot)?;
        match self.get_mark_copy(instrument) {
            Some(entry) if entry.set && entry.seq >= line.last_mark_seq => {
                Some((entry.mark_price_ticks, entry.index_price_ticks, entry.seq))
            }
            _ => Some((
                line.mark_price_ticks,
                line.index_price_ticks,
                line.last_mark_seq,
            )),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn check_leverage_change(
        &mut self,
        acct_slot: usize,
        instrument: InstrumentId,
        previous: Option<Leverage>,
        leverage: Option<Leverage>,
        positions: &[PositionEntry],
        collateral: i128,
        pool_free: Option<i128>,
        mark: u128,
        index: u128,
        seq: u64,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
    ) -> Result<(), RejectReason> {
        let Some(line_slot) = self.get_line_slot_for_acct(acct_slot, instrument) else {
            return Ok(());
        };
        if !Self::is_line_non_empty(&self.acct_lines[line_slot]) {
            return Ok(());
        }
        // Resting orders without a position are not visited by the position sweep.
        {
            let l = &self.acct_lines[line_slot];
            if l.mark_dirty
                || l.mark_price_ticks != mark
                || l.index_price_ticks != index
                || l.last_mark_seq != seq
            {
                self.refresh_line_orders_for_mark(
                    acct_slot, line_slot, mark, index, seq, fee_model,
                )?;
                self.update_line_cached_req(acct_slot, line_slot);
            }
        }
        let line = self.acct_lines[line_slot];
        if let Some(chosen) = leverage
            && previous.is_none_or(|old| chosen > old)
        {
            let max = self.max_leverage_of_worst_side(
                acct_slot,
                i128::from(line.pos_lots),
                line.resting_buys.checked_add(line.pending_buys),
                line.resting_sells.checked_add(line.pending_sells),
                (line.mark_price_ticks, line.lot_size),
                (line.contract_num, line.contract_den),
            )?;
            if chosen > max {
                return Err(RejectReason::LeverageAboveMaximum);
            }
        }

        let acct = &self.accounts[acct_slot];
        let free = acct
            .spot_res_cash
            .checked_add(acct.pending_spot_res_cash)
            .and_then(|reserved| collateral.checked_sub(reserved))
            .ok_or(RejectReason::ArithmeticOverflow)?;
        let (before, after) = match oracle {
            None => {
                let before = self.ensure_account_total_valid(acct_slot)?;
                let line = self.acct_lines[line_slot];
                let mut changed = line;
                changed.leverage = leverage;
                changed.pos_only_req_valid = false;
                let after = before
                    .checked_sub(self.compute_stored_line_req(&line)?)
                    .and_then(|rest| rest.checked_add(self.compute_stored_line_req(&changed).ok()?))
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                let margin = |required_with_orders, leverage| {
                    // Only an isolated position needs its own margin apart.
                    let initial_margin_positions_only = if pool_free.is_some() {
                        self.line_position_margin(&line, leverage)?
                    } else {
                        0
                    };
                    Ok(MarginResult {
                        initial_margin_positions_only,
                        maintenance_margin: 0,
                        required_with_orders,
                    })
                };
                (margin(before, previous)?, margin(after, leverage)?)
            }
            Some(oracle) => {
                self.collect_resting_with_oracle(
                    acct_slot, positions, instrument, mark, index, seq, None, fee_model,
                )?;
                let before = self.oracle_requirement(acct_slot, positions, collateral, oracle)?;
                self.leverages.store(acct_slot, instrument, leverage);
                let after = self.oracle_requirement(acct_slot, positions, collateral, oracle);
                self.leverages.store(acct_slot, instrument, previous);
                (before, after?)
            }
        };
        let lines_follow = oracle.is_some().then_some(positions);
        let before = self.with_funding_reserve(acct_slot, lines_follow, before)?;
        let after = self.with_funding_reserve(acct_slot, lines_follow, after)?;
        if let Some(pool_free) = pool_free {
            if after.required_with_orders > before.required_with_orders
                || after.initial_margin_positions_only > before.initial_margin_positions_only
            {
                let lots = positions.first().map_or(0, |p| p.position_lots);
                self.check_isolated_requirement(
                    acct_slot,
                    instrument,
                    (collateral, pool_free),
                    lots,
                    &after,
                )?;
            }
            return Ok(());
        }
        if after.required_with_orders > before.required_with_orders
            && free < after.required_with_orders
        {
            return Err(RejectReason::InsufficientCollateral);
        }
        Ok(())
    }

    fn oracle_requirement(
        &self,
        acct_slot: usize,
        positions: &[PositionEntry],
        collateral_quanta: i128,
        oracle: &dyn MarginOracle,
    ) -> Result<MarginResult, RejectReason> {
        oracle
            .evaluate_margin(&MarginQuery {
                account: self.accounts[acct_slot].account,
                collateral_quanta,
                fee_treatment: self.config.fee_treatment,
                positions,
                resting_orders: &self.resting_scratch,
                candidate: None,
                leverages: self.leverages.of_account(acct_slot),
                pool: self.pools.entries[self.accounts[acct_slot].pool_idx].pool,
            })
            .map_err(|_| RejectReason::InvalidState)
    }

    fn apply_leverage(
        &mut self,
        acct_slot: usize,
        instrument: InstrumentId,
        leverage: Option<Leverage>,
    ) {
        self.leverages.store(acct_slot, instrument, leverage);
        if let Some(line_slot) = self.get_line_slot_for_acct(acct_slot, instrument) {
            let line = &mut self.acct_lines[line_slot];
            line.leverage = leverage;
            line.pos_only_req_valid = false;
            if Self::is_line_non_empty(&self.acct_lines[line_slot]) {
                self.update_line_cached_req(acct_slot, line_slot);
            }
        }
    }

    /// Rejects an order that adds exposure while the chosen leverage exceeds the maximum of the
    /// tier of the resulting notional. The leverage is never clamped.
    ///
    /// The resulting position is the worst one on the side of the order: the position plus every
    /// resting and pending order of that side. A replacement that only shrinks an order of the
    /// same side does not add exposure.
    #[inline]
    pub(super) fn check_max_leverage(
        &self,
        acct_slot: usize,
        order: &NewOrderInput,
        position_lots: i64,
        side_buys: u64,
        side_sells: u64,
        replaced_slot: Option<usize>,
    ) -> Result<(), RejectReason> {
        let Some(chosen) = self.leverages.get(acct_slot, order.instrument_id) else {
            return Ok(());
        };
        if order.kind == InstrumentKind::Spot {
            return Ok(());
        }
        if let Some(old) = replaced_slot.map(|slot| &self.live_orders[slot])
            && old.order.instrument_id == order.instrument_id
            && old.order.side == order.side
            && order.qty_lots <= old.remaining_lots
        {
            return Ok(());
        }
        let resulting = match order.side {
            Side::Buy => side_buys
                .checked_add(order.qty_lots)
                .map(|buys| i128::from(position_lots) + i128::from(buys)),
            Side::Sell => side_sells
                .checked_add(order.qty_lots)
                .map(|sells| i128::from(position_lots) - i128::from(sells)),
        }
        .ok_or(RejectReason::ArithmeticOverflow)?;
        let max = self
            .pools
            .tiers(self.accounts[acct_slot].pool_idx)
            .max_leverage_for_lots(
                resulting,
                order.mark_price_ticks,
                order.lot_size,
                order.contract_num,
                order.contract_den,
            )
            .map_err(|_| RejectReason::ArithmeticOverflow)?;
        if chosen > max {
            return Err(RejectReason::LeverageAboveMaximum);
        }
        Ok(())
    }
}
