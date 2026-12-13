//! C ABI status codes, exhaustive `RiskError` mapping, and thread-local typed error detail.

#![allow(non_camel_case_types)]

use core::cell::UnsafeCell;
use core::ffi::c_char;
use core::fmt::Write as _;

use risk_core::RiskError;

use crate::guard::check_struct_size;
use crate::types::{encode_scope_key, risk_scope_kind_t};

/// C ABI status code (`int32_t`). Operational errors are negative; `0` is success.
pub type risk_status_t = i32;

/// Operation succeeded.
pub const RISK_STATUS_OK: risk_status_t = 0;
/// Required pointer argument was `NULL` (or `NULL` with `len > 0`).
pub const RISK_STATUS_NULL_POINTER: risk_status_t = -1;
/// `struct_size` not in accepted prefix list.
pub const RISK_STATUS_INVALID_STRUCT_SIZE: risk_status_t = -2;
/// Caller-supplied output buffer too small.
pub const RISK_STATUS_BUFFER_TOO_SMALL: risk_status_t = -3;
/// Unknown discriminant for a C enum or non-`{0, 1}` boolean byte.
pub const RISK_STATUS_INVALID_ENUM: risk_status_t = -4;
/// Misaligned pointer or byte-length overflow.
pub const RISK_STATUS_INVALID_ALIGNMENT: risk_status_t = -5;
/// `RiskError::InvalidConfig`.
pub const RISK_STATUS_INVALID_CONFIG: risk_status_t = -10;
/// `RiskError::InvalidInput`.
pub const RISK_STATUS_INVALID_INPUT: risk_status_t = -11;
/// `RiskError::ArithmeticOverflow`.
pub const RISK_STATUS_ARITHMETIC_OVERFLOW: risk_status_t = -12;
/// `RiskError::HostView`.
pub const RISK_STATUS_HOST_VIEW_ERROR: risk_status_t = -13;
/// `RiskError::FeeModel`.
pub const RISK_STATUS_FEE_MODEL_ERROR: risk_status_t = -14;
/// `RiskError::MarginOracle`.
pub const RISK_STATUS_MARGIN_ORACLE_ERROR: risk_status_t = -15;
/// `RiskError::ReconciliationMismatch`.
pub const RISK_STATUS_RECONCILIATION_MISMATCH: risk_status_t = -16;
/// `RiskError::OrderNotFound`.
pub const RISK_STATUS_ORDER_NOT_FOUND: risk_status_t = -17;
/// Invalid, cross-gate, or already-consumed `HoldToken` / `ReplayToken`.
pub const RISK_STATUS_HOLD_EXPIRED_OR_INVALID: risk_status_t = -40;
/// Pre-allocated `pending_holds` slot table on `risk_admission_gate_t` is full.
pub const RISK_STATUS_HOLD_TABLE_FULL: risk_status_t = -41;
/// `PrivilegedCap` does not belong to this `AdmissionGate` (`gate_id` mismatch).
pub const RISK_STATUS_PRIVILEGED_CAP_INVALID: risk_status_t = -42;
/// Handle caught a Rust panic in a previous call and is permanently poisoned.
pub const RISK_STATUS_POISONED: risk_status_t = -98;
/// Rust panic caught at FFI boundary during this call (handle is now poisoned).
pub const RISK_STATUS_INTERNAL_PANIC: risk_status_t = -99;

/// Inline NUL-terminated typed error detail populated by `risk_last_error_detail`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct risk_error_detail_t {
    /// Caller-populated `sizeof(risk_error_detail_t)`.
    pub struct_size: u32,
    /// Status code of the last recorded error (`RISK_STATUS_OK` if none).
    pub status: risk_status_t,
    /// Scope kind for `RISK_STATUS_RECONCILIATION_MISMATCH`.
    pub reconciliation_scope_kind: risk_scope_kind_t,
    /// Ledger count recorded by `ScopeOrderLedger` for `RISK_STATUS_RECONCILIATION_MISMATCH`.
    pub reconciliation_ledger: u32,
    /// Host count reported for `RISK_STATUS_RECONCILIATION_MISMATCH`.
    pub reconciliation_host: u32,
    /// `1` if `reconciliation_*` fields are populated.
    pub has_reconciliation_mismatch: u8,
    /// `1` if `order_not_found_id` is populated.
    pub has_order_not_found: u8,
    /// Explicit zero padding.
    pub _pad: [u8; 2],
    /// Scope ID for `RISK_STATUS_RECONCILIATION_MISMATCH`.
    pub reconciliation_scope_id: u64,
    /// Order ID for `RISK_STATUS_ORDER_NOT_FOUND`.
    pub order_not_found_id: u64,
    /// Length in bytes of `message` excluding trailing NUL (`0..=255`).
    pub message_len: u32,
    /// Explicit zero padding.
    pub _pad2: u32,
    /// Inline NUL-terminated UTF-8 error message buffer.
    pub message: [c_char; 256],
}

impl risk_error_detail_t {
    const fn empty() -> Self {
        Self {
            struct_size: core::mem::size_of::<Self>() as u32,
            status: RISK_STATUS_OK,
            reconciliation_scope_kind: 0,
            reconciliation_ledger: 0,
            reconciliation_host: 0,
            has_reconciliation_mismatch: 0,
            has_order_not_found: 0,
            _pad: [0; 2],
            reconciliation_scope_id: 0,
            order_not_found_id: 0,
            message_len: 0,
            _pad2: 0,
            message: [0; 256],
        }
    }
}

impl Default for risk_error_detail_t {
    fn default() -> Self {
        Self::empty()
    }
}

struct LastErrorCell {
    detail: UnsafeCell<risk_error_detail_t>,
}

impl LastErrorCell {
    const fn new() -> Self {
        Self {
            detail: UnsafeCell::new(risk_error_detail_t::empty()),
        }
    }
}

std::thread_local! {
    static LAST_ERROR: LastErrorCell = const { LastErrorCell::new() };
}

struct FixedMsgBuf<'a> {
    buf: &'a mut [c_char; 256],
    len: usize,
}

impl core::fmt::Write for FixedMsgBuf<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        // Reserve 1 byte for trailing NUL.
        let avail = 255usize.saturating_sub(self.len);
        let bytes = s.as_bytes();
        let mut n = bytes.len().min(avail);
        // Never slice through the middle of a UTF-8 codepoint.
        while n > 0 && !s.is_char_boundary(n) {
            n -= 1;
        }
        for i in 0..n {
            self.buf[self.len + i] = bytes[i] as c_char;
        }
        self.len += n;
        Ok(())
    }
}

fn write_msg_into(buf: &mut [c_char; 256], args: core::fmt::Arguments<'_>) -> u32 {
    let mut writer = FixedMsgBuf { buf, len: 0 };
    let _ = writer.write_fmt(args);
    let len = writer.len;
    buf[len] = 0;
    #[allow(clippy::cast_possible_truncation)]
    {
        len as u32
    }
}

/// Clears the thread-local error state with zero heap allocations.
#[inline]
pub(crate) fn clear_last_error() {
    LAST_ERROR.with(|cell| {
        // SAFETY: `LAST_ERROR` is thread-local and only accessed synchronously within FFI calls.
        let d = unsafe { &mut *cell.detail.get() };
        if d.status != RISK_STATUS_OK {
            d.status = RISK_STATUS_OK;
            d.has_reconciliation_mismatch = 0;
            d.has_order_not_found = 0;
            d.message_len = 0;
            d.message[0] = 0;
        }
    });
}

/// Records `msg` for `status` only if TLS does not already hold a detailed message for `status`.
#[inline]
pub(crate) fn ensure_last_error_msg(status: risk_status_t, msg: &str) -> risk_status_t {
    LAST_ERROR.with(|cell| {
        // SAFETY: `LAST_ERROR` is thread-local and only accessed synchronously within FFI calls.
        let d = unsafe { &mut *cell.detail.get() };
        if d.status == status && d.message_len > 0 {
            return;
        }
        *d = risk_error_detail_t::empty();
        d.status = status;
        d.message_len = write_msg_into(&mut d.message, format_args!("{msg}"));
    });
    status
}

/// Records a status code and message into the thread-local error buffer with zero heap allocations.
#[inline(never)]
pub(crate) fn set_last_error_msg(status: risk_status_t, msg: &str) -> risk_status_t {
    LAST_ERROR.with(|cell| {
        // SAFETY: `LAST_ERROR` is thread-local and only accessed synchronously within FFI calls.
        let d = unsafe { &mut *cell.detail.get() };
        *d = risk_error_detail_t::empty();
        d.status = status;
        d.message_len = write_msg_into(&mut d.message, format_args!("{msg}"));
    });
    status
}

/// Maps a [`RiskError`] exhaustively into `risk_status_t` and populates thread-local typed details.
#[inline(never)]
pub(crate) fn record_risk_error(err: &RiskError) -> risk_status_t {
    let status = map_risk_error(err);
    LAST_ERROR.with(|cell| {
        // SAFETY: `LAST_ERROR` is thread-local and only accessed synchronously within FFI calls.
        let d = unsafe { &mut *cell.detail.get() };
        *d = risk_error_detail_t::empty();
        d.status = status;
        match err {
            RiskError::ReconciliationMismatch {
                scope,
                ledger,
                host,
            } => {
                let encoded = encode_scope_key(*scope);
                d.has_reconciliation_mismatch = 1;
                d.reconciliation_scope_kind = encoded.kind;
                d.reconciliation_scope_id = encoded.id;
                d.reconciliation_ledger = *ledger;
                d.reconciliation_host = *host;
            }
            RiskError::OrderNotFound(order_id) => {
                d.has_order_not_found = 1;
                d.order_not_found_id = *order_id;
            }
            RiskError::InvalidConfig(_)
            | RiskError::InvalidInput(_)
            | RiskError::ArithmeticOverflow
            | RiskError::HostView(_)
            | RiskError::FeeModel(_)
            | RiskError::MarginOracle(_) => {}
        }
        d.message_len = write_msg_into(&mut d.message, format_args!("{err}"));
    });
    status
}

/// Maps a [`RiskError`] exhaustively (no wildcard) to `risk_status_t`.
#[inline]
#[must_use]
pub(crate) fn map_risk_error(err: &RiskError) -> risk_status_t {
    match err {
        RiskError::InvalidConfig(_) => RISK_STATUS_INVALID_CONFIG,
        RiskError::InvalidInput(_) => RISK_STATUS_INVALID_INPUT,
        RiskError::ArithmeticOverflow => RISK_STATUS_ARITHMETIC_OVERFLOW,
        RiskError::HostView(_) => RISK_STATUS_HOST_VIEW_ERROR,
        RiskError::FeeModel(_) => RISK_STATUS_FEE_MODEL_ERROR,
        RiskError::MarginOracle(_) => RISK_STATUS_MARGIN_ORACLE_ERROR,
        RiskError::ReconciliationMismatch { .. } => RISK_STATUS_RECONCILIATION_MISMATCH,
        RiskError::OrderNotFound(_) => RISK_STATUS_ORDER_NOT_FOUND,
    }
}

/// Returns a static NUL-terminated string describing `status`.
#[must_use]
#[unsafe(no_mangle)]
pub extern "C" fn risk_status_str(status: risk_status_t) -> *const c_char {
    let s: &'static [u8] = match status {
        RISK_STATUS_OK => b"OK\0",
        RISK_STATUS_NULL_POINTER => b"NULL_POINTER\0",
        RISK_STATUS_INVALID_STRUCT_SIZE => b"INVALID_STRUCT_SIZE\0",
        RISK_STATUS_BUFFER_TOO_SMALL => b"BUFFER_TOO_SMALL\0",
        RISK_STATUS_INVALID_ENUM => b"INVALID_ENUM\0",
        RISK_STATUS_INVALID_ALIGNMENT => b"INVALID_ALIGNMENT\0",
        RISK_STATUS_INVALID_CONFIG => b"INVALID_CONFIG\0",
        RISK_STATUS_INVALID_INPUT => b"INVALID_INPUT\0",
        RISK_STATUS_ARITHMETIC_OVERFLOW => b"ARITHMETIC_OVERFLOW\0",
        RISK_STATUS_HOST_VIEW_ERROR => b"HOST_VIEW_ERROR\0",
        RISK_STATUS_FEE_MODEL_ERROR => b"FEE_MODEL_ERROR\0",
        RISK_STATUS_MARGIN_ORACLE_ERROR => b"MARGIN_ORACLE_ERROR\0",
        RISK_STATUS_RECONCILIATION_MISMATCH => b"RECONCILIATION_MISMATCH\0",
        RISK_STATUS_ORDER_NOT_FOUND => b"ORDER_NOT_FOUND\0",
        RISK_STATUS_HOLD_EXPIRED_OR_INVALID => b"HOLD_EXPIRED_OR_INVALID\0",
        RISK_STATUS_HOLD_TABLE_FULL => b"HOLD_TABLE_FULL\0",
        RISK_STATUS_PRIVILEGED_CAP_INVALID => b"PRIVILEGED_CAP_INVALID\0",
        RISK_STATUS_POISONED => b"POISONED\0",
        RISK_STATUS_INTERNAL_PANIC => b"INTERNAL_PANIC\0",
        _ => b"UNKNOWN\0",
    };
    s.as_ptr().cast()
}

/// Copies the calling thread's last recorded error detail into `out`.
///
/// Caller must set `out->struct_size = sizeof(risk_error_detail_t)` before calling.
///
/// # Safety
/// `out` must be a valid, aligned, writable `risk_error_detail_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_last_error_detail(out: *mut risk_error_detail_t) -> risk_status_t {
    if out.is_null() {
        return RISK_STATUS_NULL_POINTER;
    }
    if !(out as usize).is_multiple_of(core::mem::align_of::<risk_error_detail_t>()) {
        return RISK_STATUS_INVALID_ALIGNMENT;
    }
    // SAFETY: `out` is non-null and aligned; caller guarantees valid writable memory.
    let out_ref = unsafe { &mut *out };
    if check_struct_size::<risk_error_detail_t>(out_ref.struct_size).is_err() {
        return RISK_STATUS_INVALID_STRUCT_SIZE;
    }
    LAST_ERROR.with(|cell| {
        // SAFETY: Thread-local access inside single-thread synchronous call.
        let d = unsafe { &*cell.detail.get() };
        *out_ref = *d;
        out_ref.struct_size = core::mem::size_of::<risk_error_detail_t>() as u32;
    });
    RISK_STATUS_OK
}

/// Returns a pointer to the calling thread's last NUL-terminated error message (or `""` on `OK`).
///
/// The returned pointer remains valid until the next `risk_*` call on the same thread.
/// For cross-thread error capture, prefer [`risk_last_error_detail`].
#[must_use]
#[unsafe(no_mangle)]
pub extern "C" fn risk_last_error_message() -> *const c_char {
    LAST_ERROR.with(|cell| {
        // SAFETY: Thread-local access; `message` is always NUL-terminated in a fixed-address TLS buffer.
        let d = unsafe { &*cell.detail.get() };
        if d.status == RISK_STATUS_OK {
            c"".as_ptr()
        } else {
            d.message.as_ptr()
        }
    })
}
