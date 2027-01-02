//! C11 FFI bindings for the open interest limit of [`AdmissionGate`].

#![allow(non_camel_case_types)]

use risk_core::prelude::*;

use crate::admission::risk_admission_gate_t;
use crate::error::{
    RISK_STATUS_INVALID_ENUM, RISK_STATUS_INVALID_INPUT, RISK_STATUS_NULL_POINTER,
    record_risk_error, risk_status_t, set_last_error_msg,
};
use crate::guard::{check_struct_size, guard_call, guard_mut, guard_ref, validate_out_ptr};
use crate::types::{decode_bool, risk_i128_t, risk_u128_t};

/// Unit of the open interest figures of an instrument.
pub type risk_open_interest_unit_t = u32;
/// Integer lots (`OpenInterestUnit::Lots`).
pub const RISK_OPEN_INTEREST_UNIT_LOTS: risk_open_interest_unit_t = 0;
/// Notional in quote quanta (`OpenInterestUnit::Notional`).
pub const RISK_OPEN_INTEREST_UNIT_NOTIONAL: risk_open_interest_unit_t = 1;

/// Figure that bounds the orders of an instrument.
pub type risk_open_interest_source_t = u32;
/// Open interest and cap of the market (`OpenInterestSource::ConservativeEstimate`).
pub const RISK_OPEN_INTEREST_SOURCE_CONSERVATIVE_ESTIMATE: risk_open_interest_source_t = 0;
/// Capacity of the account (`OpenInterestSource::AccountCapacity`).
pub const RISK_OPEN_INTEREST_SOURCE_ACCOUNT_CAPACITY: risk_open_interest_source_t = 1;

/// Open interest limit configuration of an instrument.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_open_interest_config_t {
    /// Caller-populated `sizeof(risk_open_interest_config_t)`.
    pub struct_size: u32,
    /// Unit of every figure supplied for the instrument.
    pub unit: risk_open_interest_unit_t,
    /// Which figure applies.
    pub source: risk_open_interest_source_t,
    /// Explicit padding (must be zero).
    pub _pad: u32,
    /// Maximum age of the data in nanoseconds.
    pub max_data_age_ns: u64,
}

/// Estimated capacity in use, in lots.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_open_interest_usage_t {
    /// Lots that live orders and unsettled holds would open.
    pub resting_lots: risk_u128_t,
    /// Lots opened by fills that the data of the host does not include yet.
    pub unconfirmed_fill_lots: risk_u128_t,
}

/// Sets the open interest limit of `instrument_id`, or removes it when `config_opt` is `NULL`.
///
/// Orders that add exposure are rejected until data arrives.
///
/// # Safety
/// `gate` must be a valid non-null handle; `config_opt` may be `NULL`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_set_open_interest_limit(
    gate: *mut risk_admission_gate_t,
    instrument_id: u64,
    config_opt: *const risk_open_interest_config_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        let config = if config_opt.is_null() {
            None
        } else {
            // SAFETY: `config_opt` is non-null and valid for reads.
            let raw = unsafe { &*config_opt };
            check_struct_size::<risk_open_interest_config_t>(raw.struct_size)?;
            Some(OpenInterestConfig {
                unit: match raw.unit {
                    RISK_OPEN_INTEREST_UNIT_LOTS => OpenInterestUnit::Lots,
                    RISK_OPEN_INTEREST_UNIT_NOTIONAL => OpenInterestUnit::Notional,
                    _ => return Err(RISK_STATUS_INVALID_ENUM),
                },
                source: match raw.source {
                    RISK_OPEN_INTEREST_SOURCE_CONSERVATIVE_ESTIMATE => {
                        OpenInterestSource::ConservativeEstimate
                    }
                    RISK_OPEN_INTEREST_SOURCE_ACCOUNT_CAPACITY => {
                        OpenInterestSource::AccountCapacity
                    }
                    _ => return Err(RISK_STATUS_INVALID_ENUM),
                },
                max_data_age_ns: raw.max_data_age_ns,
            })
        };
        g.inner
            .set_open_interest_limit(InstrumentId(instrument_id), config);
        Ok(())
    })
}

/// Supplies the open interest and the cap of a market.
///
/// Writes `1` to `*out_accepted`, or `0` when the data is older than the current one and is ignored.
///
/// # Safety
/// `gate` must be a valid non-null handle and `out_accepted` a valid, aligned, writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_update_open_interest(
    gate: *mut risk_admission_gate_t,
    instrument_id: u64,
    open_interest: risk_u128_t,
    cap: risk_u128_t,
    timestamp_ns: u64,
    out_accepted: *mut u8,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        // SAFETY: Caller guarantees `out_accepted` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_accepted)? };
        let accepted = g
            .inner
            .update_open_interest(
                InstrumentId(instrument_id),
                OpenInterestData {
                    open_interest: open_interest.to_u128(),
                    cap: cap.to_u128(),
                    timestamp: TimestampNs(timestamp_ns),
                },
            )
            .map_err(|e| record_risk_error(&e))?;
        *out_ref = u8::from(accepted);
        Ok(())
    })
}

/// Supplies the authoritative capacity of an account in a market.
///
/// Writes `1` to `*out_accepted`, or `0` when the data is older than the current one and is ignored.
///
/// # Safety
/// `gate` must be a valid non-null handle and `out_accepted` a valid, aligned, writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_update_account_open_interest_capacity(
    gate: *mut risk_admission_gate_t,
    account_id: u64,
    instrument_id: u64,
    available: risk_u128_t,
    timestamp_ns: u64,
    out_accepted: *mut u8,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        // SAFETY: Caller guarantees `out_accepted` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_accepted)? };
        let accepted = g
            .inner
            .update_account_open_interest_capacity(
                AccountId(account_id),
                InstrumentId(instrument_id),
                AccountOpenInterestCapacity {
                    available: available.to_u128(),
                    timestamp: TimestampNs(timestamp_ns),
                },
            )
            .map_err(|e| record_risk_error(&e))?;
        *out_ref = u8::from(accepted);
        Ok(())
    })
}

/// Discards the open interest data of `instrument_id` and keeps its unconfirmed fills.
///
/// # Safety
/// `gate` must be a valid non-null handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_clear_open_interest_data(
    gate: *mut risk_admission_gate_t,
    instrument_id: u64,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        g.inner
            .clear_open_interest_data(InstrumentId(instrument_id))
            .map_err(|e| record_risk_error(&e))
    })
}

/// Declares that the current data already includes every fill reported without a time.
///
/// # Safety
/// `gate` must be a valid non-null handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_acknowledge_untimed_open_interest_fills(
    gate: *mut risk_admission_gate_t,
    instrument_id: u64,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        g.inner
            .acknowledge_untimed_open_interest_fills(InstrumentId(instrument_id))
            .map_err(|e| record_risk_error(&e))
    })
}

/// Reads the estimated capacity in use by `account_id`, or by the whole gate when `has_account` is `0`.
///
/// Returns `RISK_STATUS_INVALID_INPUT` if the instrument has no open interest limit.
///
/// # Safety
/// `gate` must be a valid non-null handle and `out_usage` a valid, aligned, writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_open_interest_usage(
    gate: *const risk_admission_gate_t,
    instrument_id: u64,
    has_account: u8,
    account_id: u64,
    out_usage: *mut risk_open_interest_usage_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &*gate };
    guard_ref(g.poisoned, || {
        // SAFETY: Caller guarantees `out_usage` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_usage)? };
        let account = decode_bool(has_account)?.then_some(AccountId(account_id));
        let Some(usage) = g
            .inner
            .open_interest_usage(InstrumentId(instrument_id), account)
        else {
            return Err(set_last_error_msg(
                RISK_STATUS_INVALID_INPUT,
                "instrument has no open interest limit",
            ));
        };
        *out_ref = risk_open_interest_usage_t {
            resting_lots: risk_u128_t::from_u128(usage.resting_lots),
            unconfirmed_fill_lots: risk_u128_t::from_u128(usage.unconfirmed_fill_lots),
        };
        Ok(())
    })
}

/// Records a partial or full fill like `risk_admission_gate_on_fill`, with the time of the fill.
///
/// An open interest limit keeps the capacity of the fill until data later than `fill_time_ns`.
///
/// # Safety
/// `gate` must be a valid non-null handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_on_fill_at(
    gate: *mut risk_admission_gate_t,
    order_id: u64,
    filled_lots: u64,
    fill_cash_quanta: risk_i128_t,
    fee_quanta: risk_i128_t,
    fill_time_ns: u64,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        g.inner.on_fill_at(
            OrderId(order_id),
            filled_lots,
            fill_cash_quanta.to_i128(),
            fee_quanta.to_i128(),
            TimestampNs(fill_time_ns),
        );
        Ok(())
    })
}
