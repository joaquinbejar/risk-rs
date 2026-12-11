//! Automated post-trade and telemetry kill-switch triggers (`RiskMonitor`, ADR 0004 §5).

use std::collections::VecDeque;

use crate::types::{KillSwitchActionFilter, KillSwitchMode, ScopeKey, TimestampNs};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
struct RejectRun {
    ts: TimestampNs,
    count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
struct ExactRejectWindow {
    runs: VecDeque<RejectRun>,
    total: u64,
}

const LAZY_REJECT_WINDOW_PREALLOC_CAP: usize = 1_024;

impl ExactRejectWindow {
    const fn new() -> Self {
        Self {
            runs: VecDeque::new(),
            total: 0,
        }
    }

    fn trim_to(&mut self, max_total: u64) {
        while self.total > max_total {
            let excess = self.total - max_total;
            let Some(front) = self.runs.front_mut() else {
                self.total = 0;
                break;
            };
            let front_count = u64::from(front.count);
            if front_count <= excess {
                self.total -= front_count;
                self.runs.pop_front();
            } else if let Ok(drop_count) = u32::try_from(excess) {
                front.count -= drop_count;
                self.total -= excess;
            } else {
                break;
            }
        }
    }
}

/// Stateful deterministic real-time monitor decoupled from `AccountHealth` (Claude R9).
///
/// # Reject Window Complexity & Allocation
///
/// When `reject_burst_limit >= Some(2)` and `reject_burst_window_ns > 0`, [`RiskMonitor::on_reject`]
/// tracks an exact sliding window using one 16-byte run per distinct active timestamp, taking
/// `O(min(distinct_timestamps, limit))` memory (at most `limit` entries).
///
/// - [`RiskMonitor::new`] is `const` and performs no heap allocation; the first [`RiskMonitor::on_reject`]
///   lazily reserves `min(limit, 1_024)` run slots in a single allocation and grows only if more
///   than `1_024` distinct timestamps are concurrently active within the window.
/// - [`RiskMonitor::with_preallocated_reject_window`] and [`RiskMonitor::reserve_reject_window`]
///   allow pre-sizing up to `limit` run slots upfront to avoid hot-path allocations.
/// - [`RiskMonitor::on_reject`] is `O(1)` amortized, with a one-off `O(limit)` expiry cost
///   (`O(min(distinct_timestamps, limit))` pops) on the first call after a quiet period exceeding
///   `reject_burst_window_ns`.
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
    reject_window: ExactRejectWindow,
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
            reject_window: ExactRejectWindow::new(),
            last_heartbeat: now,
            current_mode: KillSwitchMode::Active,
        }
    }

    /// Initializes a new [`RiskMonitor`] at `now` with `initial_equity`, pre-reserving up to
    /// `max_prealloc_runs` distinct-timestamp run slots in the sliding reject window.
    ///
    /// When `config.reject_burst_limit >= Some(2)` and `config.reject_burst_window_ns > 0`,
    /// this reserves `min(limit, max_prealloc_runs)` entries upfront in one allocation. When the
    /// sliding window is disabled (`None`, `<= Some(1)`, or `reject_burst_window_ns == 0`), no
    /// reject-window allocation is performed.
    #[must_use]
    pub fn with_preallocated_reject_window(
        config: RiskMonitorConfig,
        initial_equity: i128,
        now: TimestampNs,
        max_prealloc_runs: usize,
    ) -> Self {
        let mut monitor = Self::new(config, initial_equity, now);
        monitor.reserve_reject_window(max_prealloc_runs);
        monitor
    }

    /// Pre-reserves capacity for at least `additional` additional distinct-timestamp runs in the
    /// exact sliding reject window, capped at `reject_burst_limit - current_runs`.
    ///
    /// This is a no-op when `reject_burst_limit` is `None` or `<= Some(1)`, when
    /// `reject_burst_window_ns == 0`, or when `additional == 0`.
    pub fn reserve_reject_window(&mut self, additional: usize) {
        let Some(limit) = self.config.reject_burst_limit else {
            return;
        };
        if limit < 2 || self.config.reject_burst_window_ns == 0 || additional == 0 {
            return;
        }
        let limit_runs = usize::try_from(limit).unwrap_or(usize::MAX);
        let remaining = limit_runs.saturating_sub(self.reject_window.runs.len());
        let reserve_count = additional.min(remaining);
        if reserve_count > 0 {
            self.reject_window.runs.reserve(reserve_count);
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
    /// using an exact half-open sliding window `(effective_now - window_ns, effective_now]`.
    ///
    /// Timestamps are clamped monotonically (`effective_now = now.max(last_ts)`). Any
    /// previously recorded reject whose timestamp satisfies
    /// `oldest + window_ns <= effective_now` has expired and is evicted before counting
    /// the current reject. When `reject_burst_window_ns == 0`, only rejects at the same
    /// effective timestamp are counted together. When `reject_burst_limit <= Some(1)`,
    /// the first reject immediately trips [`KillSwitchMode::Halted`].
    ///
    /// # Complexity & Allocation
    ///
    /// When `reject_burst_limit >= Some(2)` and `reject_burst_window_ns > 0`, the window
    /// stores one 16-byte run per distinct active timestamp, using
    /// `O(min(distinct_timestamps, limit))` memory. On the first lazy allocation (when the
    /// window capacity is still `0`), it reserves `min(limit, 1_024)` run slots upfront in one
    /// allocation instead of incremental doubling; pre-size via
    /// [`RiskMonitor::with_preallocated_reject_window`] or [`RiskMonitor::reserve_reject_window`]
    /// to eliminate even that initial allocation on the hot path.
    ///
    /// Amortized runtime is `O(1)` per call, with a one-off `O(limit)` expiry pass
    /// (`O(min(distinct_timestamps, limit))` pops) on the first call after a quiet period
    /// exceeding `reject_burst_window_ns`.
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
        while let Some(front) = self.reject_window.runs.front() {
            if front
                .ts
                .0
                .checked_add(window_ns)
                .is_some_and(|exp| exp <= effective_now.0)
            {
                self.reject_window.total = self
                    .reject_window
                    .total
                    .saturating_sub(u64::from(front.count));
                self.reject_window.runs.pop_front();
            } else {
                break;
            }
        }

        let limit_u64 = u64::from(limit);
        let coalesced = match self.reject_window.runs.back_mut() {
            Some(back) if back.ts == effective_now && back.count < u32::MAX => {
                back.count += 1;
                self.reject_window.total += 1;
                true
            }
            _ => false,
        };
        if !coalesced {
            if self.reject_window.runs.capacity() == 0 {
                let prealloc = usize::try_from(limit)
                    .unwrap_or(usize::MAX)
                    .min(LAZY_REJECT_WINDOW_PREALLOC_CAP);
                self.reject_window.runs.reserve(prealloc);
            }
            // Keep `runs.len() <= limit` before pushing so a preallocated window of
            // `limit` slots never transiently grows to `limit + 1`.
            self.reject_window.trim_to(limit_u64 - 1);
            self.reject_window.runs.push_back(RejectRun {
                ts: effective_now,
                count: 1,
            });
            self.reject_window.total += 1;
        }

        self.reject_window.trim_to(limit_u64);

        if self.reject_window.total >= limit_u64 {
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
