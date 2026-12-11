//! Automated post-trade and telemetry kill-switch triggers (`RiskMonitor`, ADR 0004 §5).

use crate::rate_limit::{BucketedSlidingWindow, RingSlidingWindow};
use crate::types::{KillSwitchActionFilter, KillSwitchMode, ScopeKey, TimestampNs};

const REJECT_RING_THRESHOLD: u32 = 4_096;
const REJECT_BUCKET_COUNT: usize = 64;

/// Policy & threshold configuration for [`RiskMonitor`].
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

/// Deterministic alert & control action emitted by [`RiskMonitor`].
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

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
enum RejectWindow {
    Uninitialized,
    Ring(RingSlidingWindow),
    Bucketed(BucketedSlidingWindow),
}

/// Stateful deterministic real-time monitor decoupled from `AccountHealth` (Claude R9).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RiskMonitor {
    config: RiskMonitorConfig,
    session_start_equity: i128,
    peak_equity: i128,
    current_equity: i128,
    consecutive_losses: u32,
    reject_last_ts: TimestampNs,
    reject_count: u32,
    reject_window: RejectWindow,
    last_heartbeat: TimestampNs,
    current_mode: KillSwitchMode,
}

impl RiskMonitor {
    /// Initializes a new [`RiskMonitor`] at `now` with `initial_equity`.
    #[must_use]
    pub const fn new(config: RiskMonitorConfig, initial_equity: i128, now: TimestampNs) -> Self {
        Self {
            config,
            session_start_equity: initial_equity,
            peak_equity: initial_equity,
            current_equity: initial_equity,
            consecutive_losses: 0,
            reject_last_ts: now,
            reject_count: 0,
            reject_window: RejectWindow::Uninitialized,
            last_heartbeat: now,
            current_mode: KillSwitchMode::Active,
        }
    }

    /// Returns the monitor's current operational mode.
    #[must_use]
    pub const fn current_mode(&self) -> KillSwitchMode {
        self.current_mode
    }

    /// Updates equity snapshot, checks drawdown & daily loss triggers, and emits actions.
    pub fn on_equity_update(&mut self, equity: i128) -> Vec<RiskAction> {
        let mut actions = Vec::new();
        self.current_equity = equity;
        if equity > self.peak_equity {
            self.peak_equity = equity;
        }

        let drawdown = self.peak_equity.saturating_sub(equity);
        let daily_loss = self.session_start_equity.saturating_sub(equity);

        let dd_tripped = self
            .config
            .max_intraday_drawdown_quanta
            .is_some_and(|max| drawdown > max);
        let dl_tripped = self
            .config
            .max_daily_loss_quanta
            .is_some_and(|max| daily_loss > max);

        if dd_tripped || dl_tripped {
            let target_mode = if self.config.loss_trip_mode == KillSwitchMode::Active {
                KillSwitchMode::ReduceOnly
            } else {
                self.config.loss_trip_mode
            };
            self.trip_mode(
                target_mode,
                if dd_tripped {
                    "INTRADAY_DRAWDOWN_BREACH"
                } else {
                    "DAILY_LOSS_BREACH"
                },
                &mut actions,
            );
        }
        actions
    }

    /// Records a closed trade's realized PnL (`< 0` counts toward consecutive losses).
    pub fn on_trade_pnl(&mut self, realized_pnl: i128) -> Vec<RiskAction> {
        let mut actions = Vec::new();
        if realized_pnl < 0 {
            self.consecutive_losses = self.consecutive_losses.saturating_add(1);
        } else if realized_pnl > 0 {
            self.consecutive_losses = 0;
        }
        if self
            .config
            .max_consecutive_losses
            .is_some_and(|max| self.consecutive_losses >= max)
        {
            self.trip_mode(
                self.config
                    .loss_trip_mode
                    .stricter(KillSwitchMode::ReduceOnly),
                "CONSECUTIVE_LOSSES",
                &mut actions,
            );
        }
        actions
    }

    /// Records an upstream/ordstate order rejection and checks reject-burst limits
    /// using a true sliding window.
    pub fn on_reject(&mut self, now: TimestampNs) -> Vec<RiskAction> {
        let mut actions = Vec::new();
        let Some(limit) = self.config.reject_burst_limit else {
            return actions;
        };

        let effective_now = TimestampNs(now.0.max(self.reject_last_ts.0));
        if limit <= 1 {
            self.reject_last_ts = effective_now;
            self.trip_mode(KillSwitchMode::Halted, "REJECT_BURST", &mut actions);
            return actions;
        }

        let window_ns = self.config.reject_burst_window_ns;
        if window_ns == 0 {
            if effective_now.0 > self.reject_last_ts.0 {
                self.reject_last_ts = effective_now;
                self.reject_count = 1;
            } else {
                self.reject_count = self.reject_count.saturating_add(1);
            }
            if self.reject_count >= limit {
                self.trip_mode(KillSwitchMode::Halted, "REJECT_BURST", &mut actions);
            }
            return actions;
        }

        self.reject_last_ts = effective_now;
        if matches!(self.reject_window, RejectWindow::Uninitialized) {
            let cap = limit - 1;
            self.reject_window = if limit <= REJECT_RING_THRESHOLD {
                match RingSlidingWindow::new(cap as usize, window_ns, false) {
                    Ok(w) => RejectWindow::Ring(w),
                    Err(_) => {
                        self.trip_mode(KillSwitchMode::Halted, "REJECT_BURST", &mut actions);
                        return actions;
                    }
                }
            } else {
                let buckets = usize::try_from(window_ns.min(REJECT_BUCKET_COUNT as u64))
                    .unwrap_or(REJECT_BUCKET_COUNT);
                match BucketedSlidingWindow::new(u64::from(cap), window_ns, buckets, false) {
                    Ok(w) => RejectWindow::Bucketed(w),
                    Err(_) => {
                        self.trip_mode(KillSwitchMode::Halted, "REJECT_BURST", &mut actions);
                        return actions;
                    }
                }
            };
        }

        let within_limit = match &mut self.reject_window {
            RejectWindow::Uninitialized => false,
            RejectWindow::Ring(w) => w.check_and_record(effective_now, false),
            RejectWindow::Bucketed(w) => w.check_and_record(effective_now, false),
        };
        if !within_limit {
            self.trip_mode(KillSwitchMode::Halted, "REJECT_BURST", &mut actions);
        }
        actions
    }

    /// Updates heartbeat timestamp (forward-only) and emits no actions.
    pub fn on_heartbeat(&mut self, now: TimestampNs) {
        if now.0 > self.last_heartbeat.0 {
            self.last_heartbeat = now;
        }
    }

    /// Checks heartbeat deadman switch at `now`.
    pub fn check_deadman(&mut self, now: TimestampNs) -> Vec<RiskAction> {
        let mut actions = Vec::new();
        if let Some(timeout) = self.config.deadman_timeout_ns {
            if now.0.saturating_sub(self.last_heartbeat.0) > timeout {
                self.trip_mode(KillSwitchMode::Halted, "DEADMAN_TIMEOUT", &mut actions);
            }
        }
        actions
    }

    fn trip_mode(
        &mut self,
        target_mode: KillSwitchMode,
        code: &'static str,
        actions: &mut Vec<RiskAction>,
    ) {
        let next = self.current_mode.stricter(target_mode);
        if next == self.current_mode {
            return;
        }
        self.current_mode = next;
        actions.push(RiskAction::SetKillSwitch {
            scope: self.config.scope,
            mode: next,
        });
        if self.config.cancel_increasing_on_loss_trip {
            let filter = if next == KillSwitchMode::Halted {
                KillSwitchActionFilter::All
            } else {
                KillSwitchActionFilter::RiskIncreasingOnly
            };
            actions.push(RiskAction::CancelAllResting {
                scope: self.config.scope,
                filter,
            });
        }
        actions.push(RiskAction::EmitAlert {
            scope: self.config.scope,
            code,
        });
    }
}
