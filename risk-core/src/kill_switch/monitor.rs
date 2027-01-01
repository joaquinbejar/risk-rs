//! Deterministic real-time drawdown, consecutive-loss, reject-burst, and deadman monitor.

use std::collections::VecDeque;

use super::config::{RiskAction, RiskMonitorConfig};
use crate::types::{KillSwitchActionFilter, KillSwitchMode, RiskError, TimestampNs};

/// Maximum number of [`RiskAction`]s a single [`RiskMonitor`] trigger can emit
/// (`[SetKillSwitch, CancelAllResting?, EmitAlert]`).
pub const RISK_MONITOR_MAX_ACTIONS: usize = 3;

fn collect_actions(
    out: &[Option<RiskAction>; RISK_MONITOR_MAX_ACTIONS],
    count: usize,
) -> Vec<RiskAction> {
    let mut actions = Vec::with_capacity(count);
    for item in out.iter().take(count) {
        if let Some(action) = *item {
            actions.push(action);
        }
    }
    actions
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

    /// Starts a new trading session at `equity`.
    ///
    /// Resets the daily-loss baseline, the peak equity, the consecutive-loss count, and the
    /// recorded rejects. It does **not** change [`current_mode`](Self::current_mode): a tripped
    /// monitor stays tripped until [`rearm`](Self::rearm). The heartbeat is also kept, so a
    /// session start never hides a deadman timeout.
    pub fn start_session(&mut self, equity: i128) {
        self.session_start_equity = equity;
        self.peak_equity = equity;
        self.current_equity = equity;
        self.consecutive_losses = 0;
        self.reject_count = 0;
        self.reject_window.runs.clear();
        self.reject_window.total = 0;
    }

    /// Returns a tripped monitor to [`KillSwitchMode::Active`] and returns the action that
    /// propagates it, or `None` if it was already active.
    ///
    /// Thresholds still breached trip again on the next update, so call
    /// [`start_session`](Self::start_session) first when the baselines must change too.
    pub fn rearm(&mut self) -> Option<RiskAction> {
        if self.current_mode == KillSwitchMode::Active {
            return None;
        }
        self.current_mode = KillSwitchMode::Active;
        Some(RiskAction::SetKillSwitch {
            scope: self.config.scope,
            mode: KillSwitchMode::Active,
        })
    }

    /// Records a deposit (`amount > 0`) or withdrawal (`amount < 0`) by moving the session start,
    /// peak, and current equity by `amount`.
    ///
    /// Drawdown and daily loss are unchanged: a withdrawal is not a loss and a deposit does not
    /// hide one. Call it before the first equity update that includes the cash flow.
    ///
    /// # Errors
    /// Returns [`RiskError::ArithmeticOverflow`] and leaves the monitor unchanged on overflow.
    pub fn apply_cash_flow(&mut self, amount: i128) -> Result<(), RiskError> {
        let shift = |equity: i128| {
            equity
                .checked_add(amount)
                .ok_or(RiskError::ArithmeticOverflow)
        };
        let session_start = shift(self.session_start_equity)?;
        let peak = shift(self.peak_equity)?;
        let current = shift(self.current_equity)?;
        self.session_start_equity = session_start;
        self.peak_equity = peak;
        self.current_equity = current;
        Ok(())
    }

    /// Updates equity snapshot, checks drawdown & daily loss triggers, and writes any
    /// emitted actions into `out` without heap allocation, returning the number of
    /// actions written (`0..=RISK_MONITOR_MAX_ACTIONS`).
    pub fn on_equity_update_into(
        &mut self,
        equity: i128,
        out: &mut [Option<RiskAction>; RISK_MONITOR_MAX_ACTIONS],
    ) -> usize {
        *out = [None; RISK_MONITOR_MAX_ACTIONS];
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
            return self.trip_mode_into(
                target_mode,
                if dd_tripped {
                    "INTRADAY_DRAWDOWN_BREACH"
                } else {
                    "DAILY_LOSS_BREACH"
                },
                out,
            );
        }
        0
    }

    /// Updates equity snapshot, checks drawdown & daily loss triggers, and emits actions.
    pub fn on_equity_update(&mut self, equity: i128) -> Vec<RiskAction> {
        let mut out = [None; RISK_MONITOR_MAX_ACTIONS];
        let count = self.on_equity_update_into(equity, &mut out);
        collect_actions(&out, count)
    }

    /// Records a closed trade's realized PnL (`< 0` counts toward consecutive losses) and
    /// writes any emitted actions into `out` without heap allocation, returning the
    /// number of actions written (`0..=RISK_MONITOR_MAX_ACTIONS`).
    pub fn on_trade_pnl_into(
        &mut self,
        realized_pnl: i128,
        out: &mut [Option<RiskAction>; RISK_MONITOR_MAX_ACTIONS],
    ) -> usize {
        *out = [None; RISK_MONITOR_MAX_ACTIONS];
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
            return self.trip_mode_into(
                self.config
                    .loss_trip_mode
                    .stricter(KillSwitchMode::ReduceOnly),
                "CONSECUTIVE_LOSSES",
                out,
            );
        }
        0
    }

    /// Records a closed trade's realized PnL (`< 0` counts toward consecutive losses).
    pub fn on_trade_pnl(&mut self, realized_pnl: i128) -> Vec<RiskAction> {
        let mut out = [None; RISK_MONITOR_MAX_ACTIONS];
        let count = self.on_trade_pnl_into(realized_pnl, &mut out);
        collect_actions(&out, count)
    }

    /// Records an upstream/ordstate order rejection, checks reject-burst limits using an
    /// exact half-open sliding window `(effective_now - window_ns, effective_now]`, and
    /// writes any emitted actions into `out` without allocating for the output slice,
    /// returning the number of actions written (`0..=RISK_MONITOR_MAX_ACTIONS`).
    ///
    /// Performs zero heap allocations when `reject_burst_limit` is `None` or `<= Some(1)`,
    /// when `reject_burst_window_ns == 0`, or when the sliding reject window has been
    /// pre-sized via [`RiskMonitor::with_preallocated_reject_window`] or
    /// [`RiskMonitor::reserve_reject_window`].
    pub fn on_reject_into(
        &mut self,
        now: TimestampNs,
        out: &mut [Option<RiskAction>; RISK_MONITOR_MAX_ACTIONS],
    ) -> usize {
        *out = [None; RISK_MONITOR_MAX_ACTIONS];
        let Some(limit) = self.config.reject_burst_limit else {
            return 0;
        };

        let effective_now = TimestampNs(now.0.max(self.reject_last_ts.0));
        if limit <= 1 {
            self.reject_last_ts = effective_now;
            return self.trip_mode_into(KillSwitchMode::Halted, "REJECT_BURST", out);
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
                return self.trip_mode_into(KillSwitchMode::Halted, "REJECT_BURST", out);
            }
            return 0;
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
            return self.trip_mode_into(KillSwitchMode::Halted, "REJECT_BURST", out);
        }
        0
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
        let mut out = [None; RISK_MONITOR_MAX_ACTIONS];
        let count = self.on_reject_into(now, &mut out);
        collect_actions(&out, count)
    }

    /// Updates heartbeat timestamp (forward-only) and emits no actions.
    pub fn on_heartbeat(&mut self, now: TimestampNs) {
        if now.0 > self.last_heartbeat.0 {
            self.last_heartbeat = now;
        }
    }

    /// Checks heartbeat deadman switch at `now` and writes any emitted actions into `out`
    /// without heap allocation, returning the number of actions written
    /// (`0..=RISK_MONITOR_MAX_ACTIONS`).
    pub fn check_deadman_into(
        &mut self,
        now: TimestampNs,
        out: &mut [Option<RiskAction>; RISK_MONITOR_MAX_ACTIONS],
    ) -> usize {
        *out = [None; RISK_MONITOR_MAX_ACTIONS];
        if let Some(timeout) = self.config.deadman_timeout_ns
            && now.0.saturating_sub(self.last_heartbeat.0) > timeout
        {
            return self.trip_mode_into(KillSwitchMode::Halted, "DEADMAN_TIMEOUT", out);
        }
        0
    }

    /// Checks heartbeat deadman switch at `now`.
    pub fn check_deadman(&mut self, now: TimestampNs) -> Vec<RiskAction> {
        let mut out = [None; RISK_MONITOR_MAX_ACTIONS];
        let count = self.check_deadman_into(now, &mut out);
        collect_actions(&out, count)
    }

    fn trip_mode_into(
        &mut self,
        target_mode: KillSwitchMode,
        code: &'static str,
        out: &mut [Option<RiskAction>; RISK_MONITOR_MAX_ACTIONS],
    ) -> usize {
        let next = self.current_mode.stricter(target_mode);
        if next == self.current_mode {
            return 0;
        }
        self.current_mode = next;
        let mut idx = 0;
        out[idx] = Some(RiskAction::SetKillSwitch {
            scope: self.config.scope,
            mode: next,
        });
        idx += 1;
        if self.config.cancel_increasing_on_loss_trip {
            let filter = if next == KillSwitchMode::Halted {
                KillSwitchActionFilter::All
            } else {
                KillSwitchActionFilter::RiskIncreasingOnly
            };
            out[idx] = Some(RiskAction::CancelAllResting {
                scope: self.config.scope,
                filter,
            });
            idx += 1;
        }
        out[idx] = Some(RiskAction::EmitAlert {
            scope: self.config.scope,
            code,
        });
        idx + 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ScopeKey;

    fn base_cfg() -> RiskMonitorConfig {
        RiskMonitorConfig {
            scope: ScopeKey::Global,
            ..RiskMonitorConfig::default()
        }
    }

    #[test]
    fn on_reject_into_limit_1_cancel_true_and_second_call_zero() {
        let cfg = RiskMonitorConfig {
            reject_burst_limit: Some(1),
            cancel_increasing_on_loss_trip: true,
            ..base_cfg()
        };
        let mut monitor = RiskMonitor::new(cfg, 10_000, TimestampNs(0));
        let mut out = [None; RISK_MONITOR_MAX_ACTIONS];

        let count = monitor.on_reject_into(TimestampNs(10), &mut out);
        assert_eq!(count, 3);
        assert_eq!(
            out,
            [
                Some(RiskAction::SetKillSwitch {
                    scope: ScopeKey::Global,
                    mode: KillSwitchMode::Halted,
                }),
                Some(RiskAction::CancelAllResting {
                    scope: ScopeKey::Global,
                    filter: KillSwitchActionFilter::All,
                }),
                Some(RiskAction::EmitAlert {
                    scope: ScopeKey::Global,
                    code: "REJECT_BURST",
                }),
            ]
        );
        assert_eq!(monitor.current_mode(), KillSwitchMode::Halted);

        // Second call when already Halted writes 0 actions and clears reused `out`.
        let count2 = monitor.on_reject_into(TimestampNs(20), &mut out);
        assert_eq!(count2, 0);
        assert_eq!(out, [None; RISK_MONITOR_MAX_ACTIONS]);
    }

    #[test]
    fn on_reject_into_cancel_false_emits_two_actions() {
        let cfg = RiskMonitorConfig {
            reject_burst_limit: Some(1),
            cancel_increasing_on_loss_trip: false,
            ..base_cfg()
        };
        let mut monitor = RiskMonitor::new(cfg, 10_000, TimestampNs(0));
        let mut out = [None; RISK_MONITOR_MAX_ACTIONS];

        let count = monitor.on_reject_into(TimestampNs(10), &mut out);
        assert_eq!(count, 2);
        assert_eq!(
            out,
            [
                Some(RiskAction::SetKillSwitch {
                    scope: ScopeKey::Global,
                    mode: KillSwitchMode::Halted,
                }),
                Some(RiskAction::EmitAlert {
                    scope: ScopeKey::Global,
                    code: "REJECT_BURST",
                }),
                None,
            ]
        );
    }

    #[test]
    fn reduce_only_trip_with_cancel_true_emits_risk_increasing_only() {
        let cfg = RiskMonitorConfig {
            max_intraday_drawdown_quanta: Some(500),
            loss_trip_mode: KillSwitchMode::ReduceOnly,
            cancel_increasing_on_loss_trip: true,
            ..base_cfg()
        };
        let mut monitor = RiskMonitor::new(cfg, 10_000, TimestampNs(0));
        let mut out = [None; RISK_MONITOR_MAX_ACTIONS];

        assert_eq!(monitor.on_equity_update_into(9_600, &mut out), 0);
        assert_eq!(out, [None; RISK_MONITOR_MAX_ACTIONS]);

        let count = monitor.on_equity_update_into(9_499, &mut out);
        assert_eq!(count, 3);
        assert_eq!(
            out,
            [
                Some(RiskAction::SetKillSwitch {
                    scope: ScopeKey::Global,
                    mode: KillSwitchMode::ReduceOnly,
                }),
                Some(RiskAction::CancelAllResting {
                    scope: ScopeKey::Global,
                    filter: KillSwitchActionFilter::RiskIncreasingOnly,
                }),
                Some(RiskAction::EmitAlert {
                    scope: ScopeKey::Global,
                    code: "INTRADAY_DRAWDOWN_BREACH",
                }),
            ]
        );
        assert_eq!(monitor.current_mode(), KillSwitchMode::ReduceOnly);
    }

    #[test]
    fn into_methods_match_vec_methods_with_exact_parity() {
        let configs = [
            RiskMonitorConfig {
                max_intraday_drawdown_quanta: Some(500),
                max_daily_loss_quanta: Some(800),
                max_consecutive_losses: Some(2),
                reject_burst_limit: Some(3),
                reject_burst_window_ns: 100,
                deadman_timeout_ns: Some(50),
                loss_trip_mode: KillSwitchMode::ReduceOnly,
                cancel_increasing_on_loss_trip: true,
                ..base_cfg()
            },
            RiskMonitorConfig {
                max_intraday_drawdown_quanta: Some(500),
                max_daily_loss_quanta: Some(800),
                max_consecutive_losses: Some(2),
                reject_burst_limit: Some(3),
                reject_burst_window_ns: 100,
                deadman_timeout_ns: Some(50),
                loss_trip_mode: KillSwitchMode::Halted,
                cancel_increasing_on_loss_trip: false,
                ..base_cfg()
            },
        ];

        for cfg in configs {
            // 1. Equity update parity
            let mut m_vec = RiskMonitor::new(cfg, 10_000, TimestampNs(0));
            let mut m_into = RiskMonitor::new(cfg, 10_000, TimestampNs(0));
            let mut out = [None; RISK_MONITOR_MAX_ACTIONS];
            for eq in [10_500, 10_100, 9_900, 9_500] {
                let expected = m_vec.on_equity_update(eq);
                let n = m_into.on_equity_update_into(eq, &mut out);
                let actual: Vec<RiskAction> = out[..n].iter().flatten().copied().collect();
                assert_eq!(actual, expected);
                assert!(out[n..].iter().all(Option::is_none));
                assert_eq!(m_into, m_vec);
            }

            // 2. Trade PnL parity
            let mut m_vec = RiskMonitor::new(cfg, 10_000, TimestampNs(0));
            let mut m_into = RiskMonitor::new(cfg, 10_000, TimestampNs(0));
            for pnl in [-10, 5, -1, 0, -2, -3] {
                let expected = m_vec.on_trade_pnl(pnl);
                let n = m_into.on_trade_pnl_into(pnl, &mut out);
                let actual: Vec<RiskAction> = out[..n].iter().flatten().copied().collect();
                assert_eq!(actual, expected);
                assert!(out[n..].iter().all(Option::is_none));
                assert_eq!(m_into, m_vec);
            }

            // 3. Reject burst parity (sliding window + trip + post-trip)
            let mut m_vec = RiskMonitor::new(cfg, 10_000, TimestampNs(0));
            let mut m_into = RiskMonitor::new(cfg, 10_000, TimestampNs(0));
            for ts in [10, 20, 200, 210, 220, 230] {
                let expected = m_vec.on_reject(TimestampNs(ts));
                let n = m_into.on_reject_into(TimestampNs(ts), &mut out);
                let actual: Vec<RiskAction> = out[..n].iter().flatten().copied().collect();
                assert_eq!(actual, expected);
                assert!(out[n..].iter().all(Option::is_none));
                assert_eq!(m_into, m_vec);
            }

            // 4. Deadman parity
            let mut m_vec = RiskMonitor::new(cfg, 10_000, TimestampNs(0));
            let mut m_into = RiskMonitor::new(cfg, 10_000, TimestampNs(0));
            m_vec.on_heartbeat(TimestampNs(10));
            m_into.on_heartbeat(TimestampNs(10));
            for ts in [40, 60, 61, 100] {
                let expected = m_vec.check_deadman(TimestampNs(ts));
                let n = m_into.check_deadman_into(TimestampNs(ts), &mut out);
                let actual: Vec<RiskAction> = out[..n].iter().flatten().copied().collect();
                assert_eq!(actual, expected);
                assert!(out[n..].iter().all(Option::is_none));
                assert_eq!(m_into, m_vec);
            }
        }
    }
}
