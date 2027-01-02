//! Collateral pool configuration and queries of [`AdmissionGate`].

use super::gate::AdmissionGate;
use super::pools::PoolEntry;
use crate::incremental::LinearTierTable;
use crate::limits::CompiledScopeRule;
use crate::traits::AccountExposureView;
use crate::types::{
    AccountId, AssetId, CollateralPool, InstrumentId, OrderId, PoolId, PoolValuation,
    PositionEntry, RejectReason, RiskError, ScopeKey,
};

impl AdmissionGate {
    /// Registers a collateral pool with its own margin tiers.
    ///
    /// The default pool always exists and uses the gate configuration. After the first
    /// registration every instrument needs an explicit pool (see
    /// [`AdmissionGate::assign_instrument_pool`]); orders on an instrument without one are
    /// rejected with [`RejectReason::InstrumentPoolUnassigned`].
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] if the identifier is the default pool or is already
    /// registered, if the quantum is zero, or if it differs from the quantum of `tier_table`.
    pub fn register_collateral_pool(
        &mut self,
        pool: CollateralPool,
        tier_table: LinearTierTable,
    ) -> Result<(), RiskError> {
        if self.pools.index_of(pool.id).is_some() {
            return Err(RiskError::InvalidConfig(
                "collateral pool is already registered",
            ));
        }
        if pool.cash_quantum == 0 || pool.cash_quantum != tier_table.cash_quantum() {
            return Err(RiskError::InvalidConfig(
                "collateral pool cash_quantum must be positive and equal to the tier table quantum",
            ));
        }
        self.pools.entries.push(PoolEntry {
            pool,
            tiers: tier_table,
            valuation: None,
        });
        self.pools.strict = true;
        Ok(())
    }

    /// Sets the collateral asset of the default pool, `AssetId(0)` until this call.
    ///
    /// Monetary scope limits are expressed in the asset and quantum of the default pool.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] while the gate tracks any order, hold or position.
    pub fn set_default_pool_asset(&mut self, asset: AssetId) -> Result<(), RiskError> {
        if self.pools.entries[0].pool.asset == asset {
            return Ok(());
        }
        if self
            .acct_lines
            .iter()
            .any(|l| l.active && Self::is_line_non_empty(l))
        {
            return Err(RiskError::InvalidConfig(
                "default pool asset cannot change while the gate has state",
            ));
        }
        self.pools.entries[0].pool.asset = asset;
        Ok(())
    }

    /// Sets or removes the value of one cash unit of `pool` in cash units of the default pool.
    ///
    /// It applies to orders reserved from this call on; an order already recorded keeps the
    /// notional it was admitted with. Pools with the unit of the default pool need no valuation.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] if `pool` is unknown or already uses the unit of
    /// the default pool, or if a term of the valuation is zero.
    pub fn set_pool_valuation(
        &mut self,
        pool: PoolId,
        valuation: Option<PoolValuation>,
    ) -> Result<(), RiskError> {
        let idx = self.pool_index(pool)?;
        if self.pools.entries[idx]
            .pool
            .same_unit(&self.pools.entries[0].pool)
        {
            return Err(RiskError::InvalidConfig(
                "collateral pool already uses the unit of the default pool",
            ));
        }
        if valuation.is_some_and(|v| v.numerator == 0 || v.denominator == 0) {
            return Err(RiskError::InvalidConfig(
                "pool valuation terms must be positive",
            ));
        }
        self.pools.entries[idx].valuation = valuation;
        Ok(())
    }

    /// Assigns `instrument` to `pool` for every account. Repeating the same call is a no-op.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] if `pool` is unknown, if the instrument already has
    /// a different pool (use [`AdmissionGate::change_instrument_pool`]), or if it was traded in
    /// the default pool and still has a position, an order or a hold there.
    pub fn assign_instrument_pool(
        &mut self,
        instrument: InstrumentId,
        pool: PoolId,
    ) -> Result<(), RiskError> {
        let idx = self.pool_index(pool)?;
        if let Some(current) = self.pools.assignments.get(instrument.0) {
            return if current == idx {
                Ok(())
            } else {
                Err(RiskError::InvalidConfig(
                    "instrument already has a pool; use change_instrument_pool",
                ))
            };
        }
        if idx != self.pools.effective(instrument)
            && self
                .acct_lines
                .iter()
                .any(|l| l.active && l.instrument_id == instrument && Self::is_line_non_empty(l))
        {
            return Err(RiskError::InvalidConfig(
                "instrument pool cannot change while the instrument is in use",
            ));
        }
        if idx != self.pools.effective(instrument)
            && self
                .margin_modes()
                .any(|(_, isolated, _)| isolated == instrument)
        {
            return Err(RiskError::InvalidConfig(
                "assign the instrument pool before an isolated margin mode",
            ));
        }
        self.move_instrument(instrument, idx);
        Ok(())
    }

    /// Moves `instrument` to another pool, for every account.
    ///
    /// `view` is asked for the position of every account known to the gate and of every account
    /// in `accounts`: pass there any account that may hold the instrument without having used
    /// this gate. A spot holding counts only if `position_lots` reports it.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] if `pool` is unknown, or while the instrument has a
    /// position, a live order, a cancel not yet confirmed, a hold or a replacement in progress.
    /// Errors of `view` are returned as they are. Nothing changes on error.
    pub fn change_instrument_pool(
        &mut self,
        instrument: InstrumentId,
        pool: PoolId,
        accounts: &[AccountId],
        view: &dyn AccountExposureView,
    ) -> Result<(), RiskError> {
        let idx = self.pool_index(pool)?;
        if self.pools.assignments.get(instrument.0) == Some(idx) {
            return Ok(());
        }
        let in_use = RiskError::InvalidConfig(
            "instrument pool cannot change while the instrument is in use",
        );
        if self
            .acct_lines
            .iter()
            .any(|l| l.active && l.instrument_id == instrument && Self::line_has_orders(l))
        {
            return Err(in_use);
        }
        let known = self.accounts.iter().map(|a| a.account);
        for account in known.chain(accounts.iter().copied()) {
            if view.position_lots(account, instrument)? != 0 {
                return Err(in_use);
            }
        }
        if !self.check_isolated_idle(instrument, view)? {
            return Err(in_use);
        }
        self.move_instrument(instrument, idx);
        Ok(())
    }

    /// Records the assignment and moves idle lines. The caller has checked that the instrument
    /// has no orders, holds or host positions when the pool changes.
    fn move_instrument(&mut self, instrument: InstrumentId, pool_idx: usize) {
        let changes_pool = pool_idx != self.pools.effective(instrument);
        let mut pre_registered: Vec<AccountId> = Vec::new();
        if changes_pool {
            for line_slot in 0..self.acct_lines.len() {
                let (matches, account) = {
                    let l = &self.acct_lines[line_slot];
                    (l.active && l.instrument_id == instrument, l.account)
                };
                if matches && self.retire_line(line_slot) {
                    pre_registered.push(account);
                }
            }
            self.move_isolated_pool(instrument, pool_idx);
            self.funding.restart_instrument(instrument);
            self.move_leverages(instrument, self.pools.effective(instrument), pool_idx);
            // The host slices of both pools change, even if the host keeps its version number.
            for acct in &mut self.accounts {
                acct.last_positions_version = None;
            }
        }
        self.pools.assignments.insert(instrument.0, pool_idx);
        self.pools.strict = true;
        for account in pre_registered {
            self.pre_register_account_line(account, instrument);
        }
    }

    /// Frees the line of an instrument without orders nor holds, which is about to change bucket.
    /// Returns whether the line was pre-registered.
    pub(super) fn retire_line(&mut self, line_slot: usize) -> bool {
        let l = &mut self.acct_lines[line_slot];
        let (acct_slot, had_position) = (l.acct_slot, l.pos_lots != 0);
        let was_pre_registered = core::mem::take(&mut l.pre_registered);
        l.pos_lots = 0;
        l.pos_only_req_valid = false;
        l.cached_req_valid = false;
        let acct = &mut self.accounts[acct_slot];
        acct.cached_total_valid = false;
        if had_position {
            acct.non_zero_pos_count = acct.non_zero_pos_count.saturating_sub(1);
        }
        self.maybe_free_line(acct_slot, line_slot);
        was_pre_registered
    }

    fn pool_index(&self, pool: PoolId) -> Result<usize, RiskError> {
        self.pools
            .index_of(pool)
            .ok_or(RiskError::InvalidConfig("unknown collateral pool"))
    }

    /// Registered pools, default pool first, each with its current valuation.
    pub fn collateral_pools(
        &self,
    ) -> impl Iterator<Item = (CollateralPool, Option<PoolValuation>)> + '_ {
        self.pools.entries.iter().map(|e| (e.pool, e.valuation))
    }

    /// Explicit assignments of instruments to pools, in no particular order.
    ///
    /// With [`AdmissionGate::collateral_pools`], it is the state a host saves in order to rebuild
    /// the same pool configuration before a replay.
    pub fn instrument_pools(&self) -> impl Iterator<Item = (InstrumentId, PoolId)> + '_ {
        self.pools
            .assignments
            .entries
            .iter()
            .flatten()
            .map(|&(inst, idx)| (InstrumentId(inst), self.pools.entries[idx].pool.id))
    }

    /// Pool that backs orders on `instrument`, or `None` if it needs an assignment.
    #[must_use]
    pub fn instrument_pool(&self, instrument: InstrumentId) -> Option<PoolId> {
        self.pools
            .resolve(instrument)
            .ok()
            .map(|idx| self.pools.entries[idx].pool.id)
    }

    /// Pool charged by the live order `order_id`.
    #[must_use]
    pub fn order_pool(&self, order_id: OrderId) -> Option<PoolId> {
        self.find_slot(order_id).and_then(|slot| {
            let o = &self.live_orders[slot];
            o.active.then(|| {
                self.pools.entries[self.accounts[o.acct_slot].pool_idx]
                    .pool
                    .id
            })
        })
    }

    /// Total reserved `(cash_quanta, base_quanta)` of `account` in `pool`, across live orders
    /// and unsettled holds. Zero for an unknown account or pool.
    #[must_use]
    pub fn pool_reserved(&self, account: AccountId, pool: PoolId) -> (i128, u128) {
        self.pools
            .index_of(pool)
            .and_then(|idx| self.get_account_slot(account, idx))
            .map_or((0, 0), |slot| {
                let r = &self.accounts[slot];
                (
                    r.reserved_cash.saturating_add(r.pending_reserved_cash),
                    r.reserved_base.saturating_add(r.pending_reserved_base),
                )
            })
    }

    /// Margin, adverse order loss and funding reserve required by `account` in `pool`, as of the
    /// last evaluation without an oracle. `None` if the account never used the pool or the figure is stale.
    #[must_use]
    pub fn pool_requirement(&self, account: AccountId, pool: PoolId) -> Option<i128> {
        let idx = self.pools.index_of(pool)?;
        let slot = self.get_account_slot(account, idx)?;
        let acct = &self.accounts[slot];
        if !acct.cached_total_valid || acct.head_dirty_line.is_some() {
            return None;
        }
        self.bucket_funding_reserve(slot, None, None, None)
            .and_then(|reserve| reserve.add_to_required(acct.cached_total_req))
            .ok()
    }

    /// Creates the state of `(account, pool)` so that its first order does not allocate.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] if `pool` is unknown.
    pub fn pre_register_account_pool(
        &mut self,
        account: AccountId,
        pool: PoolId,
    ) -> Result<(), RiskError> {
        let idx = self.pool_index(pool)?;
        let _ = self.get_or_create_account_slot(account, idx);
        Ok(())
    }

    /// Rejects a host slice that mixes entries of other pools or of isolated positions into
    /// `pool_idx`, zero lots included: syncing them would overwrite the line of the other bucket.
    #[inline]
    pub(super) fn check_positions_pool(
        &self,
        account: AccountId,
        positions: &[PositionEntry],
        pool_idx: usize,
    ) -> Result<(), RejectReason> {
        if self.has_isolated()
            && positions
                .iter()
                .any(|pos| self.isolated_slot(account, pos.instrument_id).is_some())
        {
            return Err(RejectReason::CollateralPoolMismatch);
        }
        if !self.pools.strict {
            return Ok(());
        }
        for pos in positions {
            if self.pools.resolve(pos.instrument_id)? != pool_idx {
                return Err(RejectReason::CollateralPoolMismatch);
            }
        }
        Ok(())
    }

    /// Fails closed when a monetary limit of `rule` would add an order without valuation.
    ///
    /// `O(1)` unless an unvalued order was recorded; then it scans live orders and holds.
    pub(super) fn check_scope_valuations(
        &mut self,
        rule_idx: usize,
        candidate_unvalued: bool,
        skip_live_slot: Option<usize>,
    ) -> Result<(), RejectReason> {
        if !super::pools::rule_has_monetary_limit(&self.rule_cache_bodies[rule_idx]) {
            return Ok(());
        }
        if candidate_unvalued {
            return Err(RejectReason::PoolValuationMissing);
        }
        if !self.pools.may_hold_unvalued {
            return Ok(());
        }
        let rule = &self.rule_cache_bodies[rule_idx];
        let mut found = false;
        for (slot, o) in self.live_orders.iter().enumerate() {
            if o.active && o.unvalued {
                found = true;
                if skip_live_slot != Some(slot) && Self::shares_monetary_scope(rule, &o.scope_chain)
                {
                    return Err(RejectReason::PoolValuationMissing);
                }
            }
        }
        for p in &self.pending_holds {
            if p.active && p.unvalued {
                found = true;
                if Self::shares_monetary_scope(rule, &p.scope_chain) {
                    return Err(RejectReason::PoolValuationMissing);
                }
            }
        }
        self.pools.may_hold_unvalued = found;
        Ok(())
    }

    fn shares_monetary_scope(rule: &CompiledScopeRule, chain: &[ScopeKey; 6]) -> bool {
        rule.aggregates
            .as_slice()
            .iter()
            .any(|(scope, thr, _)| thr.has_monetary_limit() && chain.contains(scope))
    }
}
