//! C11 FFI bindings for the leverage chosen per `(account, instrument)`.

#![allow(non_camel_case_types)]

use risk_core::prelude::*;

use crate::admission::{
    SnapshotAccountView, decode_account_snapshot_into, decode_fee_model, risk_admission_gate_t,
};
use crate::error::{
    RISK_STATUS_INVALID_ALIGNMENT, RISK_STATUS_NULL_POINTER, record_risk_error, risk_status_t,
};
use crate::guard::{guard_call, guard_mut, guard_ref, validate_out_ptr};
use crate::types::{
    risk_account_leverage_t, risk_account_snapshot_t, risk_fee_model_config_t, risk_leverage_t,
    risk_verdict_t, write_verdict,
};

/// Decodes an optional leverage: `NULL` means that the tier table applies.
///
/// # Safety
/// `leverage_opt` must be null or valid for reads.
unsafe fn decode_leverage(
    leverage_opt: *const risk_leverage_t,
) -> Result<Option<Leverage>, risk_status_t> {
    if leverage_opt.is_null() {
        return Ok(None);
    }
    if !(leverage_opt as usize).is_multiple_of(core::mem::align_of::<risk_leverage_t>()) {
        return Err(RISK_STATUS_INVALID_ALIGNMENT);
    }
    // SAFETY: `leverage_opt` is non-null and aligned; caller guarantees it is readable.
    let raw = unsafe { &*leverage_opt };
    Leverage::new(raw.num, raw.den)
        .map(Some)
        .map_err(|e| record_risk_error(&e))
}

const fn encode_leverage(leverage: Leverage) -> risk_leverage_t {
    risk_leverage_t {
        num: leverage.num(),
        den: leverage.den(),
    }
}

/// Chooses the leverage of `account_id` on `instrument_id`, or returns it to the tier table when
/// `leverage_opt` is `NULL`.
///
/// The initial margin of the position, the resting orders, the pending holds and every later
/// candidate becomes `notional / leverage`; the maintenance margin stays on the tiers.
///
/// A leverage above the maximum of the tier gives `RISK_REJECT_LEVERAGE_ABOVE_MAXIMUM`, and a
/// change that the free collateral does not cover gives `RISK_REJECT_INSUFFICIENT_COLLATERAL`.
/// Both return `RISK_STATUS_OK` with `out_verdict->approved = 0` and keep the previous leverage.
/// A leverage below `1` or with a zero term returns `RISK_STATUS_INVALID_CONFIG`.
/// Caller must set `out_verdict->struct_size = sizeof(risk_verdict_t)` before calling.
///
/// # Safety
/// `gate`, `account_snapshot`, `fee_model` and `out_verdict` must be valid and aligned;
/// `leverage_opt` may be `NULL`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_set_leverage(
    gate: *mut risk_admission_gate_t,
    account_id: u64,
    instrument_id: u64,
    leverage_opt: *const risk_leverage_t,
    account_snapshot: *const risk_account_snapshot_t,
    fee_model: *const risk_fee_model_config_t,
    out_verdict: *mut risk_verdict_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        if account_snapshot.is_null() || fee_model.is_null() {
            return Err(RISK_STATUS_NULL_POINTER);
        }
        // Validates `out_verdict` before any change of state.
        // SAFETY: Caller guarantees `out_verdict` is writable when non-null.
        unsafe { write_verdict(out_verdict, RiskVerdict::Approved)? };
        // SAFETY: Caller guarantees `leverage_opt` is readable when non-null.
        let leverage = unsafe { decode_leverage(leverage_opt)? };
        // SAFETY: `fee_model` is non-null and valid for reads.
        let core_fee = decode_fee_model(unsafe { &*fee_model })?;
        // SAFETY: `account_snapshot` is non-null and its `positions` slice is valid.
        let (cash, collateral, base, _) =
            unsafe { decode_account_snapshot_into(&*account_snapshot, &mut g.scratch_positions)? };
        let acct_view = SnapshotAccountView {
            cash_quanta: cash,
            collateral_quanta: collateral,
            base_quanta: base,
            positions: &g.scratch_positions,
            // SAFETY: `account_snapshot` is non-null and valid for reads.
            pool: PoolId(unsafe { (*account_snapshot).pool_id }),
        };
        if let Err(reason) = g.inner.set_leverage(
            AccountId(account_id),
            InstrumentId(instrument_id),
            leverage,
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

/// Sets a leverage without checking the collateral nor the maximum of the tier, or clears it
/// when `leverage_opt` is `NULL`.
///
/// Use it only to restore saved state or to replay a change that was already accepted.
///
/// # Safety
/// `gate` must be a valid handle; `leverage_opt` may be `NULL`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_restore_leverage(
    gate: *mut risk_admission_gate_t,
    account_id: u64,
    instrument_id: u64,
    leverage_opt: *const risk_leverage_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        // SAFETY: Caller guarantees `leverage_opt` is readable when non-null.
        let leverage = unsafe { decode_leverage(leverage_opt)? };
        g.inner
            .restore_leverage(AccountId(account_id), InstrumentId(instrument_id), leverage);
        Ok(())
    })
}

/// Reads the leverage that `account_id` chose for `instrument_id`.
///
/// `out_has_leverage` is `0` and `out_leverage` is zeroed when the tier table applies.
///
/// # Safety
/// `gate`, `out_has_leverage` and `out_leverage` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_get_leverage(
    gate: *const risk_admission_gate_t,
    account_id: u64,
    instrument_id: u64,
    out_has_leverage: *mut u8,
    out_leverage: *mut risk_leverage_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle.
    let g = unsafe { &*gate };
    guard_ref(g.poisoned, || {
        // SAFETY: Caller guarantees `out_has_leverage` is writable when non-null.
        let has_ref = unsafe { validate_out_ptr(out_has_leverage)? };
        // SAFETY: Caller guarantees `out_leverage` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_leverage)? };
        let chosen = g
            .inner
            .leverage(AccountId(account_id), InstrumentId(instrument_id));
        *has_ref = u8::from(chosen.is_some());
        *out_ref = chosen.map_or_else(risk_leverage_t::default, encode_leverage);
        Ok(())
    })
}

/// Copies up to `capacity` chosen leverages into `out_entries`, to save the state of the gate.
///
/// `out_len` always receives the total number of entries: call once with `(NULL, 0)` to size the
/// buffer. Restore each entry with `risk_admission_gate_restore_leverage`.
///
/// # Safety
/// `out_entries` must be valid for `capacity` writes (`NULL` only when `capacity == 0`);
/// `gate` and `out_len` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_leverages(
    gate: *const risk_admission_gate_t,
    out_entries: *mut risk_account_leverage_t,
    capacity: usize,
    out_len: *mut usize,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle.
    let g = unsafe { &*gate };
    guard_ref(g.poisoned, || {
        // SAFETY: Caller guarantees `out_len` is writable when non-null.
        let len_ref = unsafe { validate_out_ptr(out_len)? };
        if capacity > 0 {
            // SAFETY: Caller guarantees `out_entries` is writable when non-null.
            unsafe { validate_out_ptr(out_entries)? };
        }
        let mut total = 0_usize;
        for (account, entry) in g.inner.leverages() {
            if total < capacity {
                // SAFETY: `total < capacity`, and the caller guarantees that many writes.
                unsafe {
                    out_entries.add(total).write(risk_account_leverage_t {
                        account_id: account.0,
                        instrument_id: entry.instrument_id.0,
                        leverage: encode_leverage(entry.leverage),
                    });
                }
            }
            total += 1;
        }
        *len_ref = total;
        Ok(())
    })
}
