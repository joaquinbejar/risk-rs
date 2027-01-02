//! Margin mode and isolated positions of [`risk_admission_gate_t`].
//!
//! The host owns the balance of every isolated position and passes it in
//! `risk_account_snapshot_t.isolated`. A rejection returns `RISK_STATUS_OK` with
//! `out_verdict->approved = 0`.

#![allow(non_camel_case_types)]

use risk_core::prelude::*;

use crate::admission::{decode_account_snapshot, decode_fee_model, risk_admission_gate_t};
use crate::error::{RISK_STATUS_INVALID_ENUM, RISK_STATUS_NULL_POINTER, risk_status_t};
use crate::guard::{check_struct_size, guard_call, guard_mut, guard_ref, validate_out_ptr};
use crate::types::{
    decode_side, risk_account_snapshot_t, risk_fee_model_config_t, risk_i128_t, risk_side_t,
    risk_u128_t, risk_verdict_t, write_verdict,
};

/// Margin mode of an account on an instrument.
pub type risk_margin_mode_t = u32;
/// `MarginMode::Cross`.
pub const RISK_MARGIN_MODE_CROSS: risk_margin_mode_t = 0;
/// `MarginMode::Isolated`.
pub const RISK_MARGIN_MODE_ISOLATED: risk_margin_mode_t = 1;
/// `MarginMode::IsolatedNoWithdrawal`.
pub const RISK_MARGIN_MODE_ISOLATED_NO_WITHDRAWAL: risk_margin_mode_t = 2;

/// What backs a position: `RISK_MARGIN_BUCKET_*`.
pub type risk_margin_bucket_t = u32;
/// Cross margin of a collateral pool; the identifier is the pool.
pub const RISK_MARGIN_BUCKET_POOL: risk_margin_bucket_t = 0;
/// Own collateral of an isolated position; the identifier is the instrument.
pub const RISK_MARGIN_BUCKET_ISOLATED: risk_margin_bucket_t = 1;

/// Fixed-layout array element: an instrument in an isolated margin mode.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_account_margin_mode_t {
    /// Account identifier.
    pub account_id: u64,
    /// Instrument identifier.
    pub instrument_id: u64,
    /// `RISK_MARGIN_MODE_*`.
    pub mode: risk_margin_mode_t,
    /// Explicit zero padding.
    pub _pad: u32,
}

/// Fixed-layout array element: collateral and margin of one bucket, in cash quanta of its pool.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_bucket_margin_t {
    /// `RISK_MARGIN_BUCKET_*`.
    pub kind: risk_margin_bucket_t,
    /// Explicit zero padding.
    pub _pad: u32,
    /// Pool or instrument identifier, according to `kind`.
    pub id: u64,
    /// Pool of the bucket.
    pub pool_id: u64,
    /// Collateral from the host.
    pub collateral_quanta: risk_i128_t,
    /// For a pool, spot reservations plus what the orders of its isolated positions take from
    /// it. For an isolated position, the part that its own orders take from the pool.
    pub reserved_quanta: risk_i128_t,
    /// Collateral available for more exposure, negative when it is short: for a pool, what is
    /// left after `reserved_quanta` and the requirement with orders; for an isolated position,
    /// what is left after the initial margin of the position.
    pub free_quanta: risk_i128_t,
    /// Initial margin of the positions.
    pub initial_margin_positions_only: risk_i128_t,
    /// Maintenance margin.
    pub maintenance_margin: risk_i128_t,
    /// Initial margin with the orders and their adverse loss.
    pub required_with_orders: risk_i128_t,
}

/// A fill on an isolated instrument, with the host figures from just before it.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_isolated_fill_t {
    /// Caller-populated `sizeof(risk_isolated_fill_t)`.
    pub struct_size: u32,
    /// Side of the fill (`RISK_SIDE_*`).
    pub side: risk_side_t,
    /// Instrument identifier.
    pub instrument_id: u64,
    /// Filled lots (`> 0`).
    pub qty_lots: u64,
    /// Signed position in lots before the fill.
    pub position_lots: i64,
    /// Fill price in ticks.
    pub price_ticks: risk_u128_t,
    /// Mark price in ticks.
    pub mark_price_ticks: risk_u128_t,
    /// Lot size (`>= 1`).
    pub lot_size: risk_u128_t,
    /// Contract numerator (`>= 1`).
    pub contract_num: risk_u128_t,
    /// Contract denominator (`>= 1`).
    pub contract_den: risk_u128_t,
    /// Margin assigned before the fill, without unrealized profit and loss.
    pub margin_quanta: risk_i128_t,
    /// Profit or loss that the fill realizes; zero when it closes nothing.
    pub realized_pnl_quanta: risk_i128_t,
    /// Fee of the fill; negative for a rebate.
    pub fee_quanta: risk_i128_t,
}

/// Transfers that a fill causes between an isolated position and its pool.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_isolated_settlement_t {
    /// Caller-populated `sizeof(risk_isolated_settlement_t)`.
    pub struct_size: u32,
    /// Explicit zero padding.
    pub _pad: u32,
    /// Lots that the fill closed.
    pub closed_lots: u64,
    /// Lots that the fill opened.
    pub opened_lots: u64,
    /// Amount that leaves the pool.
    pub from_pool_quanta: risk_i128_t,
    /// Amount that returns to the pool.
    pub to_pool_quanta: risk_i128_t,
    /// Margin assigned after the fill, without unrealized profit and loss.
    pub margin_quanta: risk_i128_t,
    /// Loss beyond the margin of a position closed in full. It is never charged to the pool.
    pub shortfall_quanta: risk_i128_t,
}

const fn decode_mode(mode: risk_margin_mode_t) -> Result<MarginMode, risk_status_t> {
    match mode {
        RISK_MARGIN_MODE_CROSS => Ok(MarginMode::Cross),
        RISK_MARGIN_MODE_ISOLATED => Ok(MarginMode::Isolated),
        RISK_MARGIN_MODE_ISOLATED_NO_WITHDRAWAL => Ok(MarginMode::IsolatedNoWithdrawal),
        _ => Err(RISK_STATUS_INVALID_ENUM),
    }
}

const fn encode_mode(mode: MarginMode) -> risk_margin_mode_t {
    match mode {
        MarginMode::Cross => RISK_MARGIN_MODE_CROSS,
        MarginMode::Isolated => RISK_MARGIN_MODE_ISOLATED,
        MarginMode::IsolatedNoWithdrawal => RISK_MARGIN_MODE_ISOLATED_NO_WITHDRAWAL,
    }
}

pub(crate) const fn encode_bucket(bucket: MarginBucket) -> (risk_margin_bucket_t, u64) {
    match bucket {
        MarginBucket::Pool(pool) => (RISK_MARGIN_BUCKET_POOL, pool.0),
        MarginBucket::Isolated(instrument) => (RISK_MARGIN_BUCKET_ISOLATED, instrument.0),
    }
}

fn encode_bucket_margin(m: &BucketMargin) -> risk_bucket_margin_t {
    let (kind, id) = encode_bucket(m.bucket);
    risk_bucket_margin_t {
        kind,
        _pad: 0,
        id,
        pool_id: m.pool.0,
        collateral_quanta: risk_i128_t::from_i128(m.collateral_quanta),
        reserved_quanta: risk_i128_t::from_i128(m.reserved_quanta),
        free_quanta: risk_i128_t::from_i128(m.free_quanta),
        initial_margin_positions_only: risk_i128_t::from_i128(
            m.margin.initial_margin_positions_only,
        ),
        maintenance_margin: risk_i128_t::from_i128(m.margin.maintenance_margin),
        required_with_orders: risk_i128_t::from_i128(m.margin.required_with_orders),
    }
}

/// Changes the margin mode of `account_id` on `instrument_id` (`RISK_MARGIN_MODE_*`).
///
/// A position, an isolated balance, a live order, a cancel not yet confirmed, a hold or a
/// replacement in progress gives `RISK_REJECT_MARGIN_MODE_IN_USE`. An instrument that is already
/// isolated needs its row in `account_snapshot->isolated`. Assign the pool of the instrument
/// first, and do not leave a position out of the snapshot.
///
/// # Safety
/// `gate`, `account_snapshot` and `out_verdict` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_set_margin_mode(
    gate: *mut risk_admission_gate_t,
    account_id: u64,
    instrument_id: u64,
    mode: risk_margin_mode_t,
    account_snapshot: *const risk_account_snapshot_t,
    out_verdict: *mut risk_verdict_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees a valid, exclusive handle.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        let mode = decode_mode(mode)?;
        // Validates `out_verdict` before any change of state.
        // SAFETY: Caller guarantees `out_verdict` is writable when non-null.
        unsafe { write_verdict(out_verdict, RiskVerdict::Approved)? };
        // SAFETY: `account_snapshot` is null or valid, like its slices.
        let (acct_view, _) = unsafe {
            decode_account_snapshot(
                account_snapshot,
                &mut g.scratch_positions,
                &mut g.scratch_isolated,
            )?
        };
        if let Err(reason) = g.inner.set_margin_mode(
            AccountId(account_id),
            InstrumentId(instrument_id),
            mode,
            &acct_view,
        ) {
            // SAFETY: `out_verdict` was validated above.
            unsafe { write_verdict(out_verdict, RiskVerdict::Rejected(reason))? };
        }
        Ok(())
    })
}

/// Sets a margin mode without the host figures, only to restore saved state or to replay a
/// change that was already accepted. Call it after the pools and before the orders.
///
/// # Safety
/// `gate` and `out_verdict` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_restore_margin_mode(
    gate: *mut risk_admission_gate_t,
    account_id: u64,
    instrument_id: u64,
    mode: risk_margin_mode_t,
    out_verdict: *mut risk_verdict_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees a valid, exclusive handle.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        let mode = decode_mode(mode)?;
        // Validates `out_verdict` before any change of state.
        // SAFETY: Caller guarantees `out_verdict` is writable when non-null.
        unsafe { write_verdict(out_verdict, RiskVerdict::Approved)? };
        if let Err(reason) =
            g.inner
                .restore_margin_mode(AccountId(account_id), InstrumentId(instrument_id), mode)
        {
            // SAFETY: `out_verdict` was validated above.
            unsafe { write_verdict(out_verdict, RiskVerdict::Rejected(reason))? };
        }
        Ok(())
    })
}

/// Reads the margin mode of `account_id` on `instrument_id`.
///
/// # Safety
/// `gate` and `out_mode` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_get_margin_mode(
    gate: *const risk_admission_gate_t,
    account_id: u64,
    instrument_id: u64,
    out_mode: *mut risk_margin_mode_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees a valid handle.
    let g = unsafe { &*gate };
    guard_ref(g.poisoned, || {
        // SAFETY: Caller guarantees `out_mode` is writable when non-null.
        let out = unsafe { validate_out_ptr(out_mode)? };
        *out = encode_mode(
            g.inner
                .margin_mode(AccountId(account_id), InstrumentId(instrument_id)),
        );
        Ok(())
    })
}

/// Copies up to `capacity` isolated instruments into `out_entries`, to save the state of the gate.
///
/// `out_len` always receives the total: call once with `(NULL, 0)` to size the buffer. Restore
/// each entry with `risk_admission_gate_restore_margin_mode`.
///
/// # Safety
/// `out_entries` must be valid for `capacity` writes (`NULL` only when `capacity == 0`);
/// `gate` and `out_len` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_margin_modes(
    gate: *const risk_admission_gate_t,
    out_entries: *mut risk_account_margin_mode_t,
    capacity: usize,
    out_len: *mut usize,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees a valid handle.
    let g = unsafe { &*gate };
    guard_ref(g.poisoned, || {
        // SAFETY: Caller guarantees `out_len` is writable when non-null.
        let len_ref = unsafe { validate_out_ptr(out_len)? };
        if capacity > 0 {
            // SAFETY: Caller guarantees `out_entries` is writable when non-null.
            unsafe { validate_out_ptr(out_entries)? };
        }
        let mut total = 0_usize;
        for (account, instrument, mode) in g.inner.margin_modes() {
            if total < capacity {
                // SAFETY: `total < capacity`, and the caller guarantees that many writes.
                unsafe {
                    out_entries.add(total).write(risk_account_margin_mode_t {
                        account_id: account.0,
                        instrument_id: instrument.0,
                        mode: encode_mode(mode),
                        _pad: 0,
                    });
                }
            }
            total += 1;
        }
        *len_ref = total;
        Ok(())
    })
}

/// Writes the bucket that backs `instrument_id` for `account_id`. `*out_assigned` is `0` when the
/// instrument needs a pool, and then `*out_kind` and `*out_id` are `0` too.
///
/// # Safety
/// `gate` and the three outputs must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_margin_bucket(
    gate: *const risk_admission_gate_t,
    account_id: u64,
    instrument_id: u64,
    out_assigned: *mut u8,
    out_kind: *mut risk_margin_bucket_t,
    out_id: *mut u64,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees a valid handle.
    let g = unsafe { &*gate };
    guard_ref(g.poisoned, || {
        // SAFETY: Caller guarantees `out_assigned` is writable when non-null.
        let assigned = unsafe { validate_out_ptr(out_assigned)? };
        // SAFETY: Caller guarantees `out_kind` is writable when non-null.
        let kind = unsafe { validate_out_ptr(out_kind)? };
        // SAFETY: Caller guarantees `out_id` is writable when non-null.
        let id = unsafe { validate_out_ptr(out_id)? };
        let bucket = g
            .inner
            .margin_bucket(AccountId(account_id), InstrumentId(instrument_id));
        *assigned = u8::from(bucket.is_some());
        (*kind, *id) = bucket.map_or((0, 0), encode_bucket);
        Ok(())
    })
}

/// Returns the `(cash_quanta, base_quanta)` reserved by the orders of an isolated instrument,
/// zero in cross mode. It is their cost without their margin: `reserved_quanta` of
/// `risk_admission_gate_bucket_margin` has what they take from the pool.
///
/// # Safety
/// `gate`, `out_cash` and `out_base` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_isolated_reserved(
    gate: *const risk_admission_gate_t,
    account_id: u64,
    instrument_id: u64,
    out_cash: *mut risk_i128_t,
    out_base: *mut risk_u128_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees a valid handle.
    let g = unsafe { &*gate };
    guard_ref(g.poisoned, || {
        // SAFETY: Caller guarantees `out_cash` is writable when non-null.
        let out_cash_ref = unsafe { validate_out_ptr(out_cash)? };
        // SAFETY: Caller guarantees `out_base` is writable when non-null.
        let out_base_ref = unsafe { validate_out_ptr(out_base)? };
        let (cash, base) = g
            .inner
            .isolated_reserved(AccountId(account_id), InstrumentId(instrument_id));
        *out_cash_ref = risk_i128_t::from_i128(cash);
        *out_base_ref = risk_u128_t::from_u128(base);
        Ok(())
    })
}

/// Collateral and margin of one bucket of `account_id` (`RISK_MARGIN_BUCKET_*` and its
/// identifier). A rejection zeroes `out_margin`.
///
/// # Safety
/// Every pointer must be valid, aligned and non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_bucket_margin(
    gate: *mut risk_admission_gate_t,
    account_id: u64,
    kind: risk_margin_bucket_t,
    id: u64,
    account_snapshot: *const risk_account_snapshot_t,
    fee_model: *const risk_fee_model_config_t,
    out_verdict: *mut risk_verdict_t,
    out_margin: *mut risk_bucket_margin_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees a valid, exclusive handle.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        let bucket = match kind {
            RISK_MARGIN_BUCKET_POOL => MarginBucket::Pool(PoolId(id)),
            RISK_MARGIN_BUCKET_ISOLATED => MarginBucket::Isolated(InstrumentId(id)),
            _ => return Err(RISK_STATUS_INVALID_ENUM),
        };
        // SAFETY: Caller guarantees `out_margin` is writable when non-null.
        let out = unsafe { validate_out_ptr(out_margin)? };
        *out = risk_bucket_margin_t::default();
        // Validates `out_verdict` before any change of state.
        // SAFETY: Caller guarantees `out_verdict` is writable when non-null.
        unsafe { write_verdict(out_verdict, RiskVerdict::Approved)? };
        if fee_model.is_null() {
            return Err(RISK_STATUS_NULL_POINTER);
        }
        // SAFETY: `fee_model` is non-null and valid for reads.
        let core_fee = decode_fee_model(unsafe { &*fee_model })?;
        // SAFETY: `account_snapshot` is null or valid, like its slices.
        let (acct_view, _) = unsafe {
            decode_account_snapshot(
                account_snapshot,
                &mut g.scratch_positions,
                &mut g.scratch_isolated,
            )?
        };
        match g
            .inner
            .bucket_margin(AccountId(account_id), bucket, &acct_view, &core_fee, None)
        {
            Ok(margin) => *out = encode_bucket_margin(&margin),
            Err(reason) => {
                // SAFETY: `out_verdict` was validated above.
                unsafe { write_verdict(out_verdict, RiskVerdict::Rejected(reason))? };
            }
        }
        Ok(())
    })
}

/// Margin of every isolated instrument of `account_id` in the pool of `account_snapshot`, and
/// then, as the last entry, of the cross bucket of that pool.
///
/// `out_len` receives the total: when it is above `capacity`, the last entries are missing. A
/// rejection leaves `*out_len = 0`, and then `out_entries` has no meaning.
///
/// # Safety
/// `out_entries` must be valid for `capacity` writes (`NULL` only when `capacity == 0`); every
/// other pointer must be valid, aligned and non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_account_margins(
    gate: *mut risk_admission_gate_t,
    account_id: u64,
    account_snapshot: *const risk_account_snapshot_t,
    fee_model: *const risk_fee_model_config_t,
    out_verdict: *mut risk_verdict_t,
    out_entries: *mut risk_bucket_margin_t,
    capacity: usize,
    out_len: *mut usize,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees a valid, exclusive handle.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        // SAFETY: Caller guarantees `out_len` is writable when non-null.
        let len_ref = unsafe { validate_out_ptr(out_len)? };
        *len_ref = 0;
        if capacity > 0 {
            // SAFETY: Caller guarantees `out_entries` is writable when non-null.
            unsafe { validate_out_ptr(out_entries)? };
        }
        // Validates `out_verdict` before any change of state.
        // SAFETY: Caller guarantees `out_verdict` is writable when non-null.
        unsafe { write_verdict(out_verdict, RiskVerdict::Approved)? };
        if fee_model.is_null() {
            return Err(RISK_STATUS_NULL_POINTER);
        }
        // SAFETY: `fee_model` is non-null and valid for reads.
        let core_fee = decode_fee_model(unsafe { &*fee_model })?;
        // SAFETY: `account_snapshot` is null or valid, like its slices.
        let (acct_view, _) = unsafe {
            decode_account_snapshot(
                account_snapshot,
                &mut g.scratch_positions,
                &mut g.scratch_isolated,
            )?
        };
        let mut total = 0_usize;
        let mut push = |margin: &BucketMargin| {
            if total < capacity {
                // SAFETY: `total < capacity`, and the caller guarantees that many writes.
                unsafe { out_entries.add(total).write(encode_bucket_margin(margin)) };
            }
            total += 1;
        };
        match g.inner.account_margins(
            AccountId(account_id),
            acct_view.pool,
            &acct_view,
            &core_fee,
            None,
            &mut push,
        ) {
            Ok(pool) => {
                push(&pool);
                *len_ref = total;
            }
            Err(reason) => {
                // SAFETY: `out_verdict` was validated above.
                unsafe { write_verdict(out_verdict, RiskVerdict::Rejected(reason))? };
            }
        }
        Ok(())
    })
}

/// Checks that `amount_quanta` can move from the pool to an isolated position. The host moves it.
///
/// # Safety
/// Every pointer must be valid, aligned and non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_check_isolated_deposit(
    gate: *mut risk_admission_gate_t,
    account_id: u64,
    instrument_id: u64,
    amount_quanta: risk_i128_t,
    account_snapshot: *const risk_account_snapshot_t,
    fee_model: *const risk_fee_model_config_t,
    out_verdict: *mut risk_verdict_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees a valid, exclusive handle.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        // Validates `out_verdict` before any change of state.
        // SAFETY: Caller guarantees `out_verdict` is writable when non-null.
        unsafe { write_verdict(out_verdict, RiskVerdict::Approved)? };
        if fee_model.is_null() {
            return Err(RISK_STATUS_NULL_POINTER);
        }
        // SAFETY: `fee_model` is non-null and valid for reads.
        let core_fee = decode_fee_model(unsafe { &*fee_model })?;
        // SAFETY: `account_snapshot` is null or valid, like its slices.
        let (acct_view, _) = unsafe {
            decode_account_snapshot(
                account_snapshot,
                &mut g.scratch_positions,
                &mut g.scratch_isolated,
            )?
        };
        if let Err(reason) = g.inner.check_isolated_deposit(
            AccountId(account_id),
            InstrumentId(instrument_id),
            amount_quanta.to_i128(),
            &acct_view,
            &core_fee,
            None,
        ) {
            // SAFETY: `out_verdict` was validated above.
            unsafe { write_verdict(out_verdict, RiskVerdict::Rejected(reason))? };
        }
        Ok(())
    })
}

/// Checks that `amount_quanta` can move from an isolated position to the pool. The position has
/// to keep the greater of its initial margin and `transfer_requirement_quanta`, the rule of the
/// venue. `RISK_MARGIN_MODE_ISOLATED_NO_WITHDRAWAL` always gives
/// `RISK_REJECT_ISOLATED_WITHDRAWAL_NOT_ALLOWED`.
///
/// # Safety
/// Every pointer must be valid, aligned and non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_check_isolated_withdrawal(
    gate: *mut risk_admission_gate_t,
    account_id: u64,
    instrument_id: u64,
    amount_quanta: risk_i128_t,
    transfer_requirement_quanta: risk_i128_t,
    account_snapshot: *const risk_account_snapshot_t,
    fee_model: *const risk_fee_model_config_t,
    out_verdict: *mut risk_verdict_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees a valid, exclusive handle.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        // Validates `out_verdict` before any change of state.
        // SAFETY: Caller guarantees `out_verdict` is writable when non-null.
        unsafe { write_verdict(out_verdict, RiskVerdict::Approved)? };
        if fee_model.is_null() {
            return Err(RISK_STATUS_NULL_POINTER);
        }
        // SAFETY: `fee_model` is non-null and valid for reads.
        let core_fee = decode_fee_model(unsafe { &*fee_model })?;
        // SAFETY: `account_snapshot` is null or valid, like its slices.
        let (acct_view, _) = unsafe {
            decode_account_snapshot(
                account_snapshot,
                &mut g.scratch_positions,
                &mut g.scratch_isolated,
            )?
        };
        if let Err(reason) = g.inner.check_isolated_withdrawal(
            AccountId(account_id),
            InstrumentId(instrument_id),
            amount_quanta.to_i128(),
            transfer_requirement_quanta.to_i128(),
            &acct_view,
            &core_fee,
            None,
        ) {
            // SAFETY: `out_verdict` was validated above.
            unsafe { write_verdict(out_verdict, RiskVerdict::Rejected(reason))? };
        }
        Ok(())
    })
}

/// Computes the transfers between an isolated position and its pool that `fill` causes.
///
/// The gate does not change: the host applies `out_settlement` to its balances, updates the
/// position and calls `risk_admission_gate_on_fill` as one step. A rejection leaves
/// `out_settlement` without changes.
///
/// # Safety
/// Every pointer must be valid, aligned and non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_settle_isolated_fill(
    gate: *const risk_admission_gate_t,
    account_id: u64,
    fill: *const risk_isolated_fill_t,
    out_verdict: *mut risk_verdict_t,
    out_settlement: *mut risk_isolated_settlement_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees a valid handle.
    let g = unsafe { &*gate };
    guard_ref(g.poisoned, || {
        if fill.is_null() {
            return Err(RISK_STATUS_NULL_POINTER);
        }
        // SAFETY: `fill` is non-null and valid for reads.
        let raw = unsafe { &*fill };
        check_struct_size::<risk_isolated_fill_t>(raw.struct_size)?;
        // SAFETY: Caller guarantees `out_settlement` is writable when non-null.
        let out = unsafe { validate_out_ptr(out_settlement)? };
        check_struct_size::<risk_isolated_settlement_t>(out.struct_size)?;
        let fill = IsolatedFill {
            instrument_id: InstrumentId(raw.instrument_id),
            side: decode_side(raw.side)?,
            qty_lots: raw.qty_lots,
            price_ticks: raw.price_ticks.to_u128(),
            mark_price_ticks: raw.mark_price_ticks.to_u128(),
            lot_size: raw.lot_size.to_u128(),
            contract_num: raw.contract_num.to_u128(),
            contract_den: raw.contract_den.to_u128(),
            position_lots: raw.position_lots,
            margin_quanta: raw.margin_quanta.to_i128(),
            realized_pnl_quanta: raw.realized_pnl_quanta.to_i128(),
            fee_quanta: raw.fee_quanta.to_i128(),
        };
        let verdict = match g.inner.settle_isolated_fill(AccountId(account_id), &fill) {
            Ok(s) => {
                // SAFETY: Caller guarantees `out_verdict` is writable when non-null.
                unsafe { write_verdict(out_verdict, RiskVerdict::Approved)? };
                *out = risk_isolated_settlement_t {
                    struct_size: out.struct_size,
                    _pad: 0,
                    closed_lots: s.closed_lots,
                    opened_lots: s.opened_lots,
                    from_pool_quanta: risk_i128_t::from_i128(s.from_pool_quanta),
                    to_pool_quanta: risk_i128_t::from_i128(s.to_pool_quanta),
                    margin_quanta: risk_i128_t::from_i128(s.margin_quanta),
                    shortfall_quanta: risk_i128_t::from_i128(s.shortfall_quanta),
                };
                return Ok(());
            }
            Err(reason) => RiskVerdict::Rejected(reason),
        };
        // SAFETY: Caller guarantees `out_verdict` is writable when non-null.
        unsafe { write_verdict(out_verdict, verdict) }
    })
}
