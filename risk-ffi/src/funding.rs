//! C11 FFI bindings for the funding reserve and the funding limits of [`AdmissionGate`].

#![allow(non_camel_case_types)]

use risk_core::prelude::*;

use crate::admission::risk_admission_gate_t;
use crate::error::{
    RISK_STATUS_INVALID_ENUM, RISK_STATUS_INVALID_INPUT, RISK_STATUS_NULL_POINTER,
    record_risk_error, risk_status_t, set_last_error_msg,
};
use crate::guard::{check_struct_size, guard_call, guard_mut, guard_ref, validate_out_ptr};
use crate::types::{decode_bool, risk_i128_t, risk_u128_t};

/// How the payments of a position are added for its limit.
pub type risk_funding_paid_mode_t = u32;
/// Funding paid less funding received (`FundingPaidMode::Net`).
pub const RISK_FUNDING_PAID_MODE_NET: risk_funding_paid_mode_t = 0;
/// Funding paid only (`FundingPaidMode::Gross`).
pub const RISK_FUNDING_PAID_MODE_GROSS: risk_funding_paid_mode_t = 1;

/// Funding rate of one payment as an exact signed fraction. With a positive rate longs pay.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_funding_rate_t {
    /// Signed numerator.
    pub num: i64,
    /// Denominator (`> 0`).
    pub den: u64,
}

/// Funding reserve and limits of an instrument.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_funding_config_t {
    /// Caller-populated `sizeof(risk_funding_config_t)`.
    pub struct_size: u32,
    /// Number of payments that the reserve covers. With `0` there is no reserve.
    pub reserve_payments: u32,
    /// Time between two payments in nanoseconds (`> 0` with a reserve).
    pub payment_interval_ns: u64,
    /// Maximum age of the rate in nanoseconds, for the reserve and for `max_rate`.
    pub max_rate_age_ns: u64,
    /// Maximum age of the index price in nanoseconds, for the reserve.
    pub max_index_age_ns: u64,
    /// `1` if `max_rate` applies.
    pub has_max_rate: u8,
    /// `1` if `max_paid_quanta` applies.
    pub has_max_paid: u8,
    /// Explicit padding (must be zero).
    pub _pad: [u8; 2],
    /// How the payments are added for `max_paid_quanta`.
    pub max_paid_mode: risk_funding_paid_mode_t,
    /// Rate (`> 0`) at which no more exposure is accepted on the side that pays it.
    pub max_rate: risk_funding_rate_t,
    /// Funding paid by a position, in cash quanta of its pool, at which the limit is reached.
    pub max_paid_quanta: risk_u128_t,
}

/// Current funding rate of an instrument and its index price.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_funding_data_t {
    /// Caller-populated `sizeof(risk_funding_data_t)`.
    pub struct_size: u32,
    /// Explicit padding (must be zero).
    pub _pad: u32,
    /// Expected rate of each payment.
    pub rate: risk_funding_rate_t,
    /// Time of the rate in nanoseconds.
    pub timestamp_ns: u64,
    /// Time of the first payment that the reserve covers. Move it forward only after reporting
    /// the payments before it.
    pub next_payment_ns: u64,
    /// Time of the index price in nanoseconds.
    pub index_timestamp_ns: u64,
    /// Index price in ticks (`> 0`), which gives the notional that pays.
    pub index_price_ticks: risk_u128_t,
}

/// One funding payment of a position, already applied to the balance by the host.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_funding_payment_t {
    /// Identifier, which increases with each payment of the position.
    pub id: u64,
    /// Scheduled time of the payment in nanoseconds.
    pub timestamp_ns: u64,
    /// Signed position that paid or received (not zero).
    pub position_lots: i64,
    /// Amount in cash quanta of the pool: positive when paid, negative when received.
    pub amount_quanta: risk_i128_t,
}

/// Funding of a position since it was opened.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_funding_paid_t {
    /// Sum of the payments made, in cash quanta of the pool.
    pub paid_quanta: risk_u128_t,
    /// Sum of the payments received, in cash quanta of the pool.
    pub received_quanta: risk_u128_t,
    /// Identifier of the last payment counted.
    pub last_payment_id: u64,
    /// `1` if a payment was counted.
    pub has_last_payment: u8,
    /// Explicit padding.
    pub _pad: [u8; 7],
}

/// Terms that the reserve of an account uses now.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_funding_terms_t {
    /// Expected rate of each payment.
    pub rate: risk_funding_rate_t,
    /// Payments of the horizon that were not reported yet.
    pub payments: u32,
    /// Explicit padding.
    pub _pad: u32,
    /// Index price in ticks.
    pub index_price_ticks: risk_u128_t,
}

fn decode_rate(raw: risk_funding_rate_t) -> Result<FundingRate, risk_status_t> {
    FundingRate::new(raw.num, raw.den).map_err(|e| record_risk_error(&e))
}

const fn encode_rate(rate: FundingRate) -> risk_funding_rate_t {
    risk_funding_rate_t {
        num: rate.num(),
        den: rate.den(),
    }
}

fn decode_config(raw: &risk_funding_config_t) -> Result<FundingConfig, risk_status_t> {
    check_struct_size::<risk_funding_config_t>(raw.struct_size)?;
    let max_rate = if decode_bool(raw.has_max_rate)? {
        Some(decode_rate(raw.max_rate)?)
    } else {
        None
    };
    let max_paid = if decode_bool(raw.has_max_paid)? {
        Some(FundingPaidLimit {
            mode: match raw.max_paid_mode {
                RISK_FUNDING_PAID_MODE_NET => FundingPaidMode::Net,
                RISK_FUNDING_PAID_MODE_GROSS => FundingPaidMode::Gross,
                _ => return Err(RISK_STATUS_INVALID_ENUM),
            },
            max_quanta: raw.max_paid_quanta.to_u128(),
        })
    } else {
        None
    };
    Ok(FundingConfig {
        reserve_payments: raw.reserve_payments,
        payment_interval_ns: raw.payment_interval_ns,
        max_rate,
        max_paid,
        max_rate_age_ns: raw.max_rate_age_ns,
        max_index_age_ns: raw.max_index_age_ns,
    })
}

fn decode_data(raw: &risk_funding_data_t) -> Result<FundingData, risk_status_t> {
    check_struct_size::<risk_funding_data_t>(raw.struct_size)?;
    Ok(FundingData {
        rate: decode_rate(raw.rate)?,
        timestamp: TimestampNs(raw.timestamp_ns),
        next_payment: TimestampNs(raw.next_payment_ns),
        index_price: TimedPrice {
            price_ticks: raw.index_price_ticks.to_u128(),
            timestamp: TimestampNs(raw.index_timestamp_ns),
        },
    })
}

/// Sets the funding reserve and the funding limits of `instrument_id`, with its first data.
///
/// The counters of its positions are kept. An invalid configuration changes nothing.
///
/// # Safety
/// `gate` must be a valid non-null handle; `config` and `data` valid, aligned, readable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_set_funding(
    gate: *mut risk_admission_gate_t,
    instrument_id: u64,
    config: *const risk_funding_config_t,
    data: *const risk_funding_data_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        if config.is_null() || data.is_null() {
            return Err(RISK_STATUS_NULL_POINTER);
        }
        // SAFETY: both pointers are non-null; caller guarantees they are readable.
        let (config, data) = unsafe { (&*config, &*data) };
        g.inner
            .set_funding(
                InstrumentId(instrument_id),
                decode_config(config)?,
                decode_data(data)?,
            )
            .map_err(|e| record_risk_error(&e))
    })
}

/// Removes the reserve, the limits and the counters of `instrument_id`.
///
/// Writes `1` to `*out_removed`, or `0` if the instrument had none.
///
/// # Safety
/// `gate` must be a valid non-null handle and `out_removed` a valid, writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_clear_funding(
    gate: *mut risk_admission_gate_t,
    instrument_id: u64,
    out_removed: *mut u8,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        // SAFETY: Caller guarantees `out_removed` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_removed)? };
        *out_ref = u8::from(g.inner.clear_funding(InstrumentId(instrument_id)));
        Ok(())
    })
}

/// Supplies a new rate and index price.
///
/// Each one replaces the current one only if it is not older. Writes `1` to `*out_accepted` if the
/// rate was accepted, or `0` if it is older than the current one.
///
/// # Safety
/// `gate` must be a valid non-null handle, `data` a valid, aligned, readable pointer, and
/// `out_accepted` a valid, writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_update_funding(
    gate: *mut risk_admission_gate_t,
    instrument_id: u64,
    data: *const risk_funding_data_t,
    out_accepted: *mut u8,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        if data.is_null() {
            return Err(RISK_STATUS_NULL_POINTER);
        }
        // SAFETY: Caller guarantees `out_accepted` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_accepted)? };
        // SAFETY: `data` is non-null; caller guarantees it is readable.
        let data = decode_data(unsafe { &*data })?;
        let accepted = g
            .inner
            .update_funding(InstrumentId(instrument_id), data)
            .map_err(|e| record_risk_error(&e))?;
        *out_ref = u8::from(accepted);
        Ok(())
    })
}

/// Records a funding payment that the host has already applied to the balance.
///
/// The reserve stops covering it. Writes `1` to `*out_counted`, or `0` if its identifier is not
/// greater than the last one of the position, and then nothing changes.
///
/// # Safety
/// `gate` must be a valid non-null handle, `payment` a valid, aligned, readable pointer, and
/// `out_counted` a valid, writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_record_funding_payment(
    gate: *mut risk_admission_gate_t,
    account_id: u64,
    instrument_id: u64,
    payment: *const risk_funding_payment_t,
    out_counted: *mut u8,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        if payment.is_null() {
            return Err(RISK_STATUS_NULL_POINTER);
        }
        // SAFETY: Caller guarantees `out_counted` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_counted)? };
        // SAFETY: `payment` is non-null; caller guarantees it is readable.
        let raw = unsafe { &*payment };
        let counted = g
            .inner
            .record_funding_payment(
                AccountId(account_id),
                InstrumentId(instrument_id),
                FundingPayment {
                    id: raw.id,
                    timestamp: TimestampNs(raw.timestamp_ns),
                    position_lots: raw.position_lots,
                    amount_quanta: raw.amount_quanta.to_i128(),
                },
            )
            .map_err(|e| record_risk_error(&e))?;
        *out_ref = u8::from(counted);
        Ok(())
    })
}

/// Restarts the counters of a position whose close the gate did not see.
///
/// Writes `1` to `*out_restarted`, or `0` if the position had no counters.
///
/// # Safety
/// `gate` must be a valid non-null handle and `out_restarted` a valid, writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_restart_funding_counters(
    gate: *mut risk_admission_gate_t,
    account_id: u64,
    instrument_id: u64,
    out_restarted: *mut u8,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        // SAFETY: Caller guarantees `out_restarted` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_restarted)? };
        *out_ref = u8::from(
            g.inner
                .restart_funding_counters(AccountId(account_id), InstrumentId(instrument_id)),
        );
        Ok(())
    })
}

/// Reserves memory for the counters of `additional` more positions.
///
/// # Safety
/// `gate` must be a valid non-null handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_reserve_funding_positions(
    gate: *mut risk_admission_gate_t,
    additional: u32,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        g.inner.reserve_funding_positions(additional as usize);
        Ok(())
    })
}

/// Writes the funding of the position of an account since it was opened.
///
/// # Safety
/// `gate` must be a valid non-null handle and `out_paid` a valid, aligned, writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_funding_paid(
    gate: *const risk_admission_gate_t,
    account_id: u64,
    instrument_id: u64,
    out_paid: *mut risk_funding_paid_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &*gate };
    guard_ref(g.poisoned, || {
        // SAFETY: Caller guarantees `out_paid` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_paid)? };
        let paid = g
            .inner
            .funding()
            .paid(AccountId(account_id), InstrumentId(instrument_id));
        *out_ref = risk_funding_paid_t {
            paid_quanta: risk_u128_t::from_u128(paid.paid_quanta),
            received_quanta: risk_u128_t::from_u128(paid.received_quanta),
            last_payment_id: paid.last_payment_id.unwrap_or(0),
            has_last_payment: u8::from(paid.last_payment_id.is_some()),
            _pad: [0; 7],
        };
        Ok(())
    })
}

/// Writes the terms that the reserve of an account uses now.
///
/// Returns `RISK_STATUS_INVALID_INPUT` if the instrument has no reserve.
///
/// # Safety
/// `gate` must be a valid non-null handle and `out_terms` a valid, aligned, writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_funding_terms(
    gate: *const risk_admission_gate_t,
    account_id: u64,
    instrument_id: u64,
    out_terms: *mut risk_funding_terms_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &*gate };
    guard_ref(g.poisoned, || {
        // SAFETY: Caller guarantees `out_terms` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_terms)? };
        let Some(terms) = g
            .inner
            .funding()
            .terms(AccountId(account_id), InstrumentId(instrument_id))
        else {
            return Err(set_last_error_msg(
                RISK_STATUS_INVALID_INPUT,
                "instrument has no funding reserve",
            ));
        };
        *out_ref = risk_funding_terms_t {
            rate: encode_rate(terms.rate),
            payments: terms.payments,
            _pad: 0,
            index_price_ticks: risk_u128_t::from_u128(terms.index_price_ticks),
        };
        Ok(())
    })
}
