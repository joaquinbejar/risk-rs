//! C11 FFI bindings for [`PreTradeGate`].

#![allow(non_camel_case_types)]

use risk_core::prelude::*;

use crate::error::{RISK_STATUS_NULL_POINTER, risk_status_t};
use crate::guard::{
    check_struct_size, destroy_boxed, guard_call, guard_mut, guard_ref, validate_out_ptr,
};
use crate::types::{
    decode_bool, decode_kill_switch_mode, decode_side, encode_kill_switch_mode,
    risk_kill_switch_mode_t, risk_order_check_input_t, risk_order_limits_t, risk_verdict_t,
    write_verdict,
};

/// Opaque handle wrapping a [`PreTradeGate`] with panic-poisoning protection.
pub struct risk_pre_trade_gate_t {
    pub(crate) inner: PreTradeGate,
    pub(crate) poisoned: bool,
}

/// Creates a new [`risk_pre_trade_gate_t`] in `RISK_KILL_SWITCH_ACTIVE` mode with no limits.
///
/// # Safety
/// `out_gate` must be a valid, aligned, writable pointer to `*mut risk_pre_trade_gate_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_pre_trade_gate_create(
    out_gate: *mut *mut risk_pre_trade_gate_t,
) -> risk_status_t {
    guard_call(|| {
        // SAFETY: Caller guarantees `out_gate` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_gate)? };
        let boxed = Box::new(risk_pre_trade_gate_t {
            inner: PreTradeGate::new(),
            poisoned: false,
        });
        *out_ref = Box::into_raw(boxed);
        Ok(())
    })
}

/// Destroys a [`risk_pre_trade_gate_t`] handle. Passing `NULL` is a safe no-op.
///
/// # Safety
/// `gate` must be `NULL` or a pointer returned by [`risk_pre_trade_gate_create`] not yet destroyed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_pre_trade_gate_destroy(gate: *mut risk_pre_trade_gate_t) {
    // SAFETY: Caller passes ownership from `risk_pre_trade_gate_create` or NULL.
    unsafe { destroy_boxed(gate) };
}

/// Sets the global kill-switch mode on `gate`.
///
/// # Safety
/// `gate` must be a valid non-null handle from [`risk_pre_trade_gate_create`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_pre_trade_gate_set_global_mode(
    gate: *mut risk_pre_trade_gate_t,
    mode: risk_kill_switch_mode_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and external synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        let mode = decode_kill_switch_mode(mode)?;
        g.inner.set_global_mode(mode);
        Ok(())
    })
}

/// Reads the global kill-switch mode on `gate`.
///
/// # Safety
/// `gate` and `out_mode` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_pre_trade_gate_global_mode(
    gate: *const risk_pre_trade_gate_t,
    out_mode: *mut risk_kill_switch_mode_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle.
    let g = unsafe { &*gate };
    guard_ref(g.poisoned, || {
        // SAFETY: Caller guarantees `out_mode` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_mode)? };
        *out_ref = encode_kill_switch_mode(g.inner.global_mode());
        Ok(())
    })
}

/// Sets the per-instrument kill-switch mode on `gate`.
///
/// # Safety
/// `gate` must be a valid non-null handle from [`risk_pre_trade_gate_create`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_pre_trade_gate_set_instrument_mode(
    gate: *mut risk_pre_trade_gate_t,
    instrument_id: u64,
    mode: risk_kill_switch_mode_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and external synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        let mode = decode_kill_switch_mode(mode)?;
        g.inner.set_instrument_mode(instrument_id, mode);
        Ok(())
    })
}

/// Sets pre-trade limits for `instrument_id` on `gate`.
///
/// # Safety
/// `gate` and `limits` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_pre_trade_gate_set_limits(
    gate: *mut risk_pre_trade_gate_t,
    instrument_id: u64,
    limits: *const risk_order_limits_t,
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
        // SAFETY: `limits` is non-null and aligned for `risk_order_limits_t` (checked via read).
        let raw = unsafe { &*limits };
        check_struct_size::<risk_order_limits_t>(raw.struct_size)?;
        let parsed = OrderLimits {
            max_order_qty: if decode_bool(raw.has_max_order_qty)? {
                Some(raw.max_order_qty)
            } else {
                None
            },
            max_position_abs: if decode_bool(raw.has_max_position_abs)? {
                Some(raw.max_position_abs.to_i128())
            } else {
                None
            },
            max_open_orders: if decode_bool(raw.has_max_open_orders)? {
                Some(raw.max_open_orders)
            } else {
                None
            },
        };
        g.inner.set_limits(instrument_id, parsed);
        Ok(())
    })
}

/// Evaluates an incoming order against `gate` and writes the verdict to `out_verdict`.
///
/// Caller must set `out_verdict->struct_size = sizeof(risk_verdict_t)` before calling.
///
/// # Safety
/// `gate`, `input`, and `out_verdict` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_pre_trade_gate_evaluate(
    gate: *const risk_pre_trade_gate_t,
    input: *const risk_order_check_input_t,
    out_verdict: *mut risk_verdict_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle.
    let g = unsafe { &*gate };
    guard_ref(g.poisoned, || {
        if input.is_null() {
            return Err(RISK_STATUS_NULL_POINTER);
        }
        // SAFETY: `input` is non-null; caller guarantees readable `risk_order_check_input_t`.
        let raw = unsafe { &*input };
        check_struct_size::<risk_order_check_input_t>(raw.struct_size)?;
        let core_input = OrderCheckInput {
            instrument_id: raw.instrument_id,
            side: decode_side(raw.side)?,
            qty: raw.qty,
            current_position: raw.current_position.to_i128(),
            open_orders: raw.open_orders,
            resting_reducing: raw.resting_reducing,
        };
        let verdict = g.inner.evaluate(&core_input);
        // SAFETY: Caller guarantees `out_verdict` is writable when non-null.
        unsafe { write_verdict(out_verdict, verdict) }
    })
}
