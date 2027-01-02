//! Admission gate configuration, internal order/hold/line slab entries, and scaling helpers.

#[cfg(doc)]
use super::{AdmissionGate, AdmissionHold, PrivilegedCap, ReplayToken};
use crate::incremental::Leverage;
use crate::traits::quantize_fee_quanta;
use crate::types::{
    AccountId, FeeTreatment, FillSubsetSemantics, InstrumentId, InstrumentKind, MarginMode,
    NewOrderInput, OptionBuybackPolicy, OrderId, RejectReason, RiskContext, RiskError, ScopeKey,
    SellFeeBound, Side, StrategyId, UnderlyingId, VenueId,
};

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
    /// Optional host-supplied deterministic logical gate identifier for cross-process
    /// journal replay via [`ReplayToken`] (#110).
    ///
    /// Without `logical_gate_id` (`None`, the default), every unbound gate accepts every
    /// other unbound gate's [`ReplayToken`] and raw token (because `None == None` and raw
    /// slot-generation tokens start at `(1 << 24) | 0` on every gate).
    ///
    /// Setting `logical_gate_id: Some(id)` enforces logical gate binding across all
    /// rollback and rebind APIs: [`AdmissionHold::replay_token`] stamps `Some(id)`,
    /// [`AdmissionGate::rollback_replay_token`] and
    /// [`AdmissionGate::rebind_replay_token`] verify `token.logical_gate_id() == Some(id)`
    /// before settling or rebinding, and the unbound raw-token APIs
    /// ([`AdmissionGate::rollback_replayed_token`] and [`AdmissionGate::rebind_token`])
    /// refuse all calls (`false` / `None`).
    #[cfg_attr(feature = "serde", serde(default))]
    pub logical_gate_id: Option<u64>,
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
            logical_gate_id: None,
        }
    }
}

impl AdmissionGateConfig {
    /// Creates a default configuration pre-sized for `initial_order_capacity` concurrent
    /// live orders, accounts, instrument lines, and pending holds (**I10**).
    #[must_use]
    pub const fn with_capacities(initial_order_capacity: usize) -> Self {
        Self {
            fill_subset_semantics: FillSubsetSemantics::WorstCaseFillSubset,
            fee_treatment: FeeTreatment::RestingFeesIncluded,
            option_buyback_policy: OptionBuybackPolicy::CollateralDelta,
            cash_quantum: 1,
            enable_privileged_cap: true,
            initial_order_capacity,
            logical_gate_id: None,
        }
    }

    /// Builder helper setting `initial_order_capacity` on this configuration.
    #[must_use]
    pub const fn with_initial_order_capacity(mut self, initial_order_capacity: usize) -> Self {
        self.initial_order_capacity = initial_order_capacity;
        self
    }

    /// Builder helper setting an explicit deterministic `logical_gate_id` on this configuration.
    #[must_use]
    pub const fn with_logical_gate_id(mut self, logical_gate_id: u64) -> Self {
        self.logical_gate_id = Some(logical_gate_id);
        self
    }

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

/// Internal live committed order tracked in an intrusive per-line doubly-linked list until `release`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct LiveOrder {
    pub(super) order_id: OrderId,
    pub(super) account: AccountId,
    pub(super) acct_slot: usize,
    pub(super) line_slot: usize,
    pub(super) scope_chain: [ScopeKey; 6],
    pub(super) order: NewOrderInput,
    pub(super) remaining_lots: u64,
    pub(super) initial_qty_lots: u64,
    pub(super) reserved_cash: i128,
    pub(super) reserved_base: u128,
    pub(super) per_lot_reserved_cash: i128,
    pub(super) d_lot: i128,
    pub(super) per_lot_frag_loss: i128,
    pub(super) per_lot_fee_slack: i128,
    pub(super) sell_fee_bound: SellFeeBound,
    pub(super) initial_fee_reserve: i128,
    pub(super) initial_order_notional: u128,
    pub(super) remaining_notional: u128,
    pub(super) frag_loss_quanta: i128,
    pub(super) raw_loss_quanta: i128,
    pub(super) cash_net_quanta: i128,
    pub(super) res_excluded: bool,
    pub(super) buyback_reserved_cash: i128,
    pub(super) booked_cash_and_fees: i128,
    pub(super) initial_reserved_total: i128,
    pub(super) mark_seq: u64,
    pub(super) pending_cancel: bool,
    pub(super) pending_resize_head: Option<usize>,
    pub(super) active: bool,
    pub(super) prev_in_line: Option<usize>,
    pub(super) next_in_line: Option<usize>,
    /// The notional is not in the scope ledger: its pool had no valuation.
    pub(super) unvalued: bool,
}

impl LiveOrder {
    #[inline]
    pub(super) const fn has_pending_resize(&self) -> bool {
        self.pending_resize_head.is_some()
    }
}

/// Unsettled [`AdmissionHold`] tracked by `token` until `commit`, `try_commit`, or `rollback`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PendingHold {
    pub(super) token: u64,
    pub(super) next_gen: u64,
    pub(super) account: AccountId,
    pub(super) acct_slot: usize,
    pub(super) instrument: InstrumentId,
    pub(super) line_slot: usize,
    pub(super) kind: InstrumentKind,
    pub(super) side: Side,
    pub(super) qty_lots: u64,
    pub(super) limit_price_ticks: u128,
    pub(super) mark_price_ticks: u128,
    pub(super) index_price_ticks: u128,
    pub(super) lot_size: u128,
    pub(super) contract_num: u128,
    pub(super) contract_den: u128,
    pub(super) tick_size: u128,
    pub(super) order_notional: u128,
    pub(super) scope_chain: [ScopeKey; 6],
    pub(super) frag_loss_quanta: i128,
    pub(super) raw_loss_quanta: i128,
    pub(super) d_lot: i128,
    pub(super) per_lot_fee_slack: i128,
    pub(super) sell_fee_bound: SellFeeBound,
    pub(super) res_excluded: bool,
    pub(super) res_quanta: i128,
    pub(super) buyback_reserved_cash: i128,
    pub(super) replaces_order: Option<OrderId>,
    pub(super) delta_open_orders: u32,
    pub(super) reserved_cash: i128,
    pub(super) reserved_base: u128,
    pub(super) delta_reserved_cash: i128,
    pub(super) delta_reserved_base: u128,
    pub(super) delta_spot_res_cash: i128,
    pub(super) delta_buyback_cash: i128,
    pub(super) delta_buys: u64,
    pub(super) delta_sells: u64,
    pub(super) delta_frag_loss: i128,
    pub(super) delta_raw_loss_pos: i128,
    pub(super) delta_cash_buy: i128,
    pub(super) delta_cash_sell: i128,
    pub(super) mark_seq: u64,
    pub(super) applied_scope_notional: u128,
    pub(super) inst_lots_slots: [usize; 6],
    pub(super) in_pending_scope_ledger: bool,
    pub(super) active: bool,
    pub(super) prev_in_line: Option<usize>,
    pub(super) next_in_line: Option<usize>,
    pub(super) prev_resize_for_live: Option<usize>,
    pub(super) next_resize_for_live: Option<usize>,
    pub(super) linked_live_slot: Option<usize>,
    pub(super) unvalued: bool,
}

/// Reserves and cached margin of one `(account, pool)` bucket or isolated position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct AccountAdmissionState {
    pub(super) account: AccountId,
    pub(super) reserved_cash: i128,
    pub(super) reserved_base: u128,
    pub(super) spot_res_cash: i128,
    pub(super) committed_buyback_cash: i128,
    pub(super) pending_reserved_cash: i128,
    pub(super) pending_reserved_base: u128,
    pub(super) pending_spot_res_cash: i128,
    pub(super) pending_buyback_cash: i128,
    pub(super) pending_open_orders: u32,
    pub(super) head_line: Option<usize>,
    pub(super) head_dirty_line: Option<usize>,
    pub(super) last_line: Option<(InstrumentId, usize)>,
    pub(super) cached_total_req: i128,
    pub(super) cached_total_valid: bool,
    pub(super) non_zero_pos_count: usize,
    pub(super) eval_gen: u64,
    pub(super) last_positions_version: Option<u64>,
    pub(super) active: bool,
    /// Collateral pool of this `(account, pool)` bucket.
    pub(super) pool_idx: usize,
    /// Instrument of an isolated bucket.
    pub(super) isolated_instrument: Option<InstrumentId>,
    /// `Cross` in an isolated bucket means that it is idle.
    pub(super) margin_mode: MarginMode,
    /// Next isolated bucket of the same account.
    pub(super) next_isolated: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct AcctLineState {
    pub(super) account: AccountId,
    pub(super) acct_slot: usize,
    pub(super) instrument_id: InstrumentId,
    pub(super) kind: InstrumentKind,
    pub(super) pos_lots: i64,
    pub(super) mark_price_ticks: u128,
    pub(super) index_price_ticks: u128,
    pub(super) lot_size: u128,
    pub(super) contract_num: u128,
    pub(super) contract_den: u128,
    pub(super) resting_buys: u64,
    pub(super) resting_sells: u64,
    pub(super) resting_frag_loss: i128,
    pub(super) resting_raw_loss_pos: i128,
    pub(super) resting_cash_buy: i128,
    pub(super) resting_cash_sell: i128,
    pub(super) live_order_count: u32,
    pub(super) pending_buys: u64,
    pub(super) pending_sells: u64,
    pub(super) pending_frag_loss: i128,
    pub(super) pending_raw_loss_pos: i128,
    pub(super) pending_cash_buy: i128,
    pub(super) pending_cash_sell: i128,
    pub(super) pending_order_count: u32,
    pub(super) committed_base: u128,
    pub(super) pending_base: u128,
    pub(super) cached_req: i128,
    pub(super) cached_req_valid: bool,
    pub(super) pos_only_req: i128,
    pub(super) pos_only_req_valid: bool,
    pub(super) last_seen_gen: u64,
    pub(super) last_host_pos_mark: u128,
    pub(super) last_host_pos_index: u128,
    pub(super) last_mark_seq: u64,
    pub(super) head_order_in_line: Option<usize>,
    pub(super) head_pending_in_line: Option<usize>,
    pub(super) prev_line: Option<usize>,
    pub(super) next_line: Option<usize>,
    pub(super) prev_in_inst: Option<usize>,
    pub(super) next_in_inst: Option<usize>,
    pub(super) inst_watch: InstWatchState,
    pub(super) mark_dirty: bool,
    pub(super) prev_dirty_line: Option<usize>,
    pub(super) next_dirty_line: Option<usize>,
    pub(super) pre_registered: bool,
    pub(super) active: bool,
    pub(super) leverage: Option<Leverage>,
    /// Host position at the last admission of the line, advanced by its fills.
    pub(super) tracked_position: Option<i128>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum InstWatchState {
    #[default]
    Unlinked,
    Clean,
    Dirty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct MarkEntry {
    pub(super) mark_price_ticks: u128,
    pub(super) index_price_ticks: u128,
    pub(super) seq: u64,
    pub(super) set: bool,
    pub(super) clean_head_line: Option<usize>,
    pub(super) dirty_head_line: Option<usize>,
}

pub(super) const DEFAULT_RULE_CACHE_SETS: usize = 512;
pub(super) const RULE_CACHE_WAYS: usize = 4;
pub(super) const DEFAULT_RULE_CACHE_BODY_CAP: usize = 64;
pub(super) const RULE_BODY_NOOP: u32 = u32::MAX;

#[derive(Debug, Clone, Copy)]
#[repr(C)]
pub(super) struct RuleCacheTag {
    pub(super) ctx: RiskContext,
    pub(super) cache_gen: u64,
    pub(super) epoch: u64,
    pub(super) body_idx: u32,
    pub(super) valid: u8,
}

const _: () = assert!(core::mem::size_of::<RuleCacheTag>() <= 64);

impl Default for RuleCacheTag {
    fn default() -> Self {
        Self {
            ctx: RiskContext {
                venue: VenueId(0),
                account: AccountId(0),
                strategy: StrategyId(0),
                underlying: UnderlyingId(0),
                instrument: InstrumentId(0),
            },
            cache_gen: 0,
            epoch: 0,
            body_idx: RULE_BODY_NOOP,
            valid: 0,
        }
    }
}

/// Computes `ceil(total * rem / init)` for non-negative `total`, `0 <= rem <= init`.
#[inline]
pub(super) fn ceil_scale_i128(total: i128, rem: u64, init: u64) -> Result<i128, RejectReason> {
    if rem == 0 || total <= 0 {
        return Ok(0);
    }
    if rem >= init || init == 0 {
        return Ok(total);
    }
    let total_u = u128::try_from(total).map_err(|_| RejectReason::ArithmeticOverflow)?;
    let rem_u = u128::from(rem);
    let init_u = u128::from(init);
    let q = total_u / init_u;
    let r = total_u % init_u;
    let q_part = q
        .checked_mul(rem_u)
        .ok_or(RejectReason::ArithmeticOverflow)?;
    let r_num = r
        .checked_mul(rem_u)
        .ok_or(RejectReason::ArithmeticOverflow)?;
    let r_ceil = if r_num == 0 {
        0
    } else {
        (r_num / init_u)
            .checked_add(u128::from(r_num % init_u != 0))
            .ok_or(RejectReason::ArithmeticOverflow)?
    };
    let scaled = q_part
        .checked_add(r_ceil)
        .ok_or(RejectReason::ArithmeticOverflow)?;
    i128::try_from(scaled).map_err(|_| RejectReason::ArithmeticOverflow)
}

#[inline]
pub(super) fn scale_order_notional(initial: u128, rem: u64, init: u64) -> u128 {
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

#[inline]
pub(super) fn order_cash_signed_cq(
    cash_quantum: u128,
    side: Side,
    qty: u64,
    limit_ticks: u128,
    lot_size: u128,
    contract_num: u128,
    contract_den: u128,
) -> Result<i128, RejectReason> {
    if qty == 0 || limit_ticks == 0 {
        return Ok(0);
    }
    let raw = u128::from(qty)
        .checked_mul(limit_ticks)
        .and_then(|v| v.checked_mul(lot_size))
        .and_then(|v| v.checked_mul(contract_num))
        .ok_or(RejectReason::ArithmeticOverflow)?;
    let ceil = matches!(side, Side::Buy);
    let q = quantize_fee_quanta(raw, contract_den, cash_quantum, ceil)
        .map_err(|_| RejectReason::ArithmeticOverflow)?;
    Ok(match side {
        Side::Buy => -q,
        Side::Sell => q,
    })
}

#[inline]
pub(super) fn signed_value_cq(
    cash_quantum: u128,
    lots: i128,
    mark_ticks: u128,
    lot_size: u128,
    contract_num: u128,
    contract_den: u128,
) -> Result<i128, RejectReason> {
    if lots == 0 || mark_ticks == 0 {
        return Ok(0);
    }
    let raw = lots
        .unsigned_abs()
        .checked_mul(mark_ticks)
        .and_then(|v| v.checked_mul(lot_size))
        .and_then(|v| v.checked_mul(contract_num))
        .ok_or(RejectReason::ArithmeticOverflow)?;
    let mag = quantize_fee_quanta(raw, contract_den, cash_quantum, false)
        .map_err(|_| RejectReason::ArithmeticOverflow)?;
    if lots < 0 {
        mag.checked_neg().ok_or(RejectReason::ArithmeticOverflow)
    } else {
        Ok(mag)
    }
}
