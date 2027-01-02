//! C11 FFI bindings for [`AdmissionGate`] and [`PrivilegedCap`].
//!
//! In C ABI `0.2`, [`AdmissionGate`] evaluates additive tiered margin via [`LinearTierTable`] and
//! [`IncrementalAccountCache`] (`oracle = None`). Portfolio scenario margin `B(P, O)` and XM3-13b
//! risk-reducing evaluation are exposed separately via `risk_dense_scenario_cache_*`.

#![allow(non_camel_case_types)]

use std::collections::BTreeMap;

use risk_core::prelude::*;

use crate::error::{
    RISK_STATUS_HOLD_EXPIRED_OR_INVALID, RISK_STATUS_HOLD_TABLE_FULL, RISK_STATUS_INVALID_CONFIG,
    RISK_STATUS_INVALID_ENUM, RISK_STATUS_NULL_POINTER, RISK_STATUS_PRIVILEGED_CAP_INVALID,
    record_risk_error, risk_status_t, set_last_error_msg,
};
use crate::guard::{
    check_struct_size, decode_slice, destroy_boxed, guard_call, guard_mut, guard_ref,
    validate_out_ptr,
};
use crate::liquidation::CallbackPrices;
use crate::types::{
    RISK_COMMIT_COMMITTED, RISK_COMMIT_ROLLED_BACK_DUPLICATE_ORDER_ID,
    RISK_COMMIT_ROLLED_BACK_RESIZE_TARGET_MISSING, RISK_COMMIT_ROLLED_BACK_STALE,
    RISK_FEE_PROPORTIONAL, RISK_FEE_UNDERLYING_CAPPED, RISK_FEE_ZERO,
    RISK_FILL_SUBSET_ALL_ORDERS_FILLED, RISK_FILL_SUBSET_WORST_CASE,
    RISK_OPTION_BUYBACK_COLLATERAL_DELTA, RISK_OPTION_BUYBACK_PER_INSTRUMENT_EXEMPTION,
    RISK_OPTION_BUYBACK_STRICT_CASH, RISK_REJECT_NONE, RISK_STRICT_CASH_ALLOW_IN_REDUCE_ONLY,
    RISK_STRICT_CASH_ALLOW_PRIVILEGED_ONLY, RISK_STRICT_CASH_DENY_ALWAYS, SnapshotScopeExposure,
    SnapshotScopeView, decode_bool, decode_context, decode_fee_treatment, decode_instrument_kind,
    decode_kill_switch_mode, decode_new_order, decode_order_shape, decode_privileged_origin,
    decode_reference_quote, decode_scope_exposures_into, decode_scope_key, decode_scope_limits,
    encode_reject_reason, risk_account_snapshot_t, risk_admission_gate_config_t,
    risk_commit_outcome_t, risk_context_t, risk_fee_model_config_t, risk_hold_result_t,
    risk_hold_token_t, risk_i128_t, risk_kill_switch_mode_t, risk_linear_tier_t,
    risk_new_order_input_t, risk_order_shape_t, risk_position_entry_t, risk_privileged_origin_t,
    risk_rational_tier_t, risk_reference_quote_t, risk_replay_token_t, risk_scope_exposure_t,
    risk_scope_key_t, risk_scope_limits_t, risk_scope_order_count_t, risk_u128_t,
};

const MAX_TABLE_CAPACITY: usize = 10_000_000;
const MAX_PENDING_SLOTS: usize = (1 << 24) - 1;

/// Opaque handle wrapping an [`AdmissionGate`] with a fixed-capacity hold table and reusable scratch buffers.
pub struct risk_admission_gate_t {
    pub(crate) inner: AdmissionGate,
    pub(crate) logical_gate_id: Option<u64>,
    pub(crate) hold_slots: Vec<Option<AdmissionHold>>,
    pub(crate) max_pending_holds: usize,
    pub(crate) active_holds: usize,
    pub(crate) scope_shadow: BTreeMap<ScopeKey, ScopeLimits>,
    pub(crate) scratch_positions: Vec<PositionEntry>,
    pub(crate) scratch_isolated: Vec<(InstrumentId, IsolatedMargin)>,
    pub(crate) scratch_scopes: Vec<SnapshotScopeExposure>,
    pub(crate) scratch_reconcile: Vec<(ScopeKey, u32)>,
    pub(crate) poisoned: bool,
}

/// Opaque capability handle wrapping a [`PrivilegedCap`] bound to its issuing gate.
pub struct risk_privileged_cap_t {
    pub(crate) inner: PrivilegedCap,
    pub(crate) gate_id: u64,
}

pub(crate) enum DecodedFeeModel {
    Zero(ZeroFeeModel),
    Proportional(ProportionalFeeModel),
    UnderlyingCapped(UnderlyingCappedFeeModel),
}

impl FeeModel for DecodedFeeModel {
    fn max_fee_order(
        &self,
        instrument: InstrumentId,
        side: Side,
        price_ticks: u128,
        qty_lots: u64,
        index_ticks: u128,
    ) -> Result<i128, RiskError> {
        match self {
            Self::Zero(m) => m.max_fee_order(instrument, side, price_ticks, qty_lots, index_ticks),
            Self::Proportional(m) => {
                m.max_fee_order(instrument, side, price_ticks, qty_lots, index_ticks)
            }
            Self::UnderlyingCapped(m) => {
                m.max_fee_order(instrument, side, price_ticks, qty_lots, index_ticks)
            }
        }
    }

    fn max_fee_per_lot_index_independent(
        &self,
        instrument: InstrumentId,
        side: Side,
        price_ticks: u128,
    ) -> Result<i128, RiskError> {
        match self {
            Self::Zero(m) => m.max_fee_per_lot_index_independent(instrument, side, price_ticks),
            Self::Proportional(m) => {
                m.max_fee_per_lot_index_independent(instrument, side, price_ticks)
            }
            Self::UnderlyingCapped(m) => {
                m.max_fee_per_lot_index_independent(instrument, side, price_ticks)
            }
        }
    }

    fn max_fee_per_lot_at_index(
        &self,
        instrument: InstrumentId,
        side: Side,
        price_ticks: u128,
        index_ticks: u128,
    ) -> Result<i128, RiskError> {
        match self {
            Self::Zero(m) => m.max_fee_per_lot_at_index(instrument, side, price_ticks, index_ticks),
            Self::Proportional(m) => {
                m.max_fee_per_lot_at_index(instrument, side, price_ticks, index_ticks)
            }
            Self::UnderlyingCapped(m) => {
                m.max_fee_per_lot_at_index(instrument, side, price_ticks, index_ticks)
            }
        }
    }

    fn sell_fee_bound(&self, instrument: InstrumentId) -> SellFeeBound {
        match self {
            Self::Zero(m) => m.sell_fee_bound(instrument),
            Self::Proportional(m) => m.sell_fee_bound(instrument),
            Self::UnderlyingCapped(m) => m.sell_fee_bound(instrument),
        }
    }

    fn certified_max_loss_plus_fee_per_lot(
        &self,
        instrument: InstrumentId,
        side: Side,
        limit_ticks: u128,
        mark_ticks: u128,
        index_ticks: u128,
    ) -> Result<Option<i128>, RiskError> {
        match self {
            Self::Zero(m) => m.certified_max_loss_plus_fee_per_lot(
                instrument,
                side,
                limit_ticks,
                mark_ticks,
                index_ticks,
            ),
            Self::Proportional(m) => m.certified_max_loss_plus_fee_per_lot(
                instrument,
                side,
                limit_ticks,
                mark_ticks,
                index_ticks,
            ),
            Self::UnderlyingCapped(m) => m.certified_max_loss_plus_fee_per_lot(
                instrument,
                side,
                limit_ticks,
                mark_ticks,
                index_ticks,
            ),
        }
    }

    fn schedule_identity(&self) -> Option<FeeScheduleIdentity> {
        match self {
            Self::Zero(m) => m.schedule_identity(),
            Self::Proportional(m) => m.schedule_identity(),
            Self::UnderlyingCapped(m) => m.schedule_identity(),
        }
    }
}

pub(crate) struct SnapshotAccountView<'a> {
    pub(crate) cash_quanta: i128,
    pub(crate) collateral_quanta: i128,
    pub(crate) base_quanta: i128,
    pub(crate) positions: &'a [PositionEntry],
    pub(crate) pool: PoolId,
    pub(crate) isolated: &'a [(InstrumentId, IsolatedMargin)],
    pub(crate) prices: Option<CallbackPrices>,
}

impl SnapshotAccountView<'_> {
    fn position(&self, instrument: InstrumentId) -> Option<&PositionEntry> {
        let isolated = self
            .isolated
            .iter()
            .filter(|(id, _)| *id == instrument)
            .filter_map(|(_, m)| m.position.as_ref());
        self.positions
            .iter()
            .filter(|p| p.instrument_id == instrument)
            .chain(isolated)
            .next()
    }

    /// The snapshot carries one pool: figures of any other are an error.
    fn for_pool<T>(&self, pool: PoolId, value: T) -> Result<T, RiskError> {
        if pool == self.pool {
            Ok(value)
        } else {
            Err(RiskError::InvalidInput(
                "account snapshot is for another collateral pool",
            ))
        }
    }
}

impl AccountExposureView for SnapshotAccountView<'_> {
    fn cash_quanta(&self, _account: AccountId) -> Result<i128, RiskError> {
        Ok(self.cash_quanta)
    }

    fn collateral_quanta(&self, _account: AccountId) -> Result<i128, RiskError> {
        Ok(self.collateral_quanta)
    }

    fn base_quanta(&self, _account: AccountId, _asset: u64) -> Result<i128, RiskError> {
        Ok(self.base_quanta)
    }

    fn position_lots(
        &self,
        _account: AccountId,
        instrument: InstrumentId,
    ) -> Result<i64, RiskError> {
        Ok(self.position(instrument).map_or(0, |p| p.position_lots))
    }

    fn basis_quanta(
        &self,
        _account: AccountId,
        instrument: InstrumentId,
    ) -> Result<i128, RiskError> {
        Ok(self.position(instrument).map_or(0, |p| p.basis_quanta))
    }

    fn open_positions(&self, _account: AccountId) -> Result<&[PositionEntry], RiskError> {
        Ok(self.positions)
    }

    fn pool_cash_quanta(&self, _account: AccountId, pool: PoolId) -> Result<i128, RiskError> {
        self.for_pool(pool, self.cash_quanta)
    }

    fn pool_collateral_quanta(&self, _account: AccountId, pool: PoolId) -> Result<i128, RiskError> {
        self.for_pool(pool, self.collateral_quanta)
    }

    fn pool_open_positions(
        &self,
        _account: AccountId,
        pool: PoolId,
    ) -> Result<&[PositionEntry], RiskError> {
        self.for_pool(pool, self.positions)
    }

    fn isolated_margin(
        &self,
        _account: AccountId,
        instrument: InstrumentId,
    ) -> Result<IsolatedMargin, RiskError> {
        let mut rows = self.isolated.iter().filter(|(id, _)| *id == instrument);
        match (rows.next(), rows.next()) {
            (Some((_, margin)), None) => Ok(*margin),
            _ => Err(RiskError::InvalidInput(
                "account snapshot needs one row for the isolated instrument",
            )),
        }
    }

    fn liquidation_prices(&self) -> Option<&dyn LiquidationPriceSource> {
        self.prices.as_ref().map(|p| p as _)
    }
}

pub(crate) fn decode_fee_model(
    cfg: &risk_fee_model_config_t,
) -> Result<DecodedFeeModel, risk_status_t> {
    check_struct_size::<risk_fee_model_config_t>(cfg.struct_size)?;
    let truncate = decode_bool(cfg.truncate_whole_order)?;
    match cfg.kind {
        RISK_FEE_ZERO => Ok(DecodedFeeModel::Zero(ZeroFeeModel)),
        RISK_FEE_PROPORTIONAL => {
            let model = ProportionalFeeModel {
                max_rate_bps: cfg.rate_bps,
                flat_per_fill_quanta: cfg.flat_per_fill_quanta.to_u128(),
                lot_size: cfg.lot_size.to_u128(),
                contract_num: cfg.contract_num.to_u128(),
                contract_den: cfg.contract_den.to_u128(),
                cash_quantum: cfg.cash_quantum.to_u128(),
                truncate_whole_order: truncate,
            };
            if model.max_rate_bps > 10_000
                || model.lot_size == 0
                || model.contract_num == 0
                || model.contract_den == 0
                || model.cash_quantum == 0
            {
                return Err(set_last_error_msg(
                    RISK_STATUS_INVALID_CONFIG,
                    "invalid proportional fee schedule parameters",
                ));
            }
            Ok(DecodedFeeModel::Proportional(model))
        }
        RISK_FEE_UNDERLYING_CAPPED => {
            let model = UnderlyingCappedFeeModel {
                rate_bps: cfg.rate_bps,
                cap_bps: cfg.cap_bps,
                flat_per_fill_quanta: cfg.flat_per_fill_quanta.to_u128(),
                lot_size: cfg.lot_size.to_u128(),
                contract_num: cfg.contract_num.to_u128(),
                contract_den: cfg.contract_den.to_u128(),
                cash_quantum: cfg.cash_quantum.to_u128(),
                truncate_whole_order: truncate,
            };
            if model.rate_bps > 10_000
                || model.cap_bps > 10_000
                || model.lot_size == 0
                || model.contract_num == 0
                || model.contract_den == 0
                || model.cash_quantum == 0
            {
                return Err(set_last_error_msg(
                    RISK_STATUS_INVALID_CONFIG,
                    "invalid underlying-capped fee schedule parameters",
                ));
            }
            Ok(DecodedFeeModel::UnderlyingCapped(model))
        }
        _ => Err(RISK_STATUS_INVALID_ENUM),
    }
}

pub(crate) fn decode_position(p: &risk_position_entry_t) -> Result<PositionEntry, risk_status_t> {
    Ok(PositionEntry {
        instrument_id: InstrumentId(p.instrument_id),
        kind: decode_instrument_kind(p.kind)?,
        position_lots: p.position_lots,
        basis_quanta: p.basis_quanta.to_i128(),
        mark_price_ticks: p.mark_price_ticks.to_u128(),
        index_price_ticks: p.index_price_ticks.to_u128(),
        lot_size: p.lot_size.to_u128(),
        contract_num: p.contract_num.to_u128(),
        contract_den: p.contract_den.to_u128(),
        tick_size: p.tick_size.to_u128(),
    })
}

/// Decodes `snap` into a view over the scratch buffers and its optional positions version.
///
/// # Safety
/// `snap` must be null or valid for reads, and its `positions` and `isolated` slices valid for
/// their lengths. Its `liquidation_price` must be `NULL` or safe to call with
/// `liquidation_user_data` while the view is in use.
pub(crate) unsafe fn decode_account_snapshot<'a>(
    snap: *const risk_account_snapshot_t,
    positions: &'a mut Vec<PositionEntry>,
    isolated: &'a mut Vec<(InstrumentId, IsolatedMargin)>,
) -> Result<(SnapshotAccountView<'a>, Option<u64>), risk_status_t> {
    if snap.is_null() {
        return Err(RISK_STATUS_NULL_POINTER);
    }
    // SAFETY: `snap` is non-null; caller guarantees it is valid for reads.
    let snap = unsafe { &*snap };
    check_struct_size::<risk_account_snapshot_t>(snap.struct_size)?;
    let positions_version = if decode_bool(snap.has_positions_version)? {
        Some(snap.positions_version)
    } else {
        None
    };
    positions.clear();
    // SAFETY: Caller guarantees `snap.positions` is valid for `snap.positions_len` reads.
    let raw_pos = unsafe { decode_slice(snap.positions, snap.positions_len)? };
    positions.reserve(raw_pos.len());
    for p in raw_pos {
        positions.push(decode_position(p)?);
    }
    isolated.clear();
    // SAFETY: Caller guarantees `snap.isolated` is valid for `snap.isolated_len` reads.
    let raw_isolated = unsafe { decode_slice(snap.isolated, snap.isolated_len)? };
    isolated.reserve(raw_isolated.len());
    for row in raw_isolated {
        let position = if decode_bool(row.has_position)? {
            Some(decode_position(&row.position)?)
        } else {
            None
        };
        isolated.push((
            InstrumentId(row.instrument_id),
            IsolatedMargin {
                collateral_quanta: row.collateral_quanta.to_i128(),
                position,
            },
        ));
    }
    let view = SnapshotAccountView {
        cash_quanta: snap.cash_quanta.to_i128(),
        collateral_quanta: snap.collateral_quanta.to_i128(),
        base_quanta: snap.base_quanta.to_i128(),
        positions,
        pool: PoolId(snap.pool_id),
        isolated,
        // SAFETY: Caller guarantees that the callback is safe to call with its user data.
        prices: unsafe { CallbackPrices::new(snap.liquidation_price, snap.liquidation_user_data) },
    };
    Ok((view, positions_version))
}

fn decode_gate_config(
    cfg: &risk_admission_gate_config_t,
) -> Result<(AdmissionGateConfig, usize), risk_status_t> {
    check_struct_size::<risk_admission_gate_config_t>(cfg.struct_size)?;
    let fill_subset_semantics = match cfg.fill_subset_semantics {
        RISK_FILL_SUBSET_WORST_CASE => FillSubsetSemantics::WorstCaseFillSubset,
        RISK_FILL_SUBSET_ALL_ORDERS_FILLED => FillSubsetSemantics::AllOrdersFilled,
        _ => return Err(RISK_STATUS_INVALID_ENUM),
    };
    let fee_treatment = decode_fee_treatment(cfg.fee_treatment)?;
    let strict_cash_default = match cfg.strict_cash_default_policy {
        RISK_STRICT_CASH_ALLOW_PRIVILEGED_ONLY => StrictCashDefaultPolicy::AllowPrivilegedOnly,
        RISK_STRICT_CASH_ALLOW_IN_REDUCE_ONLY => StrictCashDefaultPolicy::AllowInReduceOnly,
        RISK_STRICT_CASH_DENY_ALWAYS => StrictCashDefaultPolicy::DenyAlways,
        _ => return Err(RISK_STATUS_INVALID_ENUM),
    };
    let option_buyback_policy = match cfg.option_buyback_policy {
        RISK_OPTION_BUYBACK_COLLATERAL_DELTA => OptionBuybackPolicy::CollateralDelta,
        RISK_OPTION_BUYBACK_STRICT_CASH => OptionBuybackPolicy::StrictCash(strict_cash_default),
        RISK_OPTION_BUYBACK_PER_INSTRUMENT_EXEMPTION => OptionBuybackPolicy::PerInstrumentExemption,
        _ => return Err(RISK_STATUS_INVALID_ENUM),
    };
    let enable_privileged_cap = decode_bool(cfg.enable_privileged_cap)?;
    let logical_gate_id = if decode_bool(cfg.has_logical_gate_id)? {
        Some(cfg.logical_gate_id)
    } else {
        None
    };
    if cfg.accounts_capacity > MAX_TABLE_CAPACITY
        || cfg.lines_capacity > MAX_TABLE_CAPACITY
        || cfg.orders_capacity > MAX_TABLE_CAPACITY
        || cfg.pending_holds_capacity > MAX_PENDING_SLOTS
    {
        return Err(set_last_error_msg(
            RISK_STATUS_INVALID_CONFIG,
            "admission gate capacity exceeds maximum bounds",
        ));
    }
    let core_cfg = AdmissionGateConfig {
        fill_subset_semantics,
        fee_treatment,
        option_buyback_policy,
        cash_quantum: cfg.cash_quantum.to_u128(),
        enable_privileged_cap,
        initial_order_capacity: cfg.orders_capacity,
        logical_gate_id,
    };
    Ok((core_cfg, cfg.pending_holds_capacity))
}

pub(crate) fn decode_tier_table(
    tiers: &[risk_linear_tier_t],
    cash_quantum: u128,
) -> Result<LinearTierTable, risk_status_t> {
    let tiers = tiers
        .iter()
        .map(|t| LinearMarginTier {
            floor_notional: t.floor_notional.to_u128(),
            im_bps: t.im_bps,
            mm_bps: t.mm_bps,
        })
        .collect();
    LinearTierTable::new(tiers, cash_quantum).map_err(|e| record_risk_error(&e))
}

pub(crate) fn decode_rational_tier_table(
    tiers: &[risk_rational_tier_t],
    cash_quantum: u128,
) -> Result<LinearTierTable, risk_status_t> {
    tiers
        .iter()
        .map(|t| {
            Ok(RationalMarginTier {
                floor_notional: t.floor_notional.to_u128(),
                initial_rate: MarginRate::new(t.im_num, t.im_den)?,
                maintenance_rate: MarginRate::new(t.mm_num, t.mm_den)?,
            })
        })
        .collect::<Result<Vec<_>, RiskError>>()
        .and_then(|tiers| LinearTierTable::from_rational(tiers, cash_quantum))
        .map_err(|e| record_risk_error(&e))
}

fn encode_replay_token(tok: ReplayToken) -> risk_replay_token_t {
    match tok.logical_gate_id() {
        Some(id) => risk_replay_token_t {
            has_logical_gate_id: 1,
            _pad: [0; 7],
            logical_gate_id: id,
            raw_token: tok.raw_token(),
        },
        None => risk_replay_token_t {
            has_logical_gate_id: 0,
            _pad: [0; 7],
            logical_gate_id: 0,
            raw_token: tok.raw_token(),
        },
    }
}

fn decode_replay_token(tok: risk_replay_token_t) -> Result<ReplayToken, risk_status_t> {
    let logical = if decode_bool(tok.has_logical_gate_id)? {
        Some(tok.logical_gate_id)
    } else {
        None
    };
    Ok(ReplayToken::from_parts(logical, tok.raw_token))
}

fn write_hold_approved(out: &mut risk_hold_result_t, hold: &AdmissionHold, is_resize: bool) {
    let ht = hold.token();
    let rt = hold.replay_token();
    out.approved = 1;
    out.is_resize = u8::from(is_resize);
    out._pad = [0; 2];
    out.reject_reason = RISK_REJECT_NONE;
    out._pad2 = 0;
    out.hold_token = risk_hold_token_t {
        gate_id: ht.gate_id(),
        raw_token: ht.raw_token(),
    };
    out.replay_token = encode_replay_token(rt);
    out.reserved_cash = risk_i128_t::from_i128(hold.reserved_cash());
    out.reserved_base = risk_u128_t::from_u128(hold.reserved_base());
}

fn write_hold_rejected(out: &mut risk_hold_result_t, reason: RejectReason, is_resize: bool) {
    out.approved = 0;
    out.is_resize = u8::from(is_resize);
    out._pad = [0; 2];
    out.reject_reason = encode_reject_reason(reason);
    out._pad2 = 0;
    out.hold_token = risk_hold_token_t::default();
    out.replay_token = risk_replay_token_t::default();
    out.reserved_cash = risk_i128_t::default();
    out.reserved_base = risk_u128_t::default();
}

const fn encode_commit_outcome(outcome: CommitOutcome) -> risk_commit_outcome_t {
    match outcome {
        CommitOutcome::Committed => RISK_COMMIT_COMMITTED,
        CommitOutcome::RolledBackStale => RISK_COMMIT_ROLLED_BACK_STALE,
        CommitOutcome::RolledBackResizeTargetMissing => {
            RISK_COMMIT_ROLLED_BACK_RESIZE_TARGET_MISSING
        }
        CommitOutcome::RolledBackDuplicateOrderId => RISK_COMMIT_ROLLED_BACK_DUPLICATE_ORDER_ID,
    }
}

fn store_hold(
    inner: &mut AdmissionGate,
    hold_slots: &mut [Option<AdmissionHold>],
    active_holds: &mut usize,
    hold: AdmissionHold,
    out_ref: &mut risk_hold_result_t,
    is_resize: bool,
) -> Result<(), risk_status_t> {
    let pslot = (hold.raw_token() & 0x00FF_FFFF) as usize;
    if pslot >= hold_slots.len() || hold_slots[pslot].is_some() {
        inner.rollback(hold);
        return Err(RISK_STATUS_HOLD_TABLE_FULL);
    }
    write_hold_approved(out_ref, &hold, is_resize);
    hold_slots[pslot] = Some(hold);
    *active_holds += 1;
    Ok(())
}

/// Creates a new [`risk_admission_gate_t`] and optional [`risk_privileged_cap_t`].
///
/// - When `cfg->enable_privileged_cap == 1`, `out_priv_cap` MUST be non-NULL.
/// - When `cfg->enable_privileged_cap == 0`, `out_priv_cap` may be `NULL` (if non-NULL, set to `NULL`).
///
/// # Safety
/// `cfg`, `out_gate`, and (if `enable_privileged_cap == 1`) `out_priv_cap` must be valid pointers;
/// `tiers` must be valid for `tiers_len` elements when `tiers_len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_create(
    cfg: *const risk_admission_gate_config_t,
    tiers: *const risk_linear_tier_t,
    tiers_len: usize,
    out_gate: *mut *mut risk_admission_gate_t,
    out_priv_cap: *mut *mut risk_privileged_cap_t,
) -> risk_status_t {
    // SAFETY: The caller contract of this function covers every pointer used here.
    unsafe {
        create_gate(cfg, out_gate, out_priv_cap, |cash_quantum| {
            decode_tier_table(decode_slice(tiers, tiers_len)?, cash_quantum)
        })
    }
}

/// Creates a gate like [`risk_admission_gate_create`], from tiers with exact fractional rates
/// such as `1/15` and `1/30`.
///
/// Returns `RISK_STATUS_INVALID_CONFIG` if a rate is outside `(0, 1]`, if a tier invariant fails,
/// or if the common denominator of the rates exceeds `10^12`.
///
/// # Safety
/// Same contract as [`risk_admission_gate_create`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_create_rational(
    cfg: *const risk_admission_gate_config_t,
    tiers: *const risk_rational_tier_t,
    tiers_len: usize,
    out_gate: *mut *mut risk_admission_gate_t,
    out_priv_cap: *mut *mut risk_privileged_cap_t,
) -> risk_status_t {
    // SAFETY: The caller contract of this function covers every pointer used here.
    unsafe {
        create_gate(cfg, out_gate, out_priv_cap, |cash_quantum| {
            decode_rational_tier_table(decode_slice(tiers, tiers_len)?, cash_quantum)
        })
    }
}

/// Fills `out` with the exact rates of a tier defined by a maximum leverage
/// (`leverage_num / leverage_den`, at least `1`) and the fraction of the initial rate required as
/// maintenance. Leverage `15/1` and fraction `1/2` give `1/15` and `1/30`.
///
/// # Safety
/// `out` must be valid for writes when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_rational_tier_from_leverage(
    floor_notional: risk_u128_t,
    leverage_num: u64,
    leverage_den: u64,
    maintenance_fraction_num: u64,
    maintenance_fraction_den: u64,
    out: *mut risk_rational_tier_t,
) -> risk_status_t {
    guard_call(|| {
        // SAFETY: Caller guarantees `out` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out)? };
        let tier = Leverage::new(leverage_num, leverage_den)
            .and_then(|leverage| {
                let fraction = MarginRate::new(maintenance_fraction_num, maintenance_fraction_den)?;
                RationalMarginTier::from_max_leverage(floor_notional.to_u128(), leverage, fraction)
            })
            .map_err(|e| record_risk_error(&e))?;
        *out_ref = risk_rational_tier_t {
            floor_notional,
            im_num: tier.initial_rate.num(),
            im_den: tier.initial_rate.den(),
            mm_num: tier.maintenance_rate.num(),
            mm_den: tier.maintenance_rate.den(),
        };
        Ok(())
    })
}

/// Shared constructor: validates the configuration and the outputs, then builds the tier table.
///
/// # Safety
/// `cfg`, `out_gate`, and `out_priv_cap` must each be null or valid for their access.
unsafe fn create_gate(
    cfg: *const risk_admission_gate_config_t,
    out_gate: *mut *mut risk_admission_gate_t,
    out_priv_cap: *mut *mut risk_privileged_cap_t,
    build_table: impl FnOnce(u128) -> Result<LinearTierTable, risk_status_t>,
) -> risk_status_t {
    guard_call(|| {
        if cfg.is_null() {
            return Err(RISK_STATUS_NULL_POINTER);
        }
        // SAFETY: Caller guarantees `out_gate` is writable when non-null.
        let out_gate_ref = unsafe { validate_out_ptr(out_gate)? };
        // SAFETY: `cfg` is non-null and valid for reads.
        let raw_cfg = unsafe { &*cfg };
        let (core_cfg, pending_cap) = decode_gate_config(raw_cfg)?;

        let out_cap_ref = if core_cfg.enable_privileged_cap {
            // SAFETY: Caller guarantees `out_priv_cap` is writable when non-null.
            let r = unsafe { validate_out_ptr(out_priv_cap)? };
            *r = core::ptr::null_mut();
            Some(r)
        } else {
            if !out_priv_cap.is_null() {
                // SAFETY: Caller guarantees `out_priv_cap` is writable when non-null.
                let r = unsafe { validate_out_ptr(out_priv_cap)? };
                *r = core::ptr::null_mut();
            }
            None
        };

        let table = build_table(core_cfg.cash_quantum)?;

        let (inner, cap_opt) = AdmissionGate::with_capacities(
            core_cfg,
            table,
            raw_cfg.accounts_capacity,
            raw_cfg.lines_capacity,
            raw_cfg.orders_capacity,
            pending_cap,
        )
        .map_err(|e| record_risk_error(&e))?;

        let mut hold_slots = Vec::with_capacity(pending_cap);
        hold_slots.resize_with(pending_cap, || None);

        let gate_id = inner.gate_id();
        let boxed_gate = Box::new(risk_admission_gate_t {
            inner,
            logical_gate_id: core_cfg.logical_gate_id,
            hold_slots,
            max_pending_holds: pending_cap,
            active_holds: 0,
            scope_shadow: BTreeMap::new(),
            scratch_positions: Vec::with_capacity(16),
            scratch_isolated: Vec::with_capacity(4),
            scratch_scopes: Vec::with_capacity(6),
            scratch_reconcile: Vec::with_capacity(8),
            poisoned: false,
        });
        *out_gate_ref = Box::into_raw(boxed_gate);

        if let (Some(out_cap), Some(cap)) = (out_cap_ref, cap_opt) {
            *out_cap = Box::into_raw(Box::new(risk_privileged_cap_t {
                inner: cap,
                gate_id,
            }));
        }
        Ok(())
    })
}

/// Destroys a [`risk_admission_gate_t`] handle.
///
/// On a healthy gate, all active pending holds in the FFI table are explicitly rolled back.
/// On a poisoned gate, unfinalized holds are forgotten without running `Drop` / rollback.
/// Passing `NULL` is a safe no-op.
///
/// # Safety
/// `gate` must be `NULL` or a pointer returned by [`risk_admission_gate_create`] not yet destroyed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_destroy(gate: *mut risk_admission_gate_t) {
    if gate.is_null() {
        return;
    }
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `gate` is non-null and owned from `Box::into_raw`.
        let mut boxed = unsafe { Box::from_raw(gate) };
        if boxed.poisoned {
            for slot in &mut boxed.hold_slots {
                if let Some(hold) = slot.take() {
                    core::mem::forget(hold);
                }
            }
        } else {
            for slot in &mut boxed.hold_slots {
                if let Some(hold) = slot.take() {
                    boxed.inner.rollback(hold);
                }
            }
        }
        drop(boxed);
    }));
}

/// Destroys a [`risk_privileged_cap_t`] handle. Passing `NULL` is a safe no-op.
///
/// # Safety
/// `cap` must be `NULL` or a pointer returned by [`risk_admission_gate_create`] not yet destroyed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_privileged_cap_destroy(cap: *mut risk_privileged_cap_t) {
    // SAFETY: Caller passes ownership from `risk_admission_gate_create` or NULL.
    unsafe { destroy_boxed(cap) };
}

/// Returns the process-local unique `gate_id` of `gate`.
///
/// # Safety
/// `gate` and `out_gate_id` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_id(
    gate: *const risk_admission_gate_t,
    out_gate_id: *mut u64,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle.
    let g = unsafe { &*gate };
    guard_ref(g.poisoned, || {
        // SAFETY: Caller guarantees `out_gate_id` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_gate_id)? };
        *out_ref = g.inner.gate_id();
        Ok(())
    })
}

/// Returns the number of currently active unsettled holds in the FFI hold table.
///
/// # Safety
/// `gate` and `out_count` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_active_holds(
    gate: *const risk_admission_gate_t,
    out_count: *mut usize,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle.
    let g = unsafe { &*gate };
    guard_ref(g.poisoned, || {
        // SAFETY: Caller guarantees `out_count` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_count)? };
        *out_ref = g.active_holds;
        Ok(())
    })
}

/// Sets full hierarchical limits for `scope` on `gate`'s embedded hierarchy.
///
/// # Safety
/// `gate` and `limits` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_set_scope_limits(
    gate: *mut risk_admission_gate_t,
    scope: risk_scope_key_t,
    limits: *const risk_scope_limits_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        if limits.is_null() {
            return Err(RISK_STATUS_NULL_POINTER);
        }
        let scope_key = decode_scope_key(scope)?;
        // SAFETY: `limits` is non-null and valid for reads.
        let parsed = decode_scope_limits(unsafe { &*limits })?;
        g.inner
            .hierarchy_mut()
            .set_scope_limits(scope_key, parsed)
            .map_err(|e| record_risk_error(&e))?;
        g.scope_shadow.insert(scope_key, parsed);
        Ok(())
    })
}

/// Sets only the kill-switch `mode` for `scope` on `gate`, preserving any existing limits.
///
/// # Safety
/// `gate` must be a valid non-null handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_set_scope_mode(
    gate: *mut risk_admission_gate_t,
    scope: risk_scope_key_t,
    mode: risk_kill_switch_mode_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        let scope_key = decode_scope_key(scope)?;
        let kill_switch = decode_kill_switch_mode(mode)?;
        let mut limits = g.scope_shadow.get(&scope_key).copied().unwrap_or_default();
        limits.kill_switch = kill_switch;
        g.inner
            .hierarchy_mut()
            .set_scope_limits(scope_key, limits)
            .map_err(|e| record_risk_error(&e))?;
        g.scope_shadow.insert(scope_key, limits);
        Ok(())
    })
}

/// Pre-registers `(account, scope_chain)` entries so hot-path checks/commits perform 0 allocations.
///
/// # Safety
/// `gate` and `ctx` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_pre_register(
    gate: *mut risk_admission_gate_t,
    ctx: *const risk_context_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        if ctx.is_null() {
            return Err(RISK_STATUS_NULL_POINTER);
        }
        // SAFETY: `ctx` is non-null and valid for reads.
        let core_ctx = decode_context(unsafe { &*ctx })?;
        g.inner
            .pre_register(core_ctx.account, &core_ctx.scope_chain());
        Ok(())
    })
}

/// Updates the gate's observed mark and index prices for `instrument_id`.
///
/// # Safety
/// `gate` must be a valid non-null handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_update_mark(
    gate: *mut risk_admission_gate_t,
    instrument_id: u64,
    mark_price_ticks: risk_u128_t,
    index_price_ticks: risk_u128_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        g.inner.update_mark(
            InstrumentId(instrument_id),
            mark_price_ticks.to_u128(),
            index_price_ticks.to_u128(),
        );
        Ok(())
    })
}

/// Reserves collateral and risk limits for a candidate new order.
///
/// Returns `RISK_STATUS_HOLD_TABLE_FULL` (with zero side effects) if the fixed hold table is full.
/// Domain rejections populate `out_result->approved = 0` and return `RISK_STATUS_OK`.
/// Caller must set `out_result->struct_size = sizeof(risk_hold_result_t)` before calling.
///
/// # Safety
/// Required pointers must be valid and aligned; `quote_opt` may be `NULL`;
/// `(scope_exposures, scope_exposures_len)` may be `(NULL, 0)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_reserve(
    gate: *mut risk_admission_gate_t,
    ctx: *const risk_context_t,
    order: *const risk_new_order_input_t,
    account_snapshot: *const risk_account_snapshot_t,
    scope_exposures: *const risk_scope_exposure_t,
    scope_exposures_len: usize,
    fee_model: *const risk_fee_model_config_t,
    quote_opt: *const risk_reference_quote_t,
    now_ns: u64,
    out_result: *mut risk_hold_result_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        if ctx.is_null() || order.is_null() || account_snapshot.is_null() || fee_model.is_null() {
            return Err(RISK_STATUS_NULL_POINTER);
        }
        // SAFETY: Caller guarantees `out_result` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_result)? };
        check_struct_size::<risk_hold_result_t>(out_ref.struct_size)?;

        // SAFETY: Non-null pointers are valid for reads.
        let core_ctx = decode_context(unsafe { &*ctx })?;
        // SAFETY: `order` is non-null and valid for reads.
        let core_order = decode_new_order(unsafe { &*order })?;
        // SAFETY: `fee_model` is non-null and valid for reads.
        let core_fee = decode_fee_model(unsafe { &*fee_model })?;
        let core_quote = if quote_opt.is_null() {
            None
        } else {
            // SAFETY: `quote_opt` is non-null and valid for reads.
            Some(decode_reference_quote(unsafe { &*quote_opt })?)
        };
        // SAFETY: `account_snapshot` is non-null and its slices are valid.
        let (acct_view, pos_ver) = unsafe {
            decode_account_snapshot(
                account_snapshot,
                &mut g.scratch_positions,
                &mut g.scratch_isolated,
            )?
        };
        // SAFETY: `scope_exposures` is valid for `scope_exposures_len` elements.
        unsafe {
            decode_scope_exposures_into(
                scope_exposures,
                scope_exposures_len,
                &mut g.scratch_scopes,
            )?;
        }

        if g.active_holds >= g.max_pending_holds {
            return Err(RISK_STATUS_HOLD_TABLE_FULL);
        }

        let scope_view = SnapshotScopeView {
            entries: &g.scratch_scopes,
        };

        let res = match pos_ver {
            Some(ver) => g.inner.reserve_with_positions_version(
                &core_ctx,
                &core_order,
                &acct_view,
                &scope_view,
                &core_fee,
                None,
                core_quote.as_ref(),
                TimestampNs(now_ns),
                ver,
            ),
            None => g.inner.reserve(
                &core_ctx,
                &core_order,
                &acct_view,
                &scope_view,
                &core_fee,
                None,
                core_quote.as_ref(),
                TimestampNs(now_ns),
            ),
        };

        match res {
            Ok(hold) => store_hold(
                &mut g.inner,
                &mut g.hold_slots,
                &mut g.active_holds,
                hold,
                out_ref,
                false,
            ),
            Err(reason) => {
                write_hold_rejected(out_ref, reason, false);
                Ok(())
            }
        }
    })
}

/// Evaluates an in-flight replace/resize from `old_shape` to `new_shape` on live `order_id`.
///
/// Returns `RISK_STATUS_HOLD_TABLE_FULL` (with zero side effects — original order untouched)
/// if the fixed hold table is full.
///
/// # Safety
/// Required pointers must be valid and aligned; `quote_opt` may be `NULL`;
/// `(scope_exposures, scope_exposures_len)` may be `(NULL, 0)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_resize(
    gate: *mut risk_admission_gate_t,
    ctx: *const risk_context_t,
    order_id: u64,
    old_shape: *const risk_order_shape_t,
    new_shape: *const risk_order_shape_t,
    account_snapshot: *const risk_account_snapshot_t,
    scope_exposures: *const risk_scope_exposure_t,
    scope_exposures_len: usize,
    fee_model: *const risk_fee_model_config_t,
    quote_opt: *const risk_reference_quote_t,
    now_ns: u64,
    out_result: *mut risk_hold_result_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        if ctx.is_null()
            || old_shape.is_null()
            || new_shape.is_null()
            || account_snapshot.is_null()
            || fee_model.is_null()
        {
            return Err(RISK_STATUS_NULL_POINTER);
        }
        // SAFETY: Caller guarantees `out_result` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_result)? };
        check_struct_size::<risk_hold_result_t>(out_ref.struct_size)?;

        // SAFETY: Non-null pointers are valid for reads.
        let core_ctx = decode_context(unsafe { &*ctx })?;
        // SAFETY: `old_shape` is non-null and valid for reads.
        let raw_old = unsafe { &*old_shape };
        let core_old = decode_order_shape(raw_old)?;
        // SAFETY: `new_shape` is non-null and valid for reads.
        let raw_new = unsafe { &*new_shape };
        let core_new = decode_order_shape(raw_new)?;
        // SAFETY: `fee_model` is non-null and valid for reads.
        let core_fee = decode_fee_model(unsafe { &*fee_model })?;
        let core_quote = if quote_opt.is_null() {
            None
        } else {
            // SAFETY: `quote_opt` is non-null and valid for reads.
            Some(decode_reference_quote(unsafe { &*quote_opt })?)
        };
        // SAFETY: `account_snapshot` is non-null and its slices are valid.
        let (acct_view, pos_ver) = unsafe {
            decode_account_snapshot(
                account_snapshot,
                &mut g.scratch_positions,
                &mut g.scratch_isolated,
            )?
        };
        // SAFETY: `scope_exposures` is valid for `scope_exposures_len` elements.
        unsafe {
            decode_scope_exposures_into(
                scope_exposures,
                scope_exposures_len,
                &mut g.scratch_scopes,
            )?;
        }

        if g.active_holds >= g.max_pending_holds {
            return Err(RISK_STATUS_HOLD_TABLE_FULL);
        }

        let scope_view = SnapshotScopeView {
            entries: &g.scratch_scopes,
        };

        let res = match pos_ver {
            Some(ver) => g.inner.resize_with_positions_version(
                &core_ctx,
                OrderId(order_id),
                &core_old,
                &core_new,
                &acct_view,
                &scope_view,
                &core_fee,
                None,
                core_quote.as_ref(),
                TimestampNs(now_ns),
                ver,
            ),
            None => g.inner.resize(
                &core_ctx,
                OrderId(order_id),
                &core_old,
                &core_new,
                &acct_view,
                &scope_view,
                &core_fee,
                None,
                core_quote.as_ref(),
                TimestampNs(now_ns),
            ),
        };

        match res {
            Ok(hold) => store_hold(
                &mut g.inner,
                &mut g.hold_slots,
                &mut g.active_holds,
                hold,
                out_ref,
                true,
            ),
            Err(reason) => {
                write_hold_rejected(out_ref, reason, true);
                Ok(())
            }
        }
    })
}

/// Commits an unsettled hold identified by `token` under `order_id` using `AdmissionGate::commit_with_outcome`.
///
/// Writes the 4-way [`risk_commit_outcome_t`] to `*out_outcome`.
/// Returns `RISK_STATUS_HOLD_EXPIRED_OR_INVALID` if `token` is invalid, cross-gate, or already settled.
///
/// # Safety
/// `gate` and `out_outcome` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_commit(
    gate: *mut risk_admission_gate_t,
    token: risk_hold_token_t,
    order_id: u64,
    out_outcome: *mut risk_commit_outcome_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        // SAFETY: Caller guarantees `out_outcome` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_outcome)? };
        if token.gate_id != g.inner.gate_id() {
            return Err(RISK_STATUS_HOLD_EXPIRED_OR_INVALID);
        }
        let pslot = (token.raw_token & 0x00FF_FFFF) as usize;
        let matches = g
            .hold_slots
            .get(pslot)
            .and_then(|s| s.as_ref())
            .is_some_and(|h| h.raw_token() == token.raw_token && h.gate_id() == token.gate_id);
        if !matches {
            return Err(RISK_STATUS_HOLD_EXPIRED_OR_INVALID);
        }
        let Some(hold) = g.hold_slots[pslot].take() else {
            return Err(RISK_STATUS_HOLD_EXPIRED_OR_INVALID);
        };
        g.active_holds -= 1;
        match g.inner.commit_with_outcome(hold, OrderId(order_id)) {
            Ok(outcome) => {
                *out_ref = encode_commit_outcome(outcome);
                Ok(())
            }
            Err(foreign_hold) => {
                core::mem::forget(foreign_hold);
                Err(RISK_STATUS_HOLD_EXPIRED_OR_INVALID)
            }
        }
    })
}

/// Rolls back an unsettled hold identified by `token` with zero mutation to committed state.
///
/// Returns `RISK_STATUS_HOLD_EXPIRED_OR_INVALID` if `token` is invalid, cross-gate, or already settled.
///
/// # Safety
/// `gate` must be a valid non-null handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_rollback(
    gate: *mut risk_admission_gate_t,
    token: risk_hold_token_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        if token.gate_id != g.inner.gate_id() {
            return Err(RISK_STATUS_HOLD_EXPIRED_OR_INVALID);
        }
        let pslot = (token.raw_token & 0x00FF_FFFF) as usize;
        let matches = g
            .hold_slots
            .get(pslot)
            .and_then(|s| s.as_ref())
            .is_some_and(|h| h.raw_token() == token.raw_token && h.gate_id() == token.gate_id);
        if !matches {
            return Err(RISK_STATUS_HOLD_EXPIRED_OR_INVALID);
        }
        let Some(hold) = g.hold_slots[pslot].take() else {
            return Err(RISK_STATUS_HOLD_EXPIRED_OR_INVALID);
        };
        g.active_holds -= 1;
        g.inner.rollback(hold);
        Ok(())
    })
}

/// Unified rollback via durable [`risk_replay_token_t`].
///
/// Validates logical gate binding first, consumes any live `AdmissionHold` in the FFI table
/// at the matching slot/generation, or delegates to core replay rollback if no live hold exists.
///
/// # Safety
/// `gate` must be a valid non-null handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_rollback_replay_token(
    gate: *mut risk_admission_gate_t,
    token: risk_replay_token_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        let replay = decode_replay_token(token)?;
        if replay.logical_gate_id() != g.logical_gate_id {
            return Err(RISK_STATUS_HOLD_EXPIRED_OR_INVALID);
        }
        let raw = replay.raw_token();
        let pslot = (raw & 0x00FF_FFFF) as usize;
        if let Some(slot_ref) = g.hold_slots.get_mut(pslot)
            && slot_ref.as_ref().is_some_and(|h| h.raw_token() == raw)
            && let Some(hold) = slot_ref.take()
        {
            g.active_holds -= 1;
            g.inner.rollback(hold);
            return Ok(());
        }
        if g.inner.rollback_replay_token(replay) {
            Ok(())
        } else {
            Err(RISK_STATUS_HOLD_EXPIRED_OR_INVALID)
        }
    })
}

/// Binds a durable [`risk_replay_token_t`] to `gate`'s process-local `gate_id` if logical gate ID matches.
///
/// # Safety
/// `gate` and `out_hold_token` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_rebind_replay_token(
    gate: *const risk_admission_gate_t,
    replay_token: risk_replay_token_t,
    out_hold_token: *mut risk_hold_token_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle.
    let g = unsafe { &*gate };
    guard_ref(g.poisoned, || {
        // SAFETY: Caller guarantees `out_hold_token` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_hold_token)? };
        let replay = decode_replay_token(replay_token)?;
        let Some(ht) = g.inner.rebind_replay_token(replay) else {
            return Err(RISK_STATUS_HOLD_EXPIRED_OR_INVALID);
        };
        *out_ref = risk_hold_token_t {
            gate_id: ht.gate_id(),
            raw_token: ht.raw_token(),
        };
        Ok(())
    })
}

/// Unified rollback via unbound `raw_token` (only valid when `has_logical_gate_id == 0`).
///
/// # Safety
/// `gate` must be a valid non-null handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_rollback_replayed_token(
    gate: *mut risk_admission_gate_t,
    raw_token: u64,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        if g.logical_gate_id.is_some() {
            return Err(RISK_STATUS_HOLD_EXPIRED_OR_INVALID);
        }
        let pslot = (raw_token & 0x00FF_FFFF) as usize;
        if let Some(slot_ref) = g.hold_slots.get_mut(pslot)
            && slot_ref
                .as_ref()
                .is_some_and(|h| h.raw_token() == raw_token)
            && let Some(hold) = slot_ref.take()
        {
            g.active_holds -= 1;
            g.inner.rollback(hold);
            return Ok(());
        }
        if g.inner.rollback_replayed_token(raw_token) {
            Ok(())
        } else {
            Err(RISK_STATUS_HOLD_EXPIRED_OR_INVALID)
        }
    })
}

/// Marks a committed resting order as `PendingCancel` while preserving all reserves until `release`.
///
/// # Safety
/// `gate` must be a valid non-null handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_mark_pending_cancel(
    gate: *mut risk_admission_gate_t,
    order_id: u64,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        g.inner
            .mark_pending_cancel(OrderId(order_id))
            .map_err(|e| record_risk_error(&e))
    })
}

/// Records a partial or full fill against committed resting `order_id`.
///
/// # Safety
/// `gate` must be a valid non-null handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_on_fill(
    gate: *mut risk_admission_gate_t,
    order_id: u64,
    filled_lots: u64,
    fill_cash_quanta: risk_i128_t,
    fee_quanta: risk_i128_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        g.inner.on_fill(
            OrderId(order_id),
            filled_lots,
            fill_cash_quanta.to_i128(),
            fee_quanta.to_i128(),
        );
        Ok(())
    })
}

/// Releases a terminal resting order and zeroes its remaining reserves.
///
/// # Safety
/// `gate` must be a valid non-null handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_release(
    gate: *mut risk_admission_gate_t,
    order_id: u64,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        g.inner.release(OrderId(order_id));
        Ok(())
    })
}

/// Reconciles admission-owned open-order counts against the host's authoritative counts.
///
/// `(NULL, 0)` is allowed for empty `host_counts`.
/// On mismatch, returns `RISK_STATUS_RECONCILIATION_MISMATCH` and populates structured TLS error detail.
///
/// # Safety
/// `gate` must be a valid non-null handle; `host_counts` must be valid for `host_counts_len` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_reconcile_scope_orders(
    gate: *mut risk_admission_gate_t,
    host_counts: *const risk_scope_order_count_t,
    host_counts_len: usize,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        // SAFETY: Caller guarantees `host_counts` is valid for `host_counts_len` reads.
        let raw = unsafe { decode_slice(host_counts, host_counts_len)? };
        g.scratch_reconcile.clear();
        g.scratch_reconcile.reserve(raw.len());
        for item in raw {
            let scope = decode_scope_key(item.scope)?;
            g.scratch_reconcile.push((scope, item.count));
        }
        g.inner
            .reconcile_scope_orders(&g.scratch_reconcile)
            .map_err(|e| record_risk_error(&e))
    })
}

/// Evaluates a privileged closeout / ADL / intervention order authorized by `cap`.
///
/// Returns `RISK_STATUS_PRIVILEGED_CAP_INVALID` if `cap` was not minted by `gate`.
/// Returns `RISK_STATUS_HOLD_TABLE_FULL` if the fixed hold table is full.
/// Caller must set `out_result->struct_size = sizeof(risk_hold_result_t)` before calling.
///
/// # Safety
/// Required pointers must be valid and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_evaluate_privileged(
    gate: *mut risk_admission_gate_t,
    cap: *const risk_privileged_cap_t,
    origin: risk_privileged_origin_t,
    ctx: *const risk_context_t,
    order: *const risk_new_order_input_t,
    account_snapshot: *const risk_account_snapshot_t,
    fee_model: *const risk_fee_model_config_t,
    out_result: *mut risk_hold_result_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        if cap.is_null()
            || ctx.is_null()
            || order.is_null()
            || account_snapshot.is_null()
            || fee_model.is_null()
        {
            return Err(RISK_STATUS_NULL_POINTER);
        }
        // SAFETY: Caller guarantees `out_result` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_result)? };
        check_struct_size::<risk_hold_result_t>(out_ref.struct_size)?;

        // SAFETY: `cap` is non-null and valid for reads.
        let cap_ref = unsafe { &*cap };
        let core_origin = decode_privileged_origin(origin)?;
        // SAFETY: `ctx` is non-null and valid for reads.
        let core_ctx = decode_context(unsafe { &*ctx })?;
        // SAFETY: `order` is non-null and valid for reads.
        let core_order = decode_new_order(unsafe { &*order })?;
        // SAFETY: `fee_model` is non-null and valid for reads.
        let core_fee = decode_fee_model(unsafe { &*fee_model })?;
        // SAFETY: `account_snapshot` is non-null and its slices are valid.
        let (acct_view, _) = unsafe {
            decode_account_snapshot(
                account_snapshot,
                &mut g.scratch_positions,
                &mut g.scratch_isolated,
            )?
        };

        if cap_ref.gate_id != g.inner.gate_id() {
            return Err(RISK_STATUS_PRIVILEGED_CAP_INVALID);
        }
        if g.active_holds >= g.max_pending_holds {
            return Err(RISK_STATUS_HOLD_TABLE_FULL);
        }

        match g.inner.evaluate_privileged(
            &cap_ref.inner,
            core_origin,
            &core_ctx,
            &core_order,
            &acct_view,
            &core_fee,
        ) {
            Ok(hold) => store_hold(
                &mut g.inner,
                &mut g.hold_slots,
                &mut g.active_holds,
                hold,
                out_ref,
                false,
            ),
            Err(reason) => {
                write_hold_rejected(out_ref, reason, false);
                Ok(())
            }
        }
    })
}

/// Returns total currently reserved `(cash_quanta, base_quanta)` for `account_id`.
///
/// # Safety
/// `gate`, `out_cash`, and `out_base` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_account_reserved(
    gate: *const risk_admission_gate_t,
    account_id: u64,
    out_cash: *mut risk_i128_t,
    out_base: *mut risk_u128_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle.
    let g = unsafe { &*gate };
    guard_ref(g.poisoned, || {
        // SAFETY: Caller guarantees `out_cash` and `out_base` are writable when non-null.
        let out_cash_ref = unsafe { validate_out_ptr(out_cash)? };
        // SAFETY: Caller guarantees `out_base` is writable when non-null.
        let out_base_ref = unsafe { validate_out_ptr(out_base)? };
        let (cash, base) = g.inner.account_reserved(AccountId(account_id));
        *out_cash_ref = risk_i128_t::from_i128(cash);
        *out_base_ref = risk_u128_t::from_u128(base);
        Ok(())
    })
}

/// Returns the committed open-order count recorded in `gate`'s `ScopeOrderLedger` for `scope`.
///
/// # Safety
/// `gate` and `out_open_orders` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_scope_open_orders(
    gate: *const risk_admission_gate_t,
    scope: risk_scope_key_t,
    out_open_orders: *mut u32,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle.
    let g = unsafe { &*gate };
    guard_ref(g.poisoned, || {
        // SAFETY: Caller guarantees `out_open_orders` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_open_orders)? };
        let scope_key = decode_scope_key(scope)?;
        *out_ref = g.inner.scope_orders().open_orders(scope_key);
        Ok(())
    })
}
