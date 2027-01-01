//! `RiskMonitor` session start, re-arming, and cash-flow adjustment.

use risk_rs::{
    KillSwitchMode, RiskAction, RiskError, RiskMonitor, RiskMonitorConfig, ScopeKey, TimestampNs,
};

fn monitor() -> RiskMonitor {
    let config = RiskMonitorConfig {
        max_intraday_drawdown_quanta: Some(100),
        max_daily_loss_quanta: Some(150),
        max_consecutive_losses: Some(3),
        reject_burst_limit: Some(3),
        deadman_timeout_ns: Some(1_000),
        ..RiskMonitorConfig::default()
    };
    RiskMonitor::new(config, 1_000, TimestampNs(0))
}

#[test]
fn new_session_resets_baselines_but_not_the_kill_switch() {
    let mut m = monitor();
    m.on_trade_pnl(-1);
    m.on_trade_pnl(-1);
    m.on_reject(TimestampNs(1));
    m.on_reject(TimestampNs(2));
    assert!(!m.on_equity_update(850).is_empty());
    assert_eq!(m.current_mode(), KillSwitchMode::ReduceOnly);

    m.start_session(850);
    assert_eq!(m.current_mode(), KillSwitchMode::ReduceOnly);
    assert_eq!(
        m.rearm(),
        Some(RiskAction::SetKillSwitch {
            scope: ScopeKey::Global,
            mode: KillSwitchMode::Active,
        })
    );
    assert_eq!(m.rearm(), None);

    // Old equity peak, loss streak, and rejects no longer count.
    assert!(m.on_equity_update(760).is_empty());
    assert!(m.on_trade_pnl(-1).is_empty());
    assert!(m.on_reject(TimestampNs(3)).is_empty());
    assert!(!m.on_equity_update(749).is_empty());
}

#[test]
fn rearm_alone_trips_again_and_session_start_keeps_the_deadman() {
    let mut m = monitor();
    m.on_equity_update(850);
    m.rearm();
    assert!(!m.on_equity_update(850).is_empty());

    let mut m = monitor();
    m.start_session(1_000);
    assert!(!m.check_deadman(TimestampNs(1_001)).is_empty());
}

#[test]
fn cash_flows_do_not_change_drawdown_or_daily_loss() {
    let mut m = monitor();
    m.on_equity_update(950);
    // A withdrawal of 500 is not a loss.
    m.apply_cash_flow(-500).unwrap();
    assert!(m.on_equity_update(450).is_empty());
    // A deposit does not hide the drawdown of 50 already taken.
    m.apply_cash_flow(1_000).unwrap();
    assert!(m.on_equity_update(1_400).is_empty());
    assert!(!m.on_equity_update(1_399).is_empty());

    let mut m = monitor();
    let before = m.clone();
    assert_eq!(
        m.apply_cash_flow(i128::MAX).unwrap_err(),
        RiskError::ArithmeticOverflow
    );
    assert_eq!(m, before);
}
