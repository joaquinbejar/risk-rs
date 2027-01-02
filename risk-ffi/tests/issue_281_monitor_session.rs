//! The C session operations of the monitor match `RiskMonitor` step by step (#281).

use risk_core::{
    KillSwitchMode, RISK_MONITOR_MAX_ACTIONS, RiskMonitor, RiskMonitorConfig, ScopeKey, TimestampNs,
};
use risk_ffi::*;

fn c_config() -> risk_monitor_config_t {
    risk_monitor_config_t {
        struct_size: size_of::<risk_monitor_config_t>() as u32,
        loss_trip_mode: RISK_KILL_SWITCH_REDUCE_ONLY,
        scope: risk_scope_key_t {
            kind: RISK_SCOPE_GLOBAL,
            ..Default::default()
        },
        has_max_intraday_drawdown_quanta: 1,
        max_intraday_drawdown_quanta: risk_i128_t::from_i128(500),
        has_max_consecutive_losses: 1,
        max_consecutive_losses: 2,
        ..Default::default()
    }
}

fn core_monitor() -> RiskMonitor {
    RiskMonitor::new(
        RiskMonitorConfig {
            scope: ScopeKey::Global,
            max_intraday_drawdown_quanta: Some(500),
            max_daily_loss_quanta: None,
            max_consecutive_losses: Some(2),
            reject_burst_limit: None,
            reject_burst_window_ns: 0,
            deadman_timeout_ns: None,
            loss_trip_mode: KillSwitchMode::ReduceOnly,
            cancel_increasing_on_loss_trip: false,
        },
        10_000,
        TimestampNs(0),
    )
}

enum Step {
    Session(i128),
    Rearm,
    Flow(i128),
    Equity(i128),
    Pnl(i128),
}

#[test]
fn session_operations_match_the_core_monitor() {
    use Step::{Equity, Flow, Pnl, Rearm, Session};
    let steps = [
        Flow(-4_000),
        Equity(6_000),
        Equity(5_499),
        Session(5_499),
        Equity(5_499),
        Rearm,
        Rearm,
        Flow(i128::MAX),
        Equity(5_499),
        Pnl(-1),
        Session(5_000),
        Pnl(-1),
        Pnl(-1),
        Rearm,
        Flow(1_000),
        Equity(5_499),
    ];
    let mut core = core_monitor();
    let mut handle = core::ptr::null_mut();
    let cfg = c_config();
    // SAFETY: every pointer below refers to a live local or to the handle created here.
    unsafe {
        assert_eq!(
            risk_monitor_create(&cfg, risk_i128_t::from_i128(10_000), 0, &mut handle),
            RISK_STATUS_OK
        );
    }
    for (i, step) in steps.iter().enumerate() {
        let mut out = [None; RISK_MONITOR_MAX_ACTIONS];
        let mut actions = risk_monitor_actions_t {
            struct_size: size_of::<risk_monitor_actions_t>() as u32,
            ..Default::default()
        };
        // SAFETY: `handle` is live and `actions` is a sized local.
        let (count, want, got) = unsafe {
            match *step {
                Session(v) => {
                    core.start_session(v);
                    let st = risk_monitor_start_session(handle, risk_i128_t::from_i128(v));
                    (0, RISK_STATUS_OK, st)
                }
                Rearm => {
                    let n = usize::from(core.rearm().is_some());
                    (n, RISK_STATUS_OK, risk_monitor_rearm(handle, &mut actions))
                }
                Flow(v) => {
                    let want = match core.apply_cash_flow(v) {
                        Ok(()) => RISK_STATUS_OK,
                        Err(_) => RISK_STATUS_ARITHMETIC_OVERFLOW,
                    };
                    let st = risk_monitor_apply_cash_flow(handle, risk_i128_t::from_i128(v));
                    (0, want, st)
                }
                Equity(v) => {
                    let n = core.on_equity_update_into(v, &mut out);
                    let eq = risk_i128_t::from_i128(v);
                    let st = risk_monitor_on_equity_update(handle, eq, &mut actions);
                    (n, RISK_STATUS_OK, st)
                }
                Pnl(v) => {
                    let n = core.on_trade_pnl_into(v, &mut out);
                    let pnl = risk_i128_t::from_i128(v);
                    let st = risk_monitor_on_trade_pnl(handle, pnl, &mut actions);
                    (n, RISK_STATUS_OK, st)
                }
            }
        };
        assert_eq!(got, want, "status of step {i}");
        assert_eq!(actions.len as usize, count, "actions of step {i}");
        let mut mode = u32::MAX;
        // SAFETY: `handle` is live and `mode` is a local.
        unsafe {
            assert_eq!(risk_monitor_current_mode(handle, &mut mode), RISK_STATUS_OK);
        }
        let want_mode = match core.current_mode() {
            KillSwitchMode::Active => RISK_KILL_SWITCH_ACTIVE,
            KillSwitchMode::ReduceOnly => RISK_KILL_SWITCH_REDUCE_ONLY,
            KillSwitchMode::Halted => RISK_KILL_SWITCH_HALTED,
        };
        assert_eq!(mode, want_mode, "mode after step {i}");
    }
    // SAFETY: `handle` was created above and is destroyed once.
    unsafe { risk_monitor_destroy(handle) };
}
