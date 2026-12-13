//! C11 FFI bindings for rate limiters (`ScaledTokenBucket`, `RingSlidingWindow`,
//! `BucketedSlidingWindow`, and `check_otr`).

#![allow(non_camel_case_types)]

use risk_core::prelude::*;

use crate::error::{RISK_STATUS_NULL_POINTER, record_risk_error, risk_status_t};
use crate::guard::{
    check_struct_size, destroy_boxed, guard_call, guard_mut, guard_ref, validate_out_ptr,
};
use crate::types::{decode_bool, risk_otr_config_t, risk_u128_t};

/// Opaque handle wrapping a [`ScaledTokenBucket`].
pub struct risk_token_bucket_t {
    pub(crate) inner: ScaledTokenBucket,
    pub(crate) poisoned: bool,
}

/// Opaque handle wrapping a [`RingSlidingWindow`].
pub struct risk_ring_window_t {
    pub(crate) inner: RingSlidingWindow,
    pub(crate) poisoned: bool,
}

/// Opaque handle wrapping a [`BucketedSlidingWindow`].
pub struct risk_bucketed_window_t {
    pub(crate) inner: BucketedSlidingWindow,
    pub(crate) poisoned: bool,
}

/// Creates a new [`risk_token_bucket_t`].
///
/// # Safety
/// `out_bucket` must be a valid, aligned, writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_token_bucket_create(
    capacity: u64,
    rate_per_sec: u64,
    initial_ts_ns: u64,
    exempt_cancels: u8,
    out_bucket: *mut *mut risk_token_bucket_t,
) -> risk_status_t {
    guard_call(|| {
        // SAFETY: Caller guarantees `out_bucket` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_bucket)? };
        let exempt = decode_bool(exempt_cancels)?;
        let inner =
            ScaledTokenBucket::new(capacity, rate_per_sec, TimestampNs(initial_ts_ns), exempt)
                .map_err(|e| record_risk_error(&e))?;
        *out_ref = Box::into_raw(Box::new(risk_token_bucket_t {
            inner,
            poisoned: false,
        }));
        Ok(())
    })
}

/// Destroys a [`risk_token_bucket_t`] handle. Passing `NULL` is a safe no-op.
///
/// # Safety
/// `bucket` must be `NULL` or a pointer returned by [`risk_token_bucket_create`] not yet destroyed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_token_bucket_destroy(bucket: *mut risk_token_bucket_t) {
    // SAFETY: Caller passes ownership from `risk_token_bucket_create` or NULL.
    unsafe { destroy_boxed(bucket) };
}

/// Refills scaled tokens deterministically up to `now_ns`.
///
/// # Safety
/// `bucket` must be a valid non-null handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_token_bucket_refill(
    bucket: *mut risk_token_bucket_t,
    now_ns: u64,
) -> risk_status_t {
    if bucket.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `bucket` is non-null; caller guarantees valid handle and synchronization.
    let b = unsafe { &mut *bucket };
    guard_mut(&mut b.poisoned, || {
        b.inner
            .refill(TimestampNs(now_ns))
            .map_err(|e| record_risk_error(&e))
    })
}

/// Attempts to consume `cost` tokens at `now_ns`; writes `1` if allowed or `0` if rate-limited.
///
/// # Safety
/// `bucket` and `out_allowed` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_token_bucket_try_consume(
    bucket: *mut risk_token_bucket_t,
    now_ns: u64,
    cost: u64,
    is_cancel: u8,
    out_allowed: *mut u8,
) -> risk_status_t {
    if bucket.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `bucket` is non-null; caller guarantees valid handle and synchronization.
    let b = unsafe { &mut *bucket };
    guard_mut(&mut b.poisoned, || {
        // SAFETY: Caller guarantees `out_allowed` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_allowed)? };
        let cancel = decode_bool(is_cancel)?;
        let allowed = b
            .inner
            .try_consume(TimestampNs(now_ns), cost, cancel)
            .map_err(|e| record_risk_error(&e))?;
        *out_ref = u8::from(allowed);
        Ok(())
    })
}

/// Returns current scaled token balance (`10^-9` token units).
///
/// # Safety
/// `bucket` and `out_tokens` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_token_bucket_scaled_tokens(
    bucket: *const risk_token_bucket_t,
    out_tokens: *mut risk_u128_t,
) -> risk_status_t {
    if bucket.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `bucket` is non-null; caller guarantees valid handle.
    let b = unsafe { &*bucket };
    guard_ref(b.poisoned, || {
        // SAFETY: Caller guarantees `out_tokens` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_tokens)? };
        *out_ref = risk_u128_t::from_u128(b.inner.scaled_tokens());
        Ok(())
    })
}

/// Returns whole integer available tokens (`floor`).
///
/// # Safety
/// `bucket` and `out_tokens` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_token_bucket_whole_tokens(
    bucket: *const risk_token_bucket_t,
    out_tokens: *mut u64,
) -> risk_status_t {
    if bucket.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `bucket` is non-null; caller guarantees valid handle.
    let b = unsafe { &*bucket };
    guard_ref(b.poisoned, || {
        // SAFETY: Caller guarantees `out_tokens` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_tokens)? };
        *out_ref = b.inner.whole_tokens();
        Ok(())
    })
}

/// Creates a new [`risk_ring_window_t`].
///
/// # Safety
/// `out_window` must be a valid, aligned, writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_ring_window_create(
    max_commands: usize,
    window_ns: u64,
    exempt_cancels: u8,
    out_window: *mut *mut risk_ring_window_t,
) -> risk_status_t {
    guard_call(|| {
        // SAFETY: Caller guarantees `out_window` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_window)? };
        let exempt = decode_bool(exempt_cancels)?;
        let inner = RingSlidingWindow::new(max_commands, window_ns, exempt)
            .map_err(|e| record_risk_error(&e))?;
        *out_ref = Box::into_raw(Box::new(risk_ring_window_t {
            inner,
            poisoned: false,
        }));
        Ok(())
    })
}

/// Destroys a [`risk_ring_window_t`] handle. Passing `NULL` is a safe no-op.
///
/// # Safety
/// `window` must be `NULL` or a pointer returned by [`risk_ring_window_create`] not yet destroyed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_ring_window_destroy(window: *mut risk_ring_window_t) {
    // SAFETY: Caller passes ownership from `risk_ring_window_create` or NULL.
    unsafe { destroy_boxed(window) };
}

/// Evaluates whether a command at `now_ns` is permitted and records it if allowed.
///
/// # Safety
/// `window` and `out_allowed` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_ring_window_check_and_record(
    window: *mut risk_ring_window_t,
    now_ns: u64,
    is_cancel: u8,
    out_allowed: *mut u8,
) -> risk_status_t {
    if window.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `window` is non-null; caller guarantees valid handle and synchronization.
    let w = unsafe { &mut *window };
    guard_mut(&mut w.poisoned, || {
        // SAFETY: Caller guarantees `out_allowed` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_allowed)? };
        let cancel = decode_bool(is_cancel)?;
        *out_ref = u8::from(w.inner.check_and_record(TimestampNs(now_ns), cancel));
        Ok(())
    })
}

/// Returns the number of commands currently inside the active sliding window.
///
/// # Safety
/// `window` and `out_count` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_ring_window_current_count(
    window: *const risk_ring_window_t,
    out_count: *mut usize,
) -> risk_status_t {
    if window.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `window` is non-null; caller guarantees valid handle.
    let w = unsafe { &*window };
    guard_ref(w.poisoned, || {
        // SAFETY: Caller guarantees `out_count` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_count)? };
        *out_ref = w.inner.current_count();
        Ok(())
    })
}

/// Creates a new [`risk_bucketed_window_t`].
///
/// # Safety
/// `out_window` must be a valid, aligned, writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_bucketed_window_create(
    max_commands: u64,
    window_ns: u64,
    num_buckets: usize,
    exempt_cancels: u8,
    out_window: *mut *mut risk_bucketed_window_t,
) -> risk_status_t {
    guard_call(|| {
        // SAFETY: Caller guarantees `out_window` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_window)? };
        let exempt = decode_bool(exempt_cancels)?;
        let inner = BucketedSlidingWindow::new(max_commands, window_ns, num_buckets, exempt)
            .map_err(|e| record_risk_error(&e))?;
        *out_ref = Box::into_raw(Box::new(risk_bucketed_window_t {
            inner,
            poisoned: false,
        }));
        Ok(())
    })
}

/// Destroys a [`risk_bucketed_window_t`] handle. Passing `NULL` is a safe no-op.
///
/// # Safety
/// `window` must be `NULL` or a pointer returned by [`risk_bucketed_window_create`] not yet destroyed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_bucketed_window_destroy(window: *mut risk_bucketed_window_t) {
    // SAFETY: Caller passes ownership from `risk_bucketed_window_create` or NULL.
    unsafe { destroy_boxed(window) };
}

/// Evaluates whether a command at `now_ns` is permitted and records it if allowed.
///
/// # Safety
/// `window` and `out_allowed` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_bucketed_window_check_and_record(
    window: *mut risk_bucketed_window_t,
    now_ns: u64,
    is_cancel: u8,
    out_allowed: *mut u8,
) -> risk_status_t {
    if window.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `window` is non-null; caller guarantees valid handle and synchronization.
    let w = unsafe { &mut *window };
    guard_mut(&mut w.poisoned, || {
        // SAFETY: Caller guarantees `out_allowed` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_allowed)? };
        let cancel = decode_bool(is_cancel)?;
        *out_ref = u8::from(w.inner.check_and_record(TimestampNs(now_ns), cancel));
        Ok(())
    })
}

/// Evaluates whether a new order respects the regulatory Order-to-Trade Ratio (OTR) cap.
///
/// # Safety
/// `cfg` and `out_allowed` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_check_otr(
    order_messages: u64,
    fills: u64,
    cfg: *const risk_otr_config_t,
    is_cancel: u8,
    is_reduce_only: u8,
    out_allowed: *mut u8,
) -> risk_status_t {
    guard_call(|| {
        if cfg.is_null() {
            return Err(RISK_STATUS_NULL_POINTER);
        }
        // SAFETY: Caller guarantees `out_allowed` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_allowed)? };
        // SAFETY: `cfg` is non-null and valid for reads.
        let raw = unsafe { &*cfg };
        check_struct_size::<risk_otr_config_t>(raw.struct_size)?;
        let core_cfg = OtrConfig {
            free_allowance: raw.free_allowance,
            max_ratio: raw.max_ratio,
            exempt_reduce_only: decode_bool(raw.exempt_reduce_only)?,
        };
        let cancel = decode_bool(is_cancel)?;
        let reduce_only = decode_bool(is_reduce_only)?;
        *out_ref = u8::from(check_otr(
            order_messages,
            fills,
            &core_cfg,
            cancel,
            reduce_only,
        ));
        Ok(())
    })
}
