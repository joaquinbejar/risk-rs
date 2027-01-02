//! C11 FFI bindings for [`BorrowTracker`] and [`LuldBreaker`].

#![allow(non_camel_case_types)]

use risk_core::prelude::*;

use crate::error::{RISK_STATUS_NULL_POINTER, record_risk_error, risk_status_t};
use crate::guard::{destroy_boxed, guard_call, guard_mut, guard_ref, validate_out_ptr};
use crate::types::{risk_i128_t, risk_u128_t, risk_verdict_t, write_verdict};

/// Opaque handle wrapping a [`BorrowTracker`].
pub struct risk_borrow_tracker_t {
    pub(crate) inner: BorrowTracker,
    pub(crate) poisoned: bool,
}

/// Opaque handle wrapping a [`LuldBreaker`].
pub struct risk_luld_breaker_t {
    pub(crate) inner: LuldBreaker,
    pub(crate) poisoned: bool,
}

/// Computes the open order limit earned by `traded_volume`:
/// `min(cap, base + traded_volume / volume_step)`.
///
/// Returns `RISK_STATUS_INVALID_CONFIG` if `volume_step == 0` or `cap < base`.
///
/// # Safety
/// `out_limit` must be a valid, aligned, writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_open_order_limit_at(
    base: u32,
    volume_step: risk_u128_t,
    cap: u32,
    traded_volume: risk_u128_t,
    out_limit: *mut u32,
) -> risk_status_t {
    guard_call(|| {
        // SAFETY: Caller guarantees `out_limit` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_limit)? };
        *out_ref = OpenOrderSchedule {
            base,
            volume_step: volume_step.to_u128(),
            cap,
        }
        .limit_at(traded_volume.to_u128())
        .map_err(|e| record_risk_error(&e))?;
        Ok(())
    })
}

/// Creates a new empty [`risk_borrow_tracker_t`].
///
/// # Safety
/// `out_tracker` must be a valid, aligned, writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_borrow_tracker_create(
    out_tracker: *mut *mut risk_borrow_tracker_t,
) -> risk_status_t {
    guard_call(|| {
        // SAFETY: Caller guarantees `out_tracker` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_tracker)? };
        *out_ref = Box::into_raw(Box::new(risk_borrow_tracker_t {
            inner: BorrowTracker::new(),
            poisoned: false,
        }));
        Ok(())
    })
}

/// Destroys a [`risk_borrow_tracker_t`] handle. Passing `NULL` is a safe no-op.
///
/// # Safety
/// `tracker` must be `NULL` or a pointer returned by [`risk_borrow_tracker_create`] not yet destroyed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_borrow_tracker_destroy(tracker: *mut risk_borrow_tracker_t) {
    // SAFETY: Caller passes ownership from `risk_borrow_tracker_create` or NULL.
    unsafe { destroy_boxed(tracker) };
}

/// Sets located borrow capacity in integer lots for `(account_id, asset_id)`.
///
/// # Safety
/// `tracker` must be a valid non-null handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_borrow_tracker_set_allocated_borrow(
    tracker: *mut risk_borrow_tracker_t,
    account_id: u64,
    asset_id: u64,
    qty: u64,
) -> risk_status_t {
    if tracker.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `tracker` is non-null; caller guarantees valid handle and synchronization.
    let t = unsafe { &mut *tracker };
    guard_mut(&mut t.poisoned, || {
        t.inner
            .set_allocated_borrow(AccountId(account_id), AssetId(asset_id), qty);
        Ok(())
    })
}

/// Reads current allocated borrow capacity for `(account_id, asset_id)`.
///
/// # Safety
/// `tracker` and `out_qty` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_borrow_tracker_allocated_borrow(
    tracker: *const risk_borrow_tracker_t,
    account_id: u64,
    asset_id: u64,
    out_qty: *mut u64,
) -> risk_status_t {
    if tracker.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `tracker` is non-null; caller guarantees valid handle.
    let t = unsafe { &*tracker };
    guard_ref(t.poisoned, || {
        // SAFETY: Caller guarantees `out_qty` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_qty)? };
        *out_ref = t
            .inner
            .allocated_borrow(AccountId(account_id), AssetId(asset_id));
        Ok(())
    })
}

/// Verifies that a short sell stays within allocated borrow and writes the verdict to `out_verdict`.
///
/// Caller must set `out_verdict->struct_size = sizeof(risk_verdict_t)` before calling.
///
/// # Safety
/// `tracker` and `out_verdict` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_borrow_tracker_check_short_locate(
    tracker: *const risk_borrow_tracker_t,
    account_id: u64,
    asset_id: u64,
    current_position: risk_i128_t,
    resting_short_sells: u64,
    sell_qty: u64,
    out_verdict: *mut risk_verdict_t,
) -> risk_status_t {
    if tracker.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `tracker` is non-null; caller guarantees valid handle.
    let t = unsafe { &*tracker };
    guard_ref(t.poisoned, || {
        let verdict = match t.inner.check_short_locate(
            AccountId(account_id),
            AssetId(asset_id),
            current_position.to_i128(),
            resting_short_sells,
            sell_qty,
        ) {
            Ok(()) => RiskVerdict::Approved,
            Err(r) => RiskVerdict::Rejected(r),
        };
        // SAFETY: Caller guarantees `out_verdict` is writable when non-null.
        unsafe { write_verdict(out_verdict, verdict) }
    })
}

/// Creates a new [`risk_luld_breaker_t`] with anchor `initial_price_ticks` at `now_ns`.
///
/// # Safety
/// `out_breaker` must be a valid, aligned, writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_luld_breaker_create(
    threshold_bps: u32,
    window_ns: u64,
    cooldown_ns: u64,
    initial_price_ticks: risk_u128_t,
    now_ns: u64,
    out_breaker: *mut *mut risk_luld_breaker_t,
) -> risk_status_t {
    guard_call(|| {
        // SAFETY: Caller guarantees `out_breaker` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_breaker)? };
        let inner = LuldBreaker::new(
            threshold_bps,
            window_ns,
            cooldown_ns,
            initial_price_ticks.to_u128(),
            TimestampNs(now_ns),
        )
        .map_err(|e| record_risk_error(&e))?;
        *out_ref = Box::into_raw(Box::new(risk_luld_breaker_t {
            inner,
            poisoned: false,
        }));
        Ok(())
    })
}

/// Destroys a [`risk_luld_breaker_t`] handle. Passing `NULL` is a safe no-op.
///
/// # Safety
/// `breaker` must be `NULL` or a pointer returned by [`risk_luld_breaker_create`] not yet destroyed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_luld_breaker_destroy(breaker: *mut risk_luld_breaker_t) {
    // SAFETY: Caller passes ownership from `risk_luld_breaker_create` or NULL.
    unsafe { destroy_boxed(breaker) };
}

/// Returns `1` in `out_halted` if currently inside a LULD cooldown halt at `now_ns`.
///
/// # Safety
/// `breaker` and `out_halted` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_luld_breaker_is_halted(
    breaker: *const risk_luld_breaker_t,
    now_ns: u64,
    out_halted: *mut u8,
) -> risk_status_t {
    if breaker.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `breaker` is non-null; caller guarantees valid handle.
    let b = unsafe { &*breaker };
    guard_ref(b.poisoned, || {
        // SAFETY: Caller guarantees `out_halted` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_halted)? };
        *out_ref = u8::from(b.inner.is_halted(TimestampNs(now_ns)));
        Ok(())
    })
}

/// Evaluates a new reference price tick, updates rolling anchor or trips cooldown, and writes `out_verdict`.
///
/// Caller must set `out_verdict->struct_size = sizeof(risk_verdict_t)` before calling.
///
/// # Safety
/// `breaker` and `out_verdict` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_luld_breaker_observe_price(
    breaker: *mut risk_luld_breaker_t,
    price_ticks: risk_u128_t,
    now_ns: u64,
    out_verdict: *mut risk_verdict_t,
) -> risk_status_t {
    if breaker.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `breaker` is non-null; caller guarantees valid handle and synchronization.
    let b = unsafe { &mut *breaker };
    guard_mut(&mut b.poisoned, || {
        let verdict = match b
            .inner
            .observe_price(price_ticks.to_u128(), TimestampNs(now_ns))
        {
            Ok(()) => RiskVerdict::Approved,
            Err(r) => RiskVerdict::Rejected(r),
        };
        // SAFETY: Caller guarantees `out_verdict` is writable when non-null.
        unsafe { write_verdict(out_verdict, verdict) }
    })
}
