//! Isolated positions of [`AdmissionGate`]: one more bucket per `(account, instrument)`.
//!
//! An isolated bucket has its own slot in `accounts`, so orders, holds, lines and leverage follow
//! it like any pool. The host owns its balance. The gate never stores what the orders of the
//! bucket will take from the pool: it derives that amount from the orders each time, so a fill, a
//! cancel, a resize or a rollback cannot leave a residue.

use super::config::{AccountAdmissionState, AcctLineState, ceil_scale_i128};
use super::gate::AdmissionGate;
use super::slot_table::SlotHashTable;
use crate::incremental::{Leverage, per_lot_mark_delta_and_principal};
use crate::traits::{AccountExposureView, FeeModel, MarginOracle, MarginQuery, MarginResult};
use crate::types::{
    AccountId, InstrumentId, InstrumentKind, IsolatedFill, IsolatedMargin, IsolatedSettlement,
    MarginBucket, MarginMode, NewOrderInput, PoolId, PositionEntry, RejectReason, RiskError, Side,
};

/// Slots of isolated buckets. A slot is kept, idle, when its instrument returns to cross margin.
#[derive(Debug, Clone)]
pub(super) struct IsolatedBook {
    by_instrument: SlotHashTable<(u64, u64)>,
    /// First bucket of each account; the rest follow `next_isolated`.
    heads: SlotHashTable<u64>,
}

impl Default for IsolatedBook {
    fn default() -> Self {
        Self {
            by_instrument: SlotHashTable::with_capacity(0),
            heads: SlotHashTable::with_capacity(0),
        }
    }
}

/// What backs a candidate that adds exposure to an isolated position.
#[derive(Debug, Clone, Copy)]
pub(super) struct IsolatedFunding {
    /// Collateral of the pool left for the orders of this bucket.
    pub(super) pool_free: i128,
    balance: i128,
    may_flip: bool,
    /// Equity of the pool less the margin reserved for its other isolated instruments.
    pool_equity: i128,
}

impl IsolatedFunding {
    /// Adds to `available` the margin that the position already holds.
    ///
    /// Nothing is added when an order may flip the position: the new side needs its whole margin.
    pub(super) fn with_position_margin(
        &self,
        available: i128,
        position_im: i128,
    ) -> Result<i128, RejectReason> {
        if self.balance < position_im {
            return Err(RejectReason::IsolatedMarginInsufficient);
        }
        if self.may_flip {
            return Ok(available);
        }
        available
            .checked_add(position_im)
            .ok_or(RejectReason::ArithmeticOverflow)
    }

    /// Equity left in the pool when the orders of this bucket, which need `required` in total,
    /// and the separate `fee` of the candidate take their part.
    pub(super) fn pool_equity_after(
        &self,
        required: i128,
        position_im: i128,
        fee: i128,
    ) -> Result<i128, RejectReason> {
        let held = if self.may_flip { 0 } else { position_im };
        let taken = sub(required, held)?.max(0);
        sub(sub(self.pool_equity, taken)?, fee)
    }
}

/// Margin of one bucket next to the collateral that backs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BucketMargin {
    /// The bucket.
    pub bucket: MarginBucket,
    /// Pool of the bucket: it gives the asset and the quantum of every amount.
    pub pool: PoolId,
    /// Collateral reported by the host for this bucket.
    pub collateral_quanta: i128,
    /// For a pool: spot reservations plus the margin reserved for orders of its isolated
    /// instruments. For an isolated position: the part of the latter that its own orders take
    /// from the pool.
    pub reserved_quanta: i128,
    /// Collateral available for more exposure, negative when it is short. For a pool:
    /// collateral less `reserved_quanta` and the requirement with orders. For an isolated
    /// position: collateral less the initial margin of the position.
    pub free_quanta: i128,
    /// Margin of the positions and orders of this bucket alone.
    pub margin: MarginResult,
}

/// `(adds exposure, may flip)` of the worst fills of `buys` and `sells` on a position.
/// Opening from flat counts as a flip: the position holds no margin yet.
fn order_effect(position_lots: i64, buys: u64, sells: u64) -> (bool, bool) {
    let held = position_lots.unsigned_abs();
    let (adding, closing) = if position_lots < 0 {
        (sells, buys)
    } else {
        (buys, sells)
    };
    let flips = closing > held || (held == 0 && adding > 0);
    (flips || adding > 0, flips)
}

/// Amount that the orders of an isolated bucket may take from the pool.
///
/// It depends on the orders and not on the balance: a loss of the position never raises it.
fn order_reserve(
    position_lots: i64,
    (buys, sells): (u64, u64),
    margin: &MarginResult,
) -> Result<i128, RejectReason> {
    let amount = match order_effect(position_lots, buys, sells) {
        (_, true) => margin.required_with_orders,
        (true, false) => margin
            .required_with_orders
            .checked_sub(margin.initial_margin_positions_only)
            .ok_or(RejectReason::ArithmeticOverflow)?,
        (false, false) => 0,
    };
    Ok(amount.max(0))
}

fn add(a: i128, b: i128) -> Result<i128, RejectReason> {
    a.checked_add(b).ok_or(RejectReason::ArithmeticOverflow)
}

fn sub(a: i128, b: i128) -> Result<i128, RejectReason> {
    a.checked_sub(b).ok_or(RejectReason::ArithmeticOverflow)
}

impl AdmissionGate {
    /// Whether any account ever used an isolated mode.
    #[inline]
    pub(super) const fn has_isolated(&self) -> bool {
        self.isolated.by_instrument.len != 0
    }

    /// Slot of the isolated bucket, or `None` while the instrument uses cross margin.
    #[inline]
    pub(super) fn isolated_slot(
        &self,
        account: AccountId,
        instrument: InstrumentId,
    ) -> Option<usize> {
        if !self.has_isolated() {
            return None;
        }
        self.isolated
            .by_instrument
            .get((account.0, instrument.0))
            .filter(|&slot| self.accounts[slot].margin_mode.is_isolated())
    }

    /// Slot of the bucket that backs `instrument`: its isolated position or the pool.
    #[inline]
    pub(super) fn bucket_slot(
        &self,
        account: AccountId,
        instrument: InstrumentId,
        pool_idx: usize,
    ) -> Option<usize> {
        self.isolated_slot(account, instrument)
            .or_else(|| self.get_account_slot(account, pool_idx))
    }

    #[inline]
    pub(super) fn get_or_create_bucket_slot(
        &mut self,
        account: AccountId,
        instrument: InstrumentId,
        pool_idx: usize,
    ) -> usize {
        match self.isolated_slot(account, instrument) {
            Some(slot) => slot,
            None => self.get_or_create_account_slot(account, pool_idx),
        }
    }

    /// Margin mode of `account` on `instrument`.
    #[must_use]
    pub fn margin_mode(&self, account: AccountId, instrument: InstrumentId) -> MarginMode {
        self.isolated_slot(account, instrument)
            .map_or(MarginMode::Cross, |slot| self.accounts[slot].margin_mode)
    }

    /// Every instrument in an isolated mode, to save the state of the gate.
    ///
    /// Restore the entries with [`Self::restore_margin_mode`] after the pools and before the
    /// leverages and the orders.
    pub fn margin_modes(&self) -> impl Iterator<Item = (AccountId, InstrumentId, MarginMode)> + '_ {
        self.accounts.iter().filter_map(|a| {
            a.isolated_instrument
                .filter(|_| a.margin_mode.is_isolated())
                .map(|instrument| (a.account, instrument, a.margin_mode))
        })
    }

    /// Bucket that backs `instrument` for `account`, or `None` if the instrument needs a pool.
    ///
    /// [`Self::bucket_margin`] gives its collateral and its margin.
    #[must_use]
    pub fn margin_bucket(
        &self,
        account: AccountId,
        instrument: InstrumentId,
    ) -> Option<MarginBucket> {
        let pool = self.instrument_pool(instrument)?;
        Some(if self.isolated_slot(account, instrument).is_some() {
            MarginBucket::Isolated(instrument)
        } else {
            MarginBucket::Pool(pool)
        })
    }

    /// Total reserved `(cash_quanta, base_quanta)` of the orders and holds of an isolated
    /// instrument. Zero while it uses cross margin.
    ///
    /// It is the cost of the orders, like [`Self::pool_reserved`], without their margin.
    #[must_use]
    pub fn isolated_reserved(&self, account: AccountId, instrument: InstrumentId) -> (i128, u128) {
        self.isolated_slot(account, instrument)
            .map_or((0, 0), |slot| {
                let a = &self.accounts[slot];
                (
                    a.reserved_cash.saturating_add(a.pending_reserved_cash),
                    a.reserved_base.saturating_add(a.pending_reserved_base),
                )
            })
    }

    /// Changes the margin mode of `account` on `instrument`.
    ///
    /// The chosen leverage stays. Assign the pool of the instrument first.
    ///
    /// # Errors
    /// Returns:
    /// - [`RejectReason::MarginModeInUse`] while the instrument has a position, a live order, a
    ///   cancel not yet confirmed, a hold, a replacement in progress or, in an isolated mode, a
    ///   balance. A filled order is live until it is released.
    /// - [`RejectReason::InstrumentPoolUnassigned`] if pools are in use and it has none.
    /// - [`RejectReason::InvalidState`] if the host view fails.
    ///
    /// Nothing changes on error.
    pub fn set_margin_mode(
        &mut self,
        account: AccountId,
        instrument: InstrumentId,
        mode: MarginMode,
        view: &dyn AccountExposureView,
    ) -> Result<(), RejectReason> {
        let current = self.margin_mode(account, instrument);
        if current == mode {
            return Ok(());
        }
        let lots = view
            .position_lots(account, instrument)
            .map_err(|_| RejectReason::InvalidState)?;
        if lots != 0 {
            return Err(RejectReason::MarginModeInUse);
        }
        if current.is_isolated() {
            let host = Self::isolated_figures(view, account, instrument)?;
            if host.position_lots() != 0 || host.collateral_quanta != 0 {
                return Err(RejectReason::MarginModeInUse);
            }
        }
        self.restore_margin_mode(account, instrument, mode)
    }

    /// Sets a margin mode without asking the host for the position.
    ///
    /// Use it only to restore saved state or to replay a change that [`Self::set_margin_mode`]
    /// already accepted.
    ///
    /// # Errors
    /// Returns [`RejectReason::MarginModeInUse`] if the gate holds an order or a hold on the
    /// instrument, or [`RejectReason::InstrumentPoolUnassigned`] if it needs a pool.
    pub fn restore_margin_mode(
        &mut self,
        account: AccountId,
        instrument: InstrumentId,
        mode: MarginMode,
    ) -> Result<(), RejectReason> {
        let current = self.margin_mode(account, instrument);
        if current == mode {
            return Ok(());
        }
        let pool_idx = self.pools.resolve(instrument)?;
        let line_slot = self.get_line_slot(account, instrument);
        if line_slot.is_some_and(|slot| Self::line_has_orders(&self.acct_lines[slot])) {
            return Err(RejectReason::MarginModeInUse);
        }
        if let Some(slot) = self.isolated_slot(account, instrument)
            && mode.is_isolated()
        {
            self.accounts[slot].margin_mode = mode;
            return Ok(());
        }

        let was_pre_registered = line_slot.is_some_and(|slot| self.retire_line(slot));
        let leverage = self
            .bucket_slot(account, instrument, pool_idx)
            .and_then(|slot| {
                self.accounts[slot].last_positions_version = None;
                self.leverages.take(slot, instrument)
            });
        let target = if mode.is_isolated() {
            let slot = self.isolated_slot_for(account, instrument);
            let bucket = &mut self.accounts[slot];
            bucket.margin_mode = mode;
            bucket.pool_idx = pool_idx;
            slot
        } else {
            if let Some(slot) = self.isolated_slot(account, instrument) {
                self.accounts[slot].margin_mode = mode;
            }
            self.get_or_create_account_slot(account, pool_idx)
        };
        self.accounts[target].last_positions_version = None;
        if leverage.is_some() {
            self.leverages.store(target, instrument, leverage);
        }
        if was_pre_registered {
            self.pre_register_account_line(account, instrument);
        }
        Ok(())
    }

    fn isolated_slot_for(&mut self, account: AccountId, instrument: InstrumentId) -> usize {
        let key = (account.0, instrument.0);
        if let Some(slot) = self.isolated.by_instrument.get(key) {
            return slot;
        }
        let slot = self.accounts.len();
        let next_isolated = self.isolated.heads.insert(account.0, slot);
        self.accounts.push(AccountAdmissionState {
            account,
            cached_total_valid: true,
            active: true,
            isolated_instrument: Some(instrument),
            next_isolated,
            ..AccountAdmissionState::default()
        });
        self.isolated.by_instrument.insert(key, slot);
        slot
    }

    pub(super) fn line_has_orders(l: &AcctLineState) -> bool {
        l.live_order_count != 0
            || l.pending_order_count != 0
            || l.committed_base != 0
            || l.pending_base != 0
    }

    /// Moves the isolated buckets of an idle instrument to another pool.
    pub(super) fn move_isolated_pool(&mut self, instrument: InstrumentId, pool_idx: usize) {
        for bucket in &mut self.accounts {
            if bucket.isolated_instrument == Some(instrument) {
                bucket.pool_idx = pool_idx;
            }
        }
    }

    /// Fails while the host still holds margin of an isolated position on `instrument`.
    pub(super) fn check_isolated_idle(
        &self,
        instrument: InstrumentId,
        view: &dyn AccountExposureView,
    ) -> Result<bool, RiskError> {
        for (account, isolated, _) in self.margin_modes() {
            if isolated == instrument {
                let host = view.isolated_margin(account, instrument)?;
                if host.position_lots() != 0 || host.collateral_quanta != 0 {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// Host figures of an isolated position, checked to be about that instrument.
    pub(super) fn isolated_figures(
        view: &dyn AccountExposureView,
        account: AccountId,
        instrument: InstrumentId,
    ) -> Result<IsolatedMargin, RejectReason> {
        let host = view
            .isolated_margin(account, instrument)
            .map_err(|_| RejectReason::InvalidState)?;
        if host
            .position
            .is_some_and(|p| p.instrument_id != instrument || p.kind == InstrumentKind::Spot)
        {
            return Err(RejectReason::InvalidState);
        }
        Ok(host)
    }

    /// Margin of the positions and orders of one bucket, after following the host positions.
    fn evaluate_slot(
        &mut self,
        slot: usize,
        positions: &[PositionEntry],
        collateral_quanta: i128,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
    ) -> Result<MarginResult, RejectReason> {
        let account = self.accounts[slot].account;
        self.accounts[slot].last_positions_version = None;
        if let Some(oracle) = oracle {
            self.collect_resting_with_oracle(slot, positions, None, 0, 0, 0, None, fee_model)?;
            let result = oracle
                .evaluate_margin(&MarginQuery {
                    account,
                    collateral_quanta,
                    fee_treatment: self.config.fee_treatment,
                    positions,
                    resting_orders: &self.resting_scratch,
                    candidate: None,
                    leverages: self.leverages.of_account(slot),
                    pool: self.pools.entries[self.accounts[slot].pool_idx].pool,
                })
                .map_err(|_| RejectReason::InvalidState)?;
            return self.with_funding_reserve(slot, Some(positions), result);
        }
        self.sync_account_lines(slot, account, positions, None, None, 0, 0, 0, fee_model)?;
        let mut result = MarginResult {
            required_with_orders: self.ensure_account_total_valid(slot)?,
            ..MarginResult::default()
        };
        let tiers = self.pools.tiers(self.accounts[slot].pool_idx);
        let mut cursor = self.accounts[slot].head_line;
        while let Some(line_slot) = cursor {
            let l = &self.acct_lines[line_slot];
            cursor = l.next_line;
            if !l.active || l.pos_lots == 0 || l.kind == InstrumentKind::Spot {
                continue;
            }
            let (im, mm) = tiers
                .margin_for_lots_at(
                    l.leverage,
                    i128::from(l.pos_lots),
                    l.mark_price_ticks,
                    l.lot_size,
                    l.contract_num,
                    l.contract_den,
                )
                .map_err(|_| RejectReason::ArithmeticOverflow)?;
            result.initial_margin_positions_only = add(result.initial_margin_positions_only, im)?;
            result.maintenance_margin = add(result.maintenance_margin, mm)?;
        }
        self.with_funding_reserve(slot, None, result)
    }

    /// Adds the funding reserve of a bucket to its initial margin. Maintenance does not change.
    pub(super) fn with_funding_reserve(
        &self,
        slot: usize,
        positions: Option<&[PositionEntry]>,
        margin: MarginResult,
    ) -> Result<MarginResult, RejectReason> {
        let reserve = self.bucket_funding_reserve(slot, positions, None, None)?;
        Ok(MarginResult {
            initial_margin_positions_only: reserve
                .add_to_positions(margin.initial_margin_positions_only)?,
            required_with_orders: reserve.add_to_required(margin.required_with_orders)?,
            ..margin
        })
    }

    fn line_order_lots(
        &self,
        account: AccountId,
        instrument: InstrumentId,
    ) -> Result<(u64, u64), RejectReason> {
        self.get_line_slot(account, instrument)
            .map_or(Ok((0, 0)), |slot| {
                let l = &self.acct_lines[slot];
                l.resting_buys
                    .checked_add(l.pending_buys)
                    .zip(l.resting_sells.checked_add(l.pending_sells))
                    .ok_or(RejectReason::ArithmeticOverflow)
            })
    }

    /// Collateral of `(account, pool)` reserved for the orders of its isolated instruments.
    ///
    /// Instruments without orders are not read from the host. `skip` leaves one bucket out.
    pub(super) fn isolated_order_reserves(
        &mut self,
        account: AccountId,
        pool_idx: usize,
        skip: Option<usize>,
        view: &dyn AccountExposureView,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
    ) -> Result<i128, RejectReason> {
        let mut total = 0_i128;
        if !self.has_isolated() {
            return Ok(total);
        }
        let mut cursor = self.isolated.heads.get(account.0);
        while let Some(slot) = cursor {
            let bucket = &self.accounts[slot];
            cursor = bucket.next_isolated;
            let Some(instrument) = bucket.isolated_instrument else {
                continue;
            };
            if !bucket.margin_mode.is_isolated()
                || bucket.pool_idx != pool_idx
                || skip == Some(slot)
                || !self
                    .get_line_slot(account, instrument)
                    .is_some_and(|l| Self::line_has_orders(&self.acct_lines[l]))
            {
                continue;
            }
            let host = Self::isolated_figures(view, account, instrument)?;
            let margin = self.evaluate_slot(
                slot,
                host.position.as_slice(),
                host.collateral_quanta,
                fee_model,
                oracle,
            )?;
            let lots = self.line_order_lots(account, instrument)?;
            total = add(total, order_reserve(host.position_lots(), lots, &margin)?)?;
        }
        Ok(total)
    }

    /// Margin of the cross bucket of a pool. `skip` leaves out the orders of one isolated bucket.
    fn evaluate_pool(
        &mut self,
        account: AccountId,
        pool_idx: usize,
        skip: Option<usize>,
        view: &dyn AccountExposureView,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
    ) -> Result<BucketMargin, RejectReason> {
        let pool = self.pools.entries[pool_idx].pool.id;
        let positions = view
            .pool_open_positions(account, pool)
            .map_err(|_| RejectReason::InvalidState)?;
        self.check_positions_pool(account, positions, pool_idx)?;
        let collateral_quanta = view
            .pool_collateral_quanta(account, pool)
            .map_err(|_| RejectReason::InvalidState)?;
        let isolated =
            self.isolated_order_reserves(account, pool_idx, skip, view, fee_model, oracle)?;
        let slot = self.get_or_create_account_slot(account, pool_idx);
        let margin = self.evaluate_slot(slot, positions, collateral_quanta, fee_model, oracle)?;
        let bucket = &self.accounts[slot];
        let spot = add(bucket.spot_res_cash, bucket.pending_spot_res_cash)?;
        let reserved_quanta = add(spot, isolated)?;
        Ok(BucketMargin {
            bucket: MarginBucket::Pool(pool),
            pool,
            collateral_quanta,
            reserved_quanta,
            free_quanta: sub(
                sub(collateral_quanta, reserved_quanta)?,
                margin.required_with_orders,
            )?,
            margin,
        })
    }

    fn evaluate_isolated(
        &mut self,
        slot: usize,
        account: AccountId,
        instrument: InstrumentId,
        view: &dyn AccountExposureView,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
    ) -> Result<BucketMargin, RejectReason> {
        let host = Self::isolated_figures(view, account, instrument)?;
        let collateral_quanta = host.collateral_quanta;
        let margin = self.evaluate_slot(
            slot,
            host.position.as_slice(),
            collateral_quanta,
            fee_model,
            oracle,
        )?;
        let lots = self.line_order_lots(account, instrument)?;
        Ok(BucketMargin {
            bucket: MarginBucket::Isolated(instrument),
            pool: self.pools.entries[self.accounts[slot].pool_idx].pool.id,
            collateral_quanta,
            reserved_quanta: order_reserve(host.position_lots(), lots, &margin)?,
            free_quanta: sub(collateral_quanta, margin.initial_margin_positions_only)?,
            margin,
        })
    }

    /// Collateral and margin of one bucket of `account`, with the newest marks of the gate and
    /// of the host. It uses `oracle` when there is one and the tiers of the pool otherwise.
    ///
    /// # Errors
    /// Returns:
    /// - [`RejectReason::MarginModeUnsupported`] for [`MarginBucket::Isolated`] on an instrument
    ///   in cross mode.
    /// - [`RejectReason::CollateralPoolMismatch`] if the host slice of a pool has a position of
    ///   another bucket.
    /// - [`RejectReason::InvalidState`] if the pool is unknown or the view or the oracle fails.
    /// - [`RejectReason::ArithmeticOverflow`] if a figure does not fit.
    pub fn bucket_margin(
        &mut self,
        account: AccountId,
        bucket: MarginBucket,
        view: &dyn AccountExposureView,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
    ) -> Result<BucketMargin, RejectReason> {
        match bucket {
            MarginBucket::Pool(pool) => {
                let pool_idx = self
                    .pools
                    .index_of(pool)
                    .ok_or(RejectReason::InvalidState)?;
                self.evaluate_pool(account, pool_idx, None, view, fee_model, oracle)
            }
            MarginBucket::Isolated(instrument) => {
                let slot = self
                    .isolated_slot(account, instrument)
                    .ok_or(RejectReason::MarginModeUnsupported)?;
                self.evaluate_isolated(slot, account, instrument, view, fee_model, oracle)
            }
        }
    }

    /// Margin of the cross bucket of `pool`, after passing to `visit` the margin of every
    /// instrument of `account` that is isolated in that pool, with or without a position.
    ///
    /// # Errors
    /// Same conditions as [`Self::bucket_margin`]. `visit` may have seen some buckets by then.
    pub fn account_margins(
        &mut self,
        account: AccountId,
        pool: PoolId,
        view: &dyn AccountExposureView,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
        visit: &mut dyn FnMut(&BucketMargin),
    ) -> Result<BucketMargin, RejectReason> {
        let pool_idx = self
            .pools
            .index_of(pool)
            .ok_or(RejectReason::InvalidState)?;
        let mut cursor = self.isolated.heads.get(account.0);
        while let Some(slot) = cursor {
            let bucket = &self.accounts[slot];
            cursor = bucket.next_isolated;
            if let Some(instrument) = bucket.isolated_instrument
                && bucket.margin_mode.is_isolated()
                && bucket.pool_idx == pool_idx
            {
                visit(&self.evaluate_isolated(slot, account, instrument, view, fee_model, oracle)?);
            }
        }
        self.evaluate_pool(account, pool_idx, None, view, fee_model, oracle)
    }

    /// Funding of a candidate that adds exposure to an isolated position. `buys` and `sells`
    /// are the other orders and holds of the instrument.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn isolated_funding(
        &mut self,
        slot: usize,
        host: &IsolatedMargin,
        order: &NewOrderInput,
        (buys, sells): (u64, u64),
        view: &dyn AccountExposureView,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
    ) -> Result<IsolatedFunding, RejectReason> {
        let (buys, sells) = match order.side {
            Side::Buy => (buys.checked_add(order.qty_lots), Some(sells)),
            Side::Sell => (Some(buys), sells.checked_add(order.qty_lots)),
        };
        let (buys, sells) = buys.zip(sells).ok_or(RejectReason::ArithmeticOverflow)?;
        let (account, pool_idx) = (self.accounts[slot].account, self.accounts[slot].pool_idx);
        let pool = self.evaluate_pool(account, pool_idx, Some(slot), view, fee_model, oracle)?;
        let spot = self
            .get_account_slot(account, pool_idx)
            .map_or(Ok(0), |s| {
                add(
                    self.accounts[s].spot_res_cash,
                    self.accounts[s].pending_spot_res_cash,
                )
            })?;
        Ok(IsolatedFunding {
            pool_equity: sub(pool.collateral_quanta, sub(pool.reserved_quanta, spot)?)?,
            pool_free: pool.free_quanta,
            balance: host.collateral_quanta,
            may_flip: order_effect(host.position_lots(), buys, sells).1,
        })
    }

    /// Initial margin of `position_lots` with the terms of `order`.
    pub(super) fn position_margin_at(
        &self,
        slot: usize,
        order: &NewOrderInput,
        position_lots: i64,
    ) -> Result<i128, RejectReason> {
        self.pools
            .tiers(self.accounts[slot].pool_idx)
            .im_for_lots_at(
                self.leverages.get(slot, order.instrument_id),
                i128::from(position_lots),
                order.mark_price_ticks,
                order.lot_size,
                order.contract_num,
                order.contract_den,
            )
            .map_err(|_| RejectReason::ArithmeticOverflow)
    }

    /// Checks a change of leverage of an isolated position: its balance has to cover the
    /// position and the free collateral of the pool has to cover its orders.
    pub(super) fn check_isolated_requirement(
        &self,
        slot: usize,
        instrument: InstrumentId,
        (balance, pool_free): (i128, i128),
        position_lots: i64,
        margin: &MarginResult,
    ) -> Result<(), RejectReason> {
        if balance < margin.initial_margin_positions_only {
            return Err(RejectReason::IsolatedMarginInsufficient);
        }
        let lots = self.line_order_lots(self.accounts[slot].account, instrument)?;
        if pool_free < order_reserve(position_lots, lots, margin)? {
            return Err(RejectReason::InsufficientCollateral);
        }
        Ok(())
    }

    /// Free collateral of the pool for the orders of the isolated bucket `slot`.
    pub(super) fn pool_free_for_isolated(
        &mut self,
        slot: usize,
        view: &dyn AccountExposureView,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
    ) -> Result<i128, RejectReason> {
        let (account, pool_idx) = (self.accounts[slot].account, self.accounts[slot].pool_idx);
        self.evaluate_pool(account, pool_idx, Some(slot), view, fee_model, oracle)
            .map(|pool| pool.free_quanta)
    }

    /// Initial margin of the position of a line under `leverage`.
    pub(super) fn line_position_margin(
        &self,
        line: &AcctLineState,
        leverage: Option<Leverage>,
    ) -> Result<i128, RejectReason> {
        self.pools
            .tiers(self.accounts[line.acct_slot].pool_idx)
            .im_for_lots_at(
                leverage,
                i128::from(line.pos_lots),
                line.mark_price_ticks,
                line.lot_size,
                line.contract_num,
                line.contract_den,
            )
            .map_err(|_| RejectReason::ArithmeticOverflow)
    }

    /// Checks that `amount` can move from the pool to an isolated position. The host moves it.
    ///
    /// # Errors
    /// Returns:
    /// - [`RejectReason::MarginModeUnsupported`] in cross mode.
    /// - [`RejectReason::InsufficientCollateral`] if the pool does not have `amount` free.
    /// - [`RejectReason::InvalidState`] if `amount` is not positive, there is no position, or
    ///   the view or the oracle fails.
    pub fn check_isolated_deposit(
        &mut self,
        account: AccountId,
        instrument: InstrumentId,
        amount_quanta: i128,
        view: &dyn AccountExposureView,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
    ) -> Result<(), RejectReason> {
        let slot = self
            .isolated_slot(account, instrument)
            .ok_or(RejectReason::MarginModeUnsupported)?;
        let host = Self::isolated_figures(view, account, instrument)?;
        if amount_quanta <= 0 || host.position_lots() == 0 {
            return Err(RejectReason::InvalidState);
        }
        let pool_idx = self.accounts[slot].pool_idx;
        let pool = self.evaluate_pool(account, pool_idx, None, view, fee_model, oracle)?;
        if pool.free_quanta < amount_quanta {
            return Err(RejectReason::InsufficientCollateral);
        }
        Ok(())
    }

    /// Checks that `amount` can move from an isolated position to the pool. The host moves it.
    ///
    /// The position has to keep `transfer_requirement_quanta`, which the host computes with the
    /// rule of its venue, and never less than its initial margin.
    ///
    /// # Errors
    /// Returns:
    /// - [`RejectReason::MarginModeUnsupported`] in cross mode.
    /// - [`RejectReason::IsolatedWithdrawalNotAllowed`] in the mode without withdrawal.
    /// - [`RejectReason::IsolatedMarginInsufficient`] if too little would remain.
    /// - [`RejectReason::InvalidState`] if `amount` is not positive, the requirement is
    ///   negative, or the view or the oracle fails.
    #[allow(clippy::too_many_arguments)]
    pub fn check_isolated_withdrawal(
        &mut self,
        account: AccountId,
        instrument: InstrumentId,
        amount_quanta: i128,
        transfer_requirement_quanta: i128,
        view: &dyn AccountExposureView,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
    ) -> Result<(), RejectReason> {
        let slot = self
            .isolated_slot(account, instrument)
            .ok_or(RejectReason::MarginModeUnsupported)?;
        if !self.accounts[slot].margin_mode.allows_withdrawal() {
            return Err(RejectReason::IsolatedWithdrawalNotAllowed);
        }
        if amount_quanta <= 0 || transfer_requirement_quanta < 0 {
            return Err(RejectReason::InvalidState);
        }
        let figures = self.evaluate_isolated(slot, account, instrument, view, fee_model, oracle)?;
        let floor = transfer_requirement_quanta.max(figures.margin.initial_margin_positions_only);
        if sub(figures.collateral_quanta, amount_quanta)? < floor {
            return Err(RejectReason::IsolatedMarginInsufficient);
        }
        Ok(())
    }

    /// Transfers between an isolated position and its pool that a fill causes.
    ///
    /// - Closed lots release margin in proportion. The rest is rounded up, so the position keeps
    ///   at least its share, and closing the last lot releases everything.
    /// - The realized result and the fee of a fill that only closes go with the released margin.
    ///   A loss beyond it is taken from the margin that stays and never from the pool.
    /// - Opened lots take from the pool their initial margin, their funding reserve, the adverse
    ///   distance between the fill and the mark, and the fee. The reserve of the order covers them.
    ///
    /// The margin of opened lots comes from the tiers of the pool and the chosen leverage. The
    /// gate does not change: the host applies the result to its balances, updates the position
    /// and calls [`AdmissionEngine::on_fill`](super::AdmissionEngine::on_fill) as one step.
    ///
    /// # Errors
    /// Returns:
    /// - [`RejectReason::MarginModeUnsupported`] in cross mode.
    /// - [`RejectReason::ZeroQuantity`] for an empty fill.
    /// - [`RejectReason::InvalidState`] on a zero mark or contract term, or a realized result
    ///   in a fill that closes nothing.
    /// - [`RejectReason::ArithmeticOverflow`] if a figure does not fit.
    pub fn settle_isolated_fill(
        &self,
        account: AccountId,
        fill: &IsolatedFill,
    ) -> Result<IsolatedSettlement, RejectReason> {
        let slot = self
            .isolated_slot(account, fill.instrument_id)
            .ok_or(RejectReason::MarginModeUnsupported)?;
        if fill.qty_lots == 0 {
            return Err(RejectReason::ZeroQuantity);
        }
        if fill.mark_price_ticks == 0
            || fill.lot_size == 0
            || fill.contract_num == 0
            || fill.contract_den == 0
        {
            return Err(RejectReason::InvalidState);
        }
        let held = fill.position_lots.unsigned_abs();
        let closes = match fill.side {
            Side::Buy => fill.position_lots < 0,
            Side::Sell => fill.position_lots > 0,
        };
        let closed_lots = if closes { held.min(fill.qty_lots) } else { 0 };
        let opened_lots = fill.qty_lots - closed_lots;
        if closed_lots == 0 && fill.realized_pnl_quanta != 0 {
            return Err(RejectReason::InvalidState);
        }

        let mut out = IsolatedSettlement {
            closed_lots,
            opened_lots,
            margin_quanta: fill.margin_quanta,
            ..IsolatedSettlement::default()
        };
        if closed_lots > 0 {
            let closing_fee = if opened_lots == 0 { fill.fee_quanta } else { 0 };
            let stays = if closed_lots == held {
                0
            } else if fill.margin_quanta <= 0 {
                fill.margin_quanta
            } else {
                ceil_scale_i128(fill.margin_quanta, held - closed_lots, held)?
            };
            let released = sub(
                add(sub(fill.margin_quanta, stays)?, fill.realized_pnl_quanta)?,
                closing_fee,
            )?;
            out.margin_quanta = stays;
            if released >= 0 {
                out.to_pool_quanta = released;
            } else if closed_lots == held {
                out.shortfall_quanta = sub(0, released)?;
            } else {
                out.margin_quanta = add(stays, released)?;
            }
        }
        if opened_lots > 0 {
            let margin = self.opening_margin(slot, fill, closed_lots, opened_lots)?;
            let taken = add(margin, fill.fee_quanta)?;
            out.margin_quanta = add(out.margin_quanta, margin)?;
            if taken >= 0 {
                out.from_pool_quanta = taken;
            } else {
                out.to_pool_quanta = sub(out.to_pool_quanta, taken)?;
            }
        }
        Ok(out)
    }

    /// Initial margin and funding reserve that `opened` lots add, plus their adverse distance to
    /// the mark.
    fn opening_margin(
        &self,
        slot: usize,
        fill: &IsolatedFill,
        closed: u64,
        opened: u64,
    ) -> Result<i128, RejectReason> {
        let overflow = |_| RejectReason::ArithmeticOverflow;
        let pool_idx = self.accounts[slot].pool_idx;
        let leverage = self.leverages.get(slot, fill.instrument_id);
        let im = |lots: i128| {
            self.pools
                .tiers(pool_idx)
                .im_for_lots_at(
                    leverage,
                    lots,
                    fill.mark_price_ticks,
                    fill.lot_size,
                    fill.contract_num,
                    fill.contract_den,
                )
                .map_err(overflow)
        };
        let before = if closed > 0 {
            0
        } else {
            i128::from(fill.position_lots.unsigned_abs())
        };
        let after = before + i128::from(opened);
        let mut added = sub(im(after)?, im(before)?)?;
        if let Some(terms) = self
            .funding
            .terms(self.accounts[slot].account, fill.instrument_id)
        {
            let sign = match fill.side {
                Side::Buy => 1,
                Side::Sell => -1,
            };
            let reserve = |lots: i128| {
                terms
                    .reserve(
                        sign * lots,
                        fill.lot_size,
                        fill.contract_num,
                        fill.contract_den,
                        self.pools.cash_quantum(pool_idx),
                    )
                    .map_err(overflow)
            };
            added = add(added, sub(reserve(after)?, reserve(before)?)?)?;
        }
        let (per_lot_loss, _) = per_lot_mark_delta_and_principal(
            fill.side,
            fill.price_ticks,
            fill.mark_price_ticks,
            fill.lot_size,
            fill.contract_num,
            fill.contract_den,
            self.pools.cash_quantum(pool_idx),
        )
        .map_err(overflow)?;
        let loss = per_lot_loss
            .max(0)
            .checked_mul(i128::from(opened))
            .ok_or(RejectReason::ArithmeticOverflow)?;
        add(added, loss)
    }
}
