//! Registry of collateral pools and of the pool assigned to each instrument.

use super::slot_table::SlotHashTable;
use crate::incremental::LinearTierTable;
use crate::limits::CompiledScopeRule;
use crate::types::{
    CollateralPool, InstrumentId, NewOrderInput, PoolId, PoolValuation, RejectReason,
};

/// Index of the default pool in [`PoolRegistry::entries`].
pub(super) const DEFAULT_POOL_IDX: usize = 0;

#[derive(Debug, Clone)]
pub(super) struct PoolEntry {
    pub(super) pool: CollateralPool,
    pub(super) tiers: LinearTierTable,
    pub(super) valuation: Option<PoolValuation>,
}

/// Order terms used by monetary scope limits, in the unit of the default pool.
#[derive(Debug, Clone, Copy)]
pub(super) enum ScopeOrder {
    /// The pool already uses the unit of the default pool.
    Native,
    /// Contract terms scaled by the host valuation, so that the notional is rounded up once.
    Converted(NewOrderInput),
    /// No valuation: the notional cannot be added to any monetary total.
    Unvalued,
}

#[derive(Debug, Clone)]
pub(super) struct PoolRegistry {
    /// Entry `0` is always the default pool.
    pub(super) entries: Vec<PoolEntry>,
    pub(super) assignments: SlotHashTable<u64>,
    /// Set by the first registration or assignment: from then on, an instrument without an
    /// assignment fails closed.
    pub(super) strict: bool,
    /// Set when an order without valuation is recorded; cleared by a scan that finds none.
    pub(super) may_hold_unvalued: bool,
}

impl PoolRegistry {
    pub(super) fn new(cash_quantum: u128, tiers: LinearTierTable) -> Self {
        Self {
            entries: vec![PoolEntry {
                pool: CollateralPool {
                    cash_quantum,
                    ..CollateralPool::default()
                },
                tiers,
                valuation: None,
            }],
            assignments: SlotHashTable::with_capacity(0),
            strict: false,
            may_hold_unvalued: false,
        }
    }

    #[inline]
    pub(super) fn index_of(&self, pool: PoolId) -> Option<usize> {
        self.entries.iter().position(|e| e.pool.id == pool)
    }

    /// Pool that backs a new order on `instrument`.
    #[inline]
    pub(super) fn resolve(&self, instrument: InstrumentId) -> Result<usize, RejectReason> {
        if !self.strict {
            return Ok(DEFAULT_POOL_IDX);
        }
        self.assignments
            .get(instrument.0)
            .ok_or(RejectReason::InstrumentPoolUnassigned)
    }

    /// Pool where existing state of `instrument` lives (default when never assigned).
    #[inline]
    pub(super) fn effective(&self, instrument: InstrumentId) -> usize {
        if !self.strict {
            return DEFAULT_POOL_IDX;
        }
        self.assignments
            .get(instrument.0)
            .unwrap_or(DEFAULT_POOL_IDX)
    }

    #[inline]
    pub(super) fn cash_quantum(&self, pool_idx: usize) -> u128 {
        self.entries[pool_idx].pool.cash_quantum
    }

    #[inline]
    pub(super) fn tiers(&self, pool_idx: usize) -> &LinearTierTable {
        &self.entries[pool_idx].tiers
    }

    pub(super) fn scope_order(
        &self,
        pool_idx: usize,
        order: &NewOrderInput,
    ) -> Result<ScopeOrder, RejectReason> {
        if pool_idx == DEFAULT_POOL_IDX {
            return Ok(ScopeOrder::Native);
        }
        let entry = &self.entries[pool_idx];
        if entry.pool.same_unit(&self.entries[DEFAULT_POOL_IDX].pool) {
            return Ok(ScopeOrder::Native);
        }
        let Some(val) = entry.valuation else {
            return Ok(ScopeOrder::Unvalued);
        };
        Ok(ScopeOrder::Converted(NewOrderInput {
            contract_num: order
                .contract_num
                .checked_mul(val.numerator)
                .ok_or(RejectReason::ArithmeticOverflow)?,
            contract_den: order
                .contract_den
                .checked_mul(val.denominator)
                .ok_or(RejectReason::ArithmeticOverflow)?,
            ..*order
        }))
    }
}

/// Returns `true` when `rule` compares any monetary amount.
pub(super) fn rule_has_monetary_limit(rule: &CompiledScopeRule) -> bool {
    rule.scalar.max_order_notional.is_some()
        || rule
            .aggregates
            .as_slice()
            .iter()
            .any(|(_, thr, _)| thr.has_monetary_limit())
}
