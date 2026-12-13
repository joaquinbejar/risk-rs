//! FFI boundary guards: `catch_unwind`, handle poisoning, `struct_size`, and slice validation.

use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::error::{
    RISK_STATUS_INTERNAL_PANIC, RISK_STATUS_INVALID_ALIGNMENT, RISK_STATUS_INVALID_STRUCT_SIZE,
    RISK_STATUS_NULL_POINTER, RISK_STATUS_OK, RISK_STATUS_POISONED, clear_last_error,
    ensure_last_error_msg, risk_status_t, set_last_error_msg,
};

/// Validates `actual == sizeof(T)` against ABI `0.1` exact struct size allowlist.
#[inline]
pub(crate) fn check_struct_size<T>(actual: u32) -> Result<(), risk_status_t> {
    #[allow(clippy::cast_possible_truncation)]
    let expected = core::mem::size_of::<T>() as u32;
    if actual != expected {
        return Err(RISK_STATUS_INVALID_STRUCT_SIZE);
    }
    Ok(())
}

/// Validates a caller-provided raw slice `(ptr, len)`.
///
/// - `(NULL, 0)` is explicitly allowed and returns `Ok(&[])`.
/// - `(NULL, len > 0)` returns `Err(RISK_STATUS_NULL_POINTER)`.
/// - Misaligned `ptr` or `len * sizeof(T) > isize::MAX` returns `Err(RISK_STATUS_INVALID_ALIGNMENT)`.
///
/// # Safety
/// When `len > 0`, `ptr` must point to `len` valid, initialized, readable `T` elements.
#[inline]
pub(crate) unsafe fn decode_slice<'a, T>(
    ptr: *const T,
    len: usize,
) -> Result<&'a [T], risk_status_t> {
    if len == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() {
        return Err(RISK_STATUS_NULL_POINTER);
    }
    if !(ptr as usize).is_multiple_of(core::mem::align_of::<T>()) {
        return Err(RISK_STATUS_INVALID_ALIGNMENT);
    }
    let Some(byte_len) = len.checked_mul(core::mem::size_of::<T>()) else {
        return Err(RISK_STATUS_INVALID_ALIGNMENT);
    };
    if byte_len > isize::MAX as usize {
        return Err(RISK_STATUS_INVALID_ALIGNMENT);
    }
    // SAFETY: `ptr` is non-null, properly aligned for `T`, and `len * sizeof(T) <= isize::MAX`.
    Ok(unsafe { core::slice::from_raw_parts(ptr, len) })
}

/// Validates an output pointer `out` is non-null and aligned for `T`.
///
/// # Safety
/// When non-null, `out` must point to writable memory for `T`.
#[inline]
pub(crate) unsafe fn validate_out_ptr<'a, T>(out: *mut T) -> Result<&'a mut T, risk_status_t> {
    if out.is_null() {
        return Err(RISK_STATUS_NULL_POINTER);
    }
    if !(out as usize).is_multiple_of(core::mem::align_of::<T>()) {
        return Err(RISK_STATUS_INVALID_ALIGNMENT);
    }
    // SAFETY: `out` is non-null and properly aligned; caller guarantees writable storage.
    Ok(unsafe { &mut *out })
}

/// Returns default error description for an FFI status code when none was recorded yet.
pub(crate) const fn default_status_msg(status: risk_status_t) -> &'static str {
    match status {
        RISK_STATUS_NULL_POINTER => "null pointer passed to FFI function",
        RISK_STATUS_INVALID_STRUCT_SIZE => "invalid struct_size for ABI 0.1",
        RISK_STATUS_INVALID_ALIGNMENT => "invalid pointer alignment or byte-length overflow",
        crate::error::RISK_STATUS_INVALID_ENUM => "invalid enum or boolean discriminant",
        crate::error::RISK_STATUS_HOLD_EXPIRED_OR_INVALID => {
            "hold or replay token expired or invalid"
        }
        crate::error::RISK_STATUS_HOLD_TABLE_FULL => "admission gate pending hold table is full",
        crate::error::RISK_STATUS_PRIVILEGED_CAP_INVALID => {
            "privileged capability does not belong to this gate"
        }
        RISK_STATUS_POISONED => "handle is poisoned by an earlier panic",
        RISK_STATUS_INTERNAL_PANIC => "internal Rust panic caught at FFI boundary",
        _ => "risk-ffi operation failed",
    }
}

/// Executes a stateless or constructor FFI operation inside `catch_unwind`.
#[inline]
pub(crate) fn guard_call<F>(f: F) -> risk_status_t
where
    F: FnOnce() -> Result<(), risk_status_t>,
{
    clear_last_error();
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(())) => {
            clear_last_error();
            RISK_STATUS_OK
        }
        Ok(Err(code)) => {
            // If `record_risk_error` already populated TLS for `code`, don't overwrite its detail.
            let _ = set_last_error_if_unset_or_different(code);
            code
        }
        Err(_) => set_last_error_msg(RISK_STATUS_INTERNAL_PANIC, "internal Rust panic caught"),
    }
}

/// Executes a read-only handle FFI operation inside `catch_unwind`, checking `poisoned`.
#[inline]
pub(crate) fn guard_ref<F>(poisoned: bool, f: F) -> risk_status_t
where
    F: FnOnce() -> Result<(), risk_status_t>,
{
    if poisoned {
        return set_last_error_msg(RISK_STATUS_POISONED, "handle is poisoned");
    }
    guard_call(f)
}

/// Executes a mutable handle FFI operation inside `catch_unwind`, poisoning `poisoned` on panic.
#[inline]
pub(crate) fn guard_mut<F>(poisoned: &mut bool, f: F) -> risk_status_t
where
    F: FnOnce() -> Result<(), risk_status_t>,
{
    if *poisoned {
        return set_last_error_msg(RISK_STATUS_POISONED, "handle is poisoned");
    }
    clear_last_error();
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(())) => {
            clear_last_error();
            RISK_STATUS_OK
        }
        Ok(Err(code)) => set_last_error_if_unset_or_different(code),
        Err(_) => {
            *poisoned = true;
            set_last_error_msg(
                RISK_STATUS_INTERNAL_PANIC,
                "internal Rust panic caught; handle poisoned",
            )
        }
    }
}

/// Helper that records a generic message only when TLS doesn't already hold a richer error for `code`.
#[inline]
fn set_last_error_if_unset_or_different(code: risk_status_t) -> risk_status_t {
    ensure_last_error_msg(code, default_status_msg(code))
}

/// Destroys a `Box`-allocated opaque handle inside `catch_unwind`, ignoring `NULL`.
///
/// # Safety
/// When non-null, `ptr` must have been allocated via `Box::into_raw` and not yet freed.
#[inline]
pub(crate) unsafe fn destroy_boxed<T>(ptr: *mut T) {
    if ptr.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `ptr` is non-null and owned from `Box::into_raw`.
        drop(unsafe { Box::from_raw(ptr) });
    }));
}
