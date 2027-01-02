//! C11 FFI bindings for the session operations of [`RiskMonitor`](risk_core::RiskMonitor).

#![allow(non_camel_case_types)]

use risk_core::RISK_MONITOR_MAX_ACTIONS;

use crate::error::{RISK_STATUS_NULL_POINTER, record_risk_error, risk_status_t};
use crate::guard::{check_struct_size, guard_call, guard_mut, validate_out_ptr};
use crate::monitor::{risk_monitor_t, write_actions};
use crate::types::{risk_i128_t, risk_monitor_actions_t};

/// Starts a new trading session at `equity`.
///
/// Resets the daily-loss baseline, the peak equity, the consecutive-loss count, and the recorded
/// rejects. The current mode and the heartbeat are kept: a tripped monitor stays tripped until
/// [`risk_monitor_rearm`].
///
/// # Safety
/// `monitor` must be a valid non-null handle from `risk_monitor_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_monitor_start_session(
    monitor: *mut risk_monitor_t,
    equity: risk_i128_t,
) -> risk_status_t {
    if monitor.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `monitor` is non-null; caller guarantees valid handle and synchronization.
    let m = unsafe { &mut *monitor };
    guard_mut(&mut m.poisoned, || {
        m.inner.start_session(equity.to_i128());
        Ok(())
    })
}

/// Returns a tripped monitor to the active mode and writes the action that propagates it into
/// `out_actions` (`len == 1`), or no action (`len == 0`) when it was already active.
///
/// Thresholds still breached trip again on the next update, so call
/// [`risk_monitor_start_session`] first when the baselines must change too. Caller must set
/// `out_actions->struct_size = sizeof(risk_monitor_actions_t)` before calling. A call rejected for
/// an invalid `out_actions` leaves the monitor tripped.
///
/// # Safety
/// `monitor` and `out_actions` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_monitor_rearm(
    monitor: *mut risk_monitor_t,
    out_actions: *mut risk_monitor_actions_t,
) -> risk_status_t {
    if monitor.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `monitor` is non-null; caller guarantees valid handle and synchronization.
    let m = unsafe { &mut *monitor };
    guard_mut(&mut m.poisoned, || {
        // SAFETY: Caller guarantees `out_actions` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_actions)? };
        // Checked before the mode changes: otherwise the action would be lost.
        check_struct_size::<risk_monitor_actions_t>(out_ref.struct_size)?;
        let mut raw = [None; RISK_MONITOR_MAX_ACTIONS];
        raw[0] = m.inner.rearm();
        write_actions(&raw, usize::from(raw[0].is_some()), out_ref)
    })
}

/// Records a deposit (`amount > 0`) or withdrawal (`amount < 0`) by moving the session start,
/// peak, and current equity by `amount`.
///
/// Drawdown and daily loss are unchanged. Call it before the first equity update that includes the
/// cash flow. Returns `RISK_STATUS_ARITHMETIC_OVERFLOW` and leaves the monitor unchanged on
/// overflow.
///
/// # Safety
/// `monitor` must be a valid non-null handle from `risk_monitor_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_monitor_apply_cash_flow(
    monitor: *mut risk_monitor_t,
    amount: risk_i128_t,
) -> risk_status_t {
    if monitor.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `monitor` is non-null; caller guarantees valid handle and synchronization.
    let m = unsafe { &mut *monitor };
    guard_mut(&mut m.poisoned, || {
        m.inner
            .apply_cash_flow(amount.to_i128())
            .map_err(|e| record_risk_error(&e))
    })
}
