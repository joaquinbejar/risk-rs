//! C11 FFI bindings for the cumulative action quota (`ActionQuota`).

#![allow(non_camel_case_types)]

use risk_core::prelude::*;

use crate::error::{
    RISK_STATUS_INVALID_ENUM, RISK_STATUS_NULL_POINTER, record_risk_error, risk_status_t,
};
use crate::guard::{
    check_struct_size, decode_slice, destroy_boxed, guard_call, guard_mut, guard_ref,
    validate_out_ptr,
};
use crate::types::{decode_bool, risk_u128_t, risk_verdict_t, write_verdict};

/// Largest number of entries in one `risk_action_quota_*` batch.
pub const RISK_ACTION_QUOTA_MAX_BATCH: usize = 64;

/// Class of an action (`RISK_QUOTA_CLASS_*`).
pub type risk_quota_class_t = u32;
/// Order that can add risk (`QuotaActionClass::Ordinary`).
pub const RISK_QUOTA_CLASS_ORDINARY: risk_quota_class_t = 0;
/// Order that only reduces risk (`QuotaActionClass::RiskReducing`).
pub const RISK_QUOTA_CLASS_RISK_REDUCING: risk_quota_class_t = 1;
/// Cancel (`QuotaActionClass::Cancel`).
pub const RISK_QUOTA_CLASS_CANCEL: risk_quota_class_t = 2;

/// Meaning of `risk_action_quota_report_t.credit` (`RISK_QUOTA_CREDIT_*`).
pub type risk_quota_credit_kind_t = u32;
/// `credit` is the cumulative traded notional.
pub const RISK_QUOTA_CREDIT_TRADED_NOTIONAL: risk_quota_credit_kind_t = 0;
/// `credit` is the limit itself (it must fit in 64 bits).
pub const RISK_QUOTA_CREDIT_LIMIT: risk_quota_credit_kind_t = 1;

/// Opaque handle wrapping an [`ActionQuota`].
pub struct risk_action_quota_t {
    pub(crate) inner: ActionQuota,
    pub(crate) poisoned: bool,
}

/// Parameters of a `risk_action_quota_t`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_action_quota_config_t {
    /// Caller-populated `sizeof(risk_action_quota_config_t)`.
    pub struct_size: u32,
    /// Multiplicative term of the cancel ceiling (`>= 1`).
    pub cancel_multiplier: u32,
    /// Actions available before any traded volume.
    pub initial_allowance: u64,
    /// Actions earned for every `credit_notional` traded.
    pub credit_actions: u64,
    /// Traded notional that earns `credit_actions` (`>= 1`).
    pub credit_notional: risk_u128_t,
    /// Additive term of the cancel ceiling.
    pub cancel_extra: u64,
    /// Actions of the limit that ordinary orders cannot use.
    pub reserve: u64,
    /// Actions sent this long before a report are treated as not included in it.
    pub report_lag_ns: u64,
    /// Interval of the recovery with time (used when `has_recovery_interval_ns == 1`).
    pub recovery_interval_ns: u64,
    /// `1` if `recovery_interval_ns` is set.
    pub has_recovery_interval_ns: u8,
    /// Explicit zero padding.
    pub _pad: [u8; 7],
}

/// One entry of a batch: `weight` actions of the same class.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_quota_action_t {
    /// Class of the actions (`RISK_QUOTA_CLASS_*`).
    pub class_: risk_quota_class_t,
    /// Explicit zero padding.
    pub _pad: u32,
    /// Number of actions that the venue counts (`>= 1`).
    pub weight: u64,
}

/// Usage of the quota as reported by the venue.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_action_quota_report_t {
    /// Caller-populated `sizeof(risk_action_quota_report_t)`.
    pub struct_size: u32,
    /// Meaning of `credit` (`RISK_QUOTA_CREDIT_*`).
    pub credit_kind: risk_quota_credit_kind_t,
    /// Time at which the host received the report.
    pub timestamp_ns: u64,
    /// Cumulative number of actions used, from every session.
    pub used: u64,
    /// Traded notional or limit, according to `credit_kind`.
    pub credit: risk_u128_t,
}

/// Snapshot of a `risk_action_quota_t`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_action_quota_status_t {
    /// Caller-populated `sizeof(risk_action_quota_status_t)`.
    pub struct_size: u32,
    /// `1` if `recovery_at_ns` is set.
    pub has_recovery_at_ns: u8,
    /// Explicit zero padding.
    pub _pad: [u8; 3],
    /// Actions used.
    pub used: u64,
    /// Current limit, without the extra room for cancels.
    pub limit: u64,
    /// Ordinary orders left.
    pub remaining_ordinary: u64,
    /// Orders that only reduce risk left.
    pub remaining_risk_reducing: u64,
    /// Cancels left.
    pub remaining_cancel: u64,
    /// Earliest time for an action above the ceiling, when recovery is configured.
    pub recovery_at_ns: u64,
}

const NO_ACTION: QuotaAction = QuotaAction {
    class: QuotaActionClass::Ordinary,
    weight: 0,
};

/// Decodes a caller batch into a stack buffer and passes it to `f`.
///
/// # Safety
/// `actions` must point to `len` readable entries when `len > 0`.
unsafe fn with_actions<T>(
    actions: *const risk_quota_action_t,
    len: usize,
    f: impl FnOnce(&[QuotaAction]) -> Result<T, RiskError>,
) -> Result<T, risk_status_t> {
    // SAFETY: Caller guarantees `len` readable entries.
    let raw = unsafe { decode_slice(actions, len)? };
    let mut buf = [NO_ACTION; RISK_ACTION_QUOTA_MAX_BATCH];
    let Some(batch) = buf.get_mut(..raw.len()) else {
        return Err(record_risk_error(&RiskError::InvalidInput(
            "action quota batch has more than RISK_ACTION_QUOTA_MAX_BATCH entries",
        )));
    };
    for (dst, src) in batch.iter_mut().zip(raw) {
        let class = match src.class_ {
            RISK_QUOTA_CLASS_ORDINARY => QuotaActionClass::Ordinary,
            RISK_QUOTA_CLASS_RISK_REDUCING => QuotaActionClass::RiskReducing,
            RISK_QUOTA_CLASS_CANCEL => QuotaActionClass::Cancel,
            _ => return Err(RISK_STATUS_INVALID_ENUM),
        };
        *dst = QuotaAction {
            class,
            weight: src.weight,
        };
    }
    f(batch).map_err(|e| record_risk_error(&e))
}

/// Creates a new [`risk_action_quota_t`].
///
/// # Safety
/// `config` must be valid and readable; `out_quota` must be a valid, aligned, writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_action_quota_create(
    config: *const risk_action_quota_config_t,
    initial_ts_ns: u64,
    out_quota: *mut *mut risk_action_quota_t,
) -> risk_status_t {
    guard_call(|| {
        // SAFETY: Caller guarantees `out_quota` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_quota)? };
        // SAFETY: Caller guarantees `config` is readable; null and misaligned are rejected.
        let [c] = (unsafe { decode_slice(config, 1)? }) else {
            return Err(RISK_STATUS_NULL_POINTER);
        };
        check_struct_size::<risk_action_quota_config_t>(c.struct_size)?;
        let core_cfg = ActionQuotaConfig {
            initial_allowance: c.initial_allowance,
            credit_actions: c.credit_actions,
            credit_notional: c.credit_notional.to_u128(),
            cancel_extra: c.cancel_extra,
            cancel_multiplier: c.cancel_multiplier,
            reserve: c.reserve,
            report_lag_ns: c.report_lag_ns,
            recovery_interval_ns: decode_bool(c.has_recovery_interval_ns)?
                .then_some(c.recovery_interval_ns),
        };
        let inner = ActionQuota::new(core_cfg, TimestampNs(initial_ts_ns))
            .map_err(|e| record_risk_error(&e))?;
        *out_ref = Box::into_raw(Box::new(risk_action_quota_t {
            inner,
            poisoned: false,
        }));
        Ok(())
    })
}

/// Destroys a [`risk_action_quota_t`] handle. Passing `NULL` is a safe no-op.
///
/// # Safety
/// `quota` must be `NULL` or a pointer returned by [`risk_action_quota_create`] not yet destroyed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_action_quota_destroy(quota: *mut risk_action_quota_t) {
    // SAFETY: Caller passes ownership from `risk_action_quota_create` or NULL.
    unsafe { destroy_boxed(quota) };
}

/// Checks a batch without using quota.
///
/// # Safety
/// `quota` must be a valid handle, `actions` must point to `actions_len` readable entries, and
/// `out_verdict` must be writable with `struct_size` set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_action_quota_check(
    quota: *const risk_action_quota_t,
    now_ns: u64,
    actions: *const risk_quota_action_t,
    actions_len: usize,
    out_verdict: *mut risk_verdict_t,
) -> risk_status_t {
    if quota.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `quota` is non-null; caller guarantees valid handle.
    let q = unsafe { &*quota };
    guard_ref(q.poisoned, || {
        // SAFETY: Caller guarantees `actions_len` readable entries.
        let verdict = unsafe {
            with_actions(actions, actions_len, |batch| {
                q.inner.check(TimestampNs(now_ns), batch)
            })?
        };
        // SAFETY: Caller guarantees `out_verdict` is writable when non-null.
        unsafe { write_verdict(out_verdict, verdict) }
    })
}

/// Uses quota for a batch that is about to be sent, or rejects the whole batch.
///
/// Entries go in the order in which the venue counts them. Nothing is used when the call fails or
/// the verdict is a rejection (`RISK_REJECT_ACTION_QUOTA_EXCEEDED`).
///
/// # Safety
/// `quota` must be a valid handle, `actions` must point to `actions_len` readable entries, and
/// `out_verdict` must be writable with `struct_size` set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_action_quota_try_consume(
    quota: *mut risk_action_quota_t,
    now_ns: u64,
    actions: *const risk_quota_action_t,
    actions_len: usize,
    out_verdict: *mut risk_verdict_t,
) -> risk_status_t {
    if quota.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `quota` is non-null; caller guarantees valid handle and synchronization.
    let q = unsafe { &mut *quota };
    guard_mut(&mut q.poisoned, || {
        // Validate the output before any quota is used.
        // SAFETY: Caller guarantees `out_verdict` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_verdict)? };
        check_struct_size::<risk_verdict_t>(out_ref.struct_size)?;
        // SAFETY: Caller guarantees `actions_len` readable entries.
        let verdict = unsafe {
            with_actions(actions, actions_len, |batch| {
                q.inner.try_consume(TimestampNs(now_ns), batch)
            })?
        };
        // SAFETY: `out_ref` was validated above.
        unsafe { write_verdict(out_ref, verdict) }
    })
}

/// Adds the credit of a fill; writes `0` when the last report already includes it, else `1`.
///
/// # Safety
/// `quota` and `out_counted` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_action_quota_record_fill(
    quota: *mut risk_action_quota_t,
    now_ns: u64,
    fill_ts_ns: u64,
    notional: risk_u128_t,
    out_counted: *mut u8,
) -> risk_status_t {
    if quota.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `quota` is non-null; caller guarantees valid handle and synchronization.
    let q = unsafe { &mut *quota };
    guard_mut(&mut q.poisoned, || {
        // SAFETY: Caller guarantees `out_counted` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_counted)? };
        let counted = q
            .inner
            .record_fill(
                TimestampNs(now_ns),
                TimestampNs(fill_ts_ns),
                notional.to_u128(),
            )
            .map_err(|e| record_risk_error(&e))?;
        *out_ref = u8::from(counted);
        Ok(())
    })
}

/// Applies a venue report; writes `0` when it is not later than the last one applied, else `1`.
///
/// # Safety
/// `quota`, `report`, and `out_applied` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_action_quota_resync(
    quota: *mut risk_action_quota_t,
    now_ns: u64,
    report: *const risk_action_quota_report_t,
    out_applied: *mut u8,
) -> risk_status_t {
    if quota.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `quota` is non-null; caller guarantees valid handle and synchronization.
    let q = unsafe { &mut *quota };
    guard_mut(&mut q.poisoned, || {
        // SAFETY: Caller guarantees `out_applied` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_applied)? };
        // SAFETY: Caller guarantees `report` is readable; null and misaligned are rejected.
        let [r] = (unsafe { decode_slice(report, 1)? }) else {
            return Err(RISK_STATUS_NULL_POINTER);
        };
        check_struct_size::<risk_action_quota_report_t>(r.struct_size)?;
        let credit = match r.credit_kind {
            RISK_QUOTA_CREDIT_TRADED_NOTIONAL => ReportedCredit::TradedNotional(r.credit.to_u128()),
            RISK_QUOTA_CREDIT_LIMIT => ReportedCredit::Limit(
                u64::try_from(r.credit.to_u128())
                    .map_err(|_| record_risk_error(&RiskError::ArithmeticOverflow))?,
            ),
            _ => return Err(RISK_STATUS_INVALID_ENUM),
        };
        let applied = q
            .inner
            .resync(
                TimestampNs(now_ns),
                &ActionQuotaReport {
                    timestamp: TimestampNs(r.timestamp_ns),
                    used: r.used,
                    credit,
                },
            )
            .map_err(|e| record_risk_error(&e))?;
        *out_ref = u8::from(applied);
        Ok(())
    })
}

/// Writes usage, limit, and what is left for each class.
///
/// # Safety
/// `quota` must be a valid handle and `out_status` must be writable with `struct_size` set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_action_quota_status(
    quota: *const risk_action_quota_t,
    out_status: *mut risk_action_quota_status_t,
) -> risk_status_t {
    if quota.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `quota` is non-null; caller guarantees valid handle.
    let q = unsafe { &*quota };
    guard_ref(q.poisoned, || {
        // SAFETY: Caller guarantees `out_status` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_status)? };
        check_struct_size::<risk_action_quota_status_t>(out_ref.struct_size)?;
        let s = q.inner.status();
        *out_ref = risk_action_quota_status_t {
            struct_size: out_ref.struct_size,
            has_recovery_at_ns: u8::from(s.recovery_at.is_some()),
            _pad: [0; 3],
            used: s.used,
            limit: s.limit,
            remaining_ordinary: s.remaining_ordinary,
            remaining_risk_reducing: s.remaining_risk_reducing,
            remaining_cancel: s.remaining_cancel,
            recovery_at_ns: s.recovery_at.map_or(0, |ts| ts.0),
        };
        Ok(())
    })
}
