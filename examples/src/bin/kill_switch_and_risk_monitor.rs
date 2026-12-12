//! Example 4: Deterministic rate limiters, LULD circuit breaker, BorrowTracker, and RiskMonitor.

use risk_rs::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 1. Zero-division ScaledTokenBucket & RingSlidingWindow
    let mut bucket = ScaledTokenBucket::new(10, 5, TimestampNs(0), true)?;
    assert!(bucket.try_consume(TimestampNs(1_000_000_000), 6, false)?);
    assert_eq!(bucket.whole_tokens(), 4);

    let mut ring = RingSlidingWindow::new(2, 1_000_000_000, true)?;
    assert!(ring.check_and_record(TimestampNs(100), false));
    assert!(ring.check_and_record(TimestampNs(200), false));
    assert!(!ring.check_and_record(TimestampNs(300), false)); // Burst capped
    assert!(ring.check_and_record(TimestampNs(300), true)); // Cancel exempt

    // 2. LULD price breaker & BorrowTracker short-locate
    let mut luld = LuldBreaker::new(500, 5_000_000_000, 10_000_000_000, 10_000, TimestampNs(0))?;
    assert!(
        luld.observe_price(10_200, TimestampNs(1_000_000_000))
            .is_ok()
    );
    assert_eq!(
        luld.observe_price(10_800, TimestampNs(2_000_000_000)),
        Err(RejectReason::CircuitBreakerTripped)
    );

    let mut borrow = BorrowTracker::new();
    borrow.set_allocated_borrow(AccountId(1), AssetId(1), 50);
    assert!(
        borrow
            .check_short_locate(AccountId(1), AssetId(1), 10, 0, 50)
            .is_ok()
    );
    assert_eq!(
        borrow.check_short_locate(AccountId(1), AssetId(1), 10, 0, 70),
        Err(RejectReason::ShortLocateInsufficient)
    );

    // 3. RiskMonitor drawdown + reject burst + deadman switch
    let mon_cfg = RiskMonitorConfig {
        scope: ScopeKey::Account(AccountId(1)),
        max_intraday_drawdown_quanta: Some(10_000),
        max_consecutive_losses: Some(3),
        reject_burst_limit: Some(3),
        reject_burst_window_ns: 1_000_000_000,
        deadman_timeout_ns: Some(5_000_000_000),
        loss_trip_mode: KillSwitchMode::ReduceOnly,
        cancel_increasing_on_loss_trip: true,
        ..RiskMonitorConfig::default()
    };
    let mut monitor =
        RiskMonitor::with_preallocated_reject_window(mon_cfg, 100_000, TimestampNs(0), 8);
    let dd_actions = monitor.on_equity_update(85_000);
    assert_eq!(monitor.current_mode(), KillSwitchMode::ReduceOnly);
    assert!(!dd_actions.is_empty());

    let deadman_actions = monitor.check_deadman(TimestampNs(10_000_000_000));
    assert_eq!(monitor.current_mode(), KillSwitchMode::Halted);
    assert!(!deadman_actions.is_empty());

    println!("kill_switch_and_risk_monitor: ok");
    Ok(())
}
