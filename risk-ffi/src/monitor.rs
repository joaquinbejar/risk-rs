//! C11 FFI bindings for [`RiskMonitor`].

#![allow(non_camel_case_types)]

use core::ffi::c_char;

use risk_core::prelude::*;

use crate::error::{RISK_STATUS_INVALID_ENUM, RISK_STATUS_NULL_POINTER, risk_status_t};
use crate::guard::{
    check_struct_size, destroy_boxed, guard_call, guard_mut, guard_ref, validate_out_ptr,
};
use crate::types::{
    RISK_ACTION_CANCEL_ALL_RESTING, RISK_ACTION_EMIT_ALERT, RISK_ACTION_FILTER_ALL,
    RISK_ACTION_FILTER_RISK_INCREASING_ONLY, RISK_ACTION_SET_KILL_SWITCH,
    RISK_ALERT_CONSECUTIVE_LOSSES, RISK_ALERT_DAILY_LOSS_BREACH, RISK_ALERT_DEADMAN_TIMEOUT,
    RISK_ALERT_INTRADAY_DRAWDOWN_BREACH, RISK_ALERT_NONE, RISK_ALERT_REJECT_BURST,
    RISK_MONITOR_MAX_ACTIONS, decode_bool, decode_kill_switch_mode, decode_scope_key,
    encode_kill_switch_mode, encode_scope_key, risk_action_t, risk_alert_code_t, risk_i128_t,
    risk_kill_switch_mode_t, risk_monitor_actions_t, risk_monitor_config_t,
};

/// Opaque handle wrapping a [`RiskMonitor`] with panic-poisoning protection.
pub struct risk_monitor_t {
    pub(crate) inner: RiskMonitor,
    pub(crate) poisoned: bool,
}

fn decode_monitor_config(cfg: &risk_monitor_config_t) -> Result<RiskMonitorConfig, risk_status_t> {
    check_struct_size::<risk_monitor_config_t>(cfg.struct_size)?;
    let scope = decode_scope_key(cfg.scope)?;
    let loss_trip_mode = decode_kill_switch_mode(cfg.loss_trip_mode)?;
    let max_intraday_drawdown_quanta = if decode_bool(cfg.has_max_intraday_drawdown_quanta)? {
        Some(cfg.max_intraday_drawdown_quanta.to_i128())
    } else {
        None
    };
    let max_daily_loss_quanta = if decode_bool(cfg.has_max_daily_loss_quanta)? {
        Some(cfg.max_daily_loss_quanta.to_i128())
    } else {
        None
    };
    let max_consecutive_losses = if decode_bool(cfg.has_max_consecutive_losses)? {
        Some(cfg.max_consecutive_losses)
    } else {
        None
    };
    let reject_burst_limit = if decode_bool(cfg.has_reject_burst_limit)? {
        Some(cfg.reject_burst_limit)
    } else {
        None
    };
    let deadman_timeout_ns = if decode_bool(cfg.has_deadman_timeout_ns)? {
        Some(cfg.deadman_timeout_ns)
    } else {
        None
    };
    let cancel_increasing_on_loss_trip = decode_bool(cfg.cancel_increasing_on_loss_trip)?;
    Ok(RiskMonitorConfig {
        scope,
        max_intraday_drawdown_quanta,
        max_daily_loss_quanta,
        max_consecutive_losses,
        reject_burst_limit,
        reject_burst_window_ns: cfg.reject_burst_window_ns,
        deadman_timeout_ns,
        loss_trip_mode,
        cancel_increasing_on_loss_trip,
    })
}

fn map_alert_code(code: &str) -> risk_alert_code_t {
    match code {
        "INTRADAY_DRAWDOWN_BREACH" => RISK_ALERT_INTRADOWN_BREACH_CONST,
        "DAILY_LOSS_BREACH" => RISK_ALERT_DAILY_LOSS_BREACH,
        "CONSECUTIVE_LOSSES" => RISK_ALERT_CONSECUTIVE_LOSSES,
        "REJECT_BURST" => RISK_ALERT_REJECT_BURST,
        "DEADMAN_TIMEOUT" => RISK_ALERT_DEADMAN_TIMEOUT,
        _ => RISK_ALERT_NONE,
    }
}

const RISK_ALERT_INTRADOWN_BREACH_CONST: risk_alert_code_t = RISK_ALERT_INTRADAY_DRAWDOWN_BREACH;

pub(crate) fn write_actions(
    raw: &[Option<RiskAction>; RISK_MONITOR_MAX_ACTIONS],
    count: usize,
    out: &mut risk_monitor_actions_t,
) -> Result<(), risk_status_t> {
    check_struct_size::<risk_monitor_actions_t>(out.struct_size)?;
    out.actions = [risk_action_t::default(); RISK_MONITOR_MAX_ACTIONS];
    let mut written = 0usize;
    for item in raw.iter().take(count) {
        if let Some(action) = *item {
            let encoded = match action {
                RiskAction::SetKillSwitch { scope, mode } => risk_action_t {
                    kind: RISK_ACTION_SET_KILL_SWITCH,
                    mode: encode_kill_switch_mode(mode),
                    filter: 0,
                    alert_code: RISK_ALERT_NONE,
                    scope: encode_scope_key(scope),
                },
                RiskAction::CancelAllResting { scope, filter } => risk_action_t {
                    kind: RISK_ACTION_CANCEL_ALL_RESTING,
                    mode: 0,
                    filter: match filter {
                        KillSwitchActionFilter::RiskIncreasingOnly => {
                            RISK_ACTION_FILTER_RISK_INCREASING_ONLY
                        }
                        KillSwitchActionFilter::All => RISK_ACTION_FILTER_ALL,
                    },
                    alert_code: RISK_ALERT_NONE,
                    scope: encode_scope_key(scope),
                },
                RiskAction::EmitAlert { scope, code } => risk_action_t {
                    kind: RISK_ACTION_EMIT_ALERT,
                    mode: 0,
                    filter: 0,
                    alert_code: map_alert_code(code),
                    scope: encode_scope_key(scope),
                },
            };
            out.actions[written] = encoded;
            written += 1;
        }
    }
    #[allow(clippy::cast_possible_truncation)]
    {
        out.len = written as u32;
    }
    Ok(())
}

/// Returns a static NUL-terminated string name for `code`.
#[must_use]
#[unsafe(no_mangle)]
pub extern "C" fn risk_alert_code_str(code: risk_alert_code_t) -> *const c_char {
    let s: &'static [u8] = match code {
        RISK_ALERT_NONE => b"NONE\0",
        RISK_ALERT_INTRADAY_DRAWDOWN_BREACH => b"INTRADAY_DRAWDOWN_BREACH\0",
        RISK_ALERT_DAILY_LOSS_BREACH => b"DAILY_LOSS_BREACH\0",
        RISK_ALERT_CONSECUTIVE_LOSSES => b"CONSECUTIVE_LOSSES\0",
        RISK_ALERT_REJECT_BURST => b"REJECT_BURST\0",
        RISK_ALERT_DEADMAN_TIMEOUT => b"DEADMAN_TIMEOUT\0",
        _ => b"UNKNOWN\0",
    };
    s.as_ptr().cast()
}

/// Creates a new [`risk_monitor_t`] initialized at `now_ns` with `initial_equity`.
///
/// # Safety
/// `cfg` and `out_monitor` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_monitor_create(
    cfg: *const risk_monitor_config_t,
    initial_equity: risk_i128_t,
    now_ns: u64,
    out_monitor: *mut *mut risk_monitor_t,
) -> risk_status_t {
    guard_call(|| {
        if cfg.is_null() {
            return Err(RISK_STATUS_NULL_POINTER);
        }
        // SAFETY: Caller guarantees `out_monitor` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_monitor)? };
        // SAFETY: `cfg` is non-null and valid for reads.
        let raw_cfg = unsafe { &*cfg };
        let core_cfg = decode_monitor_config(raw_cfg)?;
        if raw_cfg.prealloc_reject_window_runs > 10_000_000 {
            return Err(RISK_STATUS_INVALID_ENUM);
        }
        let inner = if raw_cfg.prealloc_reject_window_runs > 0 {
            RiskMonitor::with_preallocated_reject_window(
                core_cfg,
                initial_equity.to_i128(),
                TimestampNs(now_ns),
                raw_cfg.prealloc_reject_window_runs,
            )
        } else {
            RiskMonitor::new(core_cfg, initial_equity.to_i128(), TimestampNs(now_ns))
        };
        *out_ref = Box::into_raw(Box::new(risk_monitor_t {
            inner,
            poisoned: false,
        }));
        Ok(())
    })
}

/// Destroys a [`risk_monitor_t`] handle. Passing `NULL` is a safe no-op.
///
/// # Safety
/// `monitor` must be `NULL` or a pointer returned by [`risk_monitor_create`] not yet destroyed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_monitor_destroy(monitor: *mut risk_monitor_t) {
    // SAFETY: Caller passes ownership from `risk_monitor_create` or NULL.
    unsafe { destroy_boxed(monitor) };
}

/// Pre-reserves capacity for `additional` distinct-timestamp runs in the sliding reject window.
///
/// # Safety
/// `monitor` must be a valid non-null handle from [`risk_monitor_create`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_monitor_reserve_reject_window(
    monitor: *mut risk_monitor_t,
    additional: usize,
) -> risk_status_t {
    if monitor.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `monitor` is non-null; caller guarantees valid handle and synchronization.
    let m = unsafe { &mut *monitor };
    guard_mut(&mut m.poisoned, || {
        m.inner.reserve_reject_window(additional);
        Ok(())
    })
}

/// Reads the monitor's current operational kill-switch mode.
///
/// # Safety
/// `monitor` and `out_mode` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_monitor_current_mode(
    monitor: *const risk_monitor_t,
    out_mode: *mut risk_kill_switch_mode_t,
) -> risk_status_t {
    if monitor.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `monitor` is non-null; caller guarantees valid handle.
    let m = unsafe { &*monitor };
    guard_ref(m.poisoned, || {
        // SAFETY: Caller guarantees `out_mode` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_mode)? };
        *out_ref = encode_kill_switch_mode(m.inner.current_mode());
        Ok(())
    })
}

/// Updates equity snapshot, checks drawdown & daily loss triggers, and writes actions into `out_actions`.
///
/// Caller must set `out_actions->struct_size = sizeof(risk_monitor_actions_t)` before calling.
///
/// # Safety
/// `monitor` and `out_actions` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_monitor_on_equity_update(
    monitor: *mut risk_monitor_t,
    equity: risk_i128_t,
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
        check_struct_size::<risk_monitor_actions_t>(out_ref.struct_size)?;
        let mut buf = [None; RISK_MONITOR_MAX_ACTIONS];
        let count = m.inner.on_equity_update_into(equity.to_i128(), &mut buf);
        write_actions(&buf, count, out_ref)
    })
}

/// Records closed-trade realized PnL and writes any emitted actions into `out_actions`.
///
/// Caller must set `out_actions->struct_size = sizeof(risk_monitor_actions_t)` before calling.
///
/// # Safety
/// `monitor` and `out_actions` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_monitor_on_trade_pnl(
    monitor: *mut risk_monitor_t,
    realized_pnl: risk_i128_t,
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
        check_struct_size::<risk_monitor_actions_t>(out_ref.struct_size)?;
        let mut buf = [None; RISK_MONITOR_MAX_ACTIONS];
        let count = m.inner.on_trade_pnl_into(realized_pnl.to_i128(), &mut buf);
        write_actions(&buf, count, out_ref)
    })
}

/// Records an order rejection at `now_ns`, checks reject-burst limits, and writes actions into `out_actions`.
///
/// Caller must set `out_actions->struct_size = sizeof(risk_monitor_actions_t)` before calling.
///
/// # Safety
/// `monitor` and `out_actions` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_monitor_on_reject(
    monitor: *mut risk_monitor_t,
    now_ns: u64,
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
        check_struct_size::<risk_monitor_actions_t>(out_ref.struct_size)?;
        let mut buf = [None; RISK_MONITOR_MAX_ACTIONS];
        let count = m.inner.on_reject_into(TimestampNs(now_ns), &mut buf);
        write_actions(&buf, count, out_ref)
    })
}

/// Updates heartbeat timestamp (forward-only).
///
/// # Safety
/// `monitor` must be a valid non-null handle from [`risk_monitor_create`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_monitor_on_heartbeat(
    monitor: *mut risk_monitor_t,
    now_ns: u64,
) -> risk_status_t {
    if monitor.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `monitor` is non-null; caller guarantees valid handle and synchronization.
    let m = unsafe { &mut *monitor };
    guard_mut(&mut m.poisoned, || {
        m.inner.on_heartbeat(TimestampNs(now_ns));
        Ok(())
    })
}

/// Checks heartbeat deadman timeout at `now_ns` and writes any emitted actions into `out_actions`.
///
/// Caller must set `out_actions->struct_size = sizeof(risk_monitor_actions_t)` before calling.
///
/// # Safety
/// `monitor` and `out_actions` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_monitor_check_deadman(
    monitor: *mut risk_monitor_t,
    now_ns: u64,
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
        check_struct_size::<risk_monitor_actions_t>(out_ref.struct_size)?;
        let mut buf = [None; RISK_MONITOR_MAX_ACTIONS];
        let count = m.inner.check_deadman_into(TimestampNs(now_ns), &mut buf);
        write_actions(&buf, count, out_ref)
    })
}
