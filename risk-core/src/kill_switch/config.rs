//! Kill-switch monitor configuration and emitted control actions.

use crate::types::{KillSwitchActionFilter, KillSwitchMode, ScopeKey};

/// Policy & threshold configuration for [`RiskMonitor`](crate::RiskMonitor).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RiskMonitorConfig {
    /// Target scope governed by this monitor.
    pub scope: ScopeKey,
    /// Maximum tolerated intraday peak-to-trough drawdown in cash quanta.
    pub max_intraday_drawdown_quanta: Option<i128>,
    /// Maximum tolerated daily realized+unrealized loss relative to session start (`> 0`).
    pub max_daily_loss_quanta: Option<i128>,
    /// Consecutive losing trades before triggering `ReduceOnly`.
    pub max_consecutive_losses: Option<u32>,
    /// Reject count threshold within anomaly window before tripping `Halted`.
    pub reject_burst_limit: Option<u32>,
    /// Window for counting reject bursts in nanoseconds.
    pub reject_burst_window_ns: u64,
    /// Heartbeat deadman timeout in nanoseconds (`now - last_heartbeat > timeout`).
    pub deadman_timeout_ns: Option<u64>,
    /// Mode entered on drawdown/loss trip (`ReduceOnly` or `Halted`).
    pub loss_trip_mode: KillSwitchMode,
    /// When `true` (default), tripping `ReduceOnly` or `Halted` on loss emits
    /// `CancelAllResting` automatically (ADR 0004 §5).
    pub cancel_increasing_on_loss_trip: bool,
}

impl Default for RiskMonitorConfig {
    fn default() -> Self {
        Self {
            scope: ScopeKey::Global,
            max_intraday_drawdown_quanta: None,
            max_daily_loss_quanta: None,
            max_consecutive_losses: None,
            reject_burst_limit: None,
            reject_burst_window_ns: 60_000_000_000,
            deadman_timeout_ns: None,
            loss_trip_mode: KillSwitchMode::ReduceOnly,
            cancel_increasing_on_loss_trip: true,
        }
    }
}

/// Deterministic alert & control action emitted by [`RiskMonitor`](crate::RiskMonitor).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum RiskAction {
    /// Transition kill-switch mode for `scope`.
    SetKillSwitch {
        /// Target scope.
        scope: ScopeKey,
        /// New operational mode.
        mode: KillSwitchMode,
    },
    /// Cancel resting orders in `scope` matching `filter`.
    CancelAllResting {
        /// Target scope.
        scope: ScopeKey,
        /// Whether to cancel only risk-increasing orders or all orders.
        filter: KillSwitchActionFilter,
    },
    /// Emit diagnostic alert for operators / telemetry.
    EmitAlert {
        /// Scope triggering alert.
        scope: ScopeKey,
        /// Short machine-readable trigger code.
        code: &'static str,
    },
}
