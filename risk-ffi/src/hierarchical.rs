//! C11 FFI bindings for [`HierarchicalGate`].

#![allow(non_camel_case_types)]

use std::collections::BTreeMap;

use risk_core::prelude::*;

use crate::error::{RISK_STATUS_NULL_POINTER, record_risk_error, risk_status_t};
use crate::guard::{destroy_boxed, guard_call, guard_mut, guard_ref, validate_out_ptr};
use crate::types::{
    SnapshotScopeExposure, SnapshotScopeView, decode_context, decode_kill_switch_mode,
    decode_new_order, decode_reference_quote, decode_scope_exposures_into, decode_scope_key,
    decode_scope_limits, risk_context_t, risk_i128_t, risk_kill_switch_mode_t,
    risk_new_order_input_t, risk_reference_quote_t, risk_scope_exposure_t, risk_scope_key_t,
    risk_scope_limits_t, risk_verdict_t, write_verdict,
};

/// Opaque handle wrapping a [`HierarchicalGate`] with reusable scratch storage.
pub struct risk_hierarchical_gate_t {
    pub(crate) inner: HierarchicalGate,
    pub(crate) scope_shadow: BTreeMap<ScopeKey, ScopeLimits>,
    pub(crate) ledger: ScopeOrderLedger,
    pub(crate) scratch_scopes: Vec<SnapshotScopeExposure>,
    pub(crate) poisoned: bool,
}

/// Creates a new [`risk_hierarchical_gate_t`] with no configured limits.
///
/// # Safety
/// `out_gate` must be a valid, aligned, writable pointer to `*mut risk_hierarchical_gate_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_hierarchical_gate_create(
    out_gate: *mut *mut risk_hierarchical_gate_t,
) -> risk_status_t {
    guard_call(|| {
        // SAFETY: Caller guarantees `out_gate` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_gate)? };
        let boxed = Box::new(risk_hierarchical_gate_t {
            inner: HierarchicalGate::new(),
            scope_shadow: BTreeMap::new(),
            ledger: ScopeOrderLedger::new(),
            scratch_scopes: Vec::with_capacity(6),
            poisoned: false,
        });
        *out_ref = Box::into_raw(boxed);
        Ok(())
    })
}

/// Destroys a [`risk_hierarchical_gate_t`] handle. Passing `NULL` is a safe no-op.
///
/// # Safety
/// `gate` must be `NULL` or a pointer returned by [`risk_hierarchical_gate_create`] not yet destroyed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_hierarchical_gate_destroy(gate: *mut risk_hierarchical_gate_t) {
    // SAFETY: Caller passes ownership from `risk_hierarchical_gate_create` or NULL.
    unsafe { destroy_boxed(gate) };
}

/// Sets only the kill-switch `mode` for `scope`, preserving any existing limits on `scope`.
///
/// # Safety
/// `gate` must be a valid non-null handle from [`risk_hierarchical_gate_create`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_hierarchical_gate_set_mode(
    gate: *mut risk_hierarchical_gate_t,
    scope: risk_scope_key_t,
    mode: risk_kill_switch_mode_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and external synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        let scope_key = decode_scope_key(scope)?;
        let kill_switch = decode_kill_switch_mode(mode)?;
        let mut limits = g.scope_shadow.get(&scope_key).copied().unwrap_or_default();
        limits.kill_switch = kill_switch;
        g.inner
            .set_scope_limits(scope_key, limits)
            .map_err(|e| record_risk_error(&e))?;
        g.scope_shadow.insert(scope_key, limits);
        Ok(())
    })
}

/// Configures full limits for `scope` on `gate`.
///
/// # Safety
/// `gate` and `limits` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_hierarchical_gate_set_limits(
    gate: *mut risk_hierarchical_gate_t,
    scope: risk_scope_key_t,
    limits: *const risk_scope_limits_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and external synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        if limits.is_null() {
            return Err(RISK_STATUS_NULL_POINTER);
        }
        let scope_key = decode_scope_key(scope)?;
        // SAFETY: `limits` is non-null; caller guarantees readable `risk_scope_limits_t`.
        let parsed = decode_scope_limits(unsafe { &*limits })?;
        g.inner
            .set_scope_limits(scope_key, parsed)
            .map_err(|e| record_risk_error(&e))?;
        g.scope_shadow.insert(scope_key, parsed);
        Ok(())
    })
}

/// Evaluates an order against all 6 hierarchical scopes and writes the verdict to `out_verdict`.
///
/// - `(NULL, 0)` is allowed for `(scope_exposures, scope_exposures_len)`.
/// - `quote_opt` may be `NULL` when no reference quote is available.
/// - Caller must set `out_verdict->struct_size = sizeof(risk_verdict_t)` before calling.
///
/// # Safety
/// All non-null pointers must be valid and properly aligned; `scope_exposures` must be readable
/// for `scope_exposures_len` elements when `scope_exposures_len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_hierarchical_gate_evaluate(
    gate: *mut risk_hierarchical_gate_t,
    ctx: *const risk_context_t,
    order: *const risk_new_order_input_t,
    current_instrument_position: risk_i128_t,
    resting_reducing: u64,
    scope_exposures: *const risk_scope_exposure_t,
    scope_exposures_len: usize,
    quote_opt: *const risk_reference_quote_t,
    now_ns: u64,
    out_verdict: *mut risk_verdict_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and external synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        if ctx.is_null() || order.is_null() {
            return Err(RISK_STATUS_NULL_POINTER);
        }
        // SAFETY: `ctx` and `order` are non-null and valid for reads.
        let core_ctx = decode_context(unsafe { &*ctx })?;
        // SAFETY: `order` is non-null and valid for reads.
        let core_order = decode_new_order(unsafe { &*order })?;
        let core_quote = if quote_opt.is_null() {
            None
        } else {
            // SAFETY: `quote_opt` is non-null and valid for reads.
            Some(decode_reference_quote(unsafe { &*quote_opt })?)
        };
        // SAFETY: Caller guarantees `scope_exposures` is valid for `scope_exposures_len` elements.
        unsafe {
            decode_scope_exposures_into(
                scope_exposures,
                scope_exposures_len,
                &mut g.scratch_scopes,
            )?;
        }
        let scope_view = SnapshotScopeView {
            entries: &g.scratch_scopes,
        };
        let verdict = g.inner.evaluate(
            &core_ctx,
            &core_order,
            current_instrument_position.to_i128(),
            resting_reducing,
            &scope_view,
            &g.ledger,
            core_quote.as_ref(),
            TimestampNs(now_ns),
        );
        // SAFETY: Caller guarantees `out_verdict` is writable when non-null.
        unsafe { write_verdict(out_verdict, verdict) }
    })
}

/// Returns the current gate configuration epoch.
///
/// # Safety
/// `gate` and `out_epoch` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_hierarchical_gate_config_epoch(
    gate: *const risk_hierarchical_gate_t,
    out_epoch: *mut u64,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle.
    let g = unsafe { &*gate };
    guard_ref(g.poisoned, || {
        // SAFETY: Caller guarantees `out_epoch` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_epoch)? };
        *out_ref = g.inner.config_epoch();
        Ok(())
    })
}
