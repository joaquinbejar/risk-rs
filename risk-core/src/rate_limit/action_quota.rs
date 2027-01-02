//! Cumulative action quota that grows with traded volume.

use crate::types::{RejectReason, RiskError, RiskVerdict, TimestampNs};

/// Number of recent sends, and of recent fills, that [`ActionQuota`] remembers one by one.
///
/// Older events are merged into one, always in the direction that leaves less quota.
pub const ACTION_QUOTA_TRACKED_EVENTS: usize = 32;

/// Class of an action, which decides the ceiling that applies to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum QuotaActionClass {
    /// Order that can add risk: allowed up to `limit - reserve`.
    Ordinary,
    /// Order that only reduces risk: allowed up to `limit`.
    RiskReducing,
    /// Cancel: allowed up to `min(limit + cancel_extra, limit * cancel_multiplier)`.
    Cancel,
}

/// One entry of a batch: `weight` actions of the same class.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct QuotaAction {
    /// Class of the actions.
    pub class: QuotaActionClass,
    /// Number of actions that the venue counts (`>= 1`).
    pub weight: u64,
}

/// Parameters of an [`ActionQuota`]. Every value comes from the host.
///
/// The limit is `initial_allowance + floor(traded_notional * credit_actions / credit_notional)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ActionQuotaConfig {
    /// Actions available before any traded volume.
    pub initial_allowance: u64,
    /// Actions earned for every `credit_notional` traded (`0` disables the growth).
    pub credit_actions: u64,
    /// Traded notional that earns `credit_actions`, in the unit of the recorded fills (`>= 1`).
    pub credit_notional: u128,
    /// Additive term of the cancel ceiling.
    pub cancel_extra: u64,
    /// Multiplicative term of the cancel ceiling (`>= 1`).
    pub cancel_multiplier: u32,
    /// Actions of the limit that ordinary orders cannot use.
    ///
    /// This is a local policy. It does not guarantee that the venue accepts the exit.
    pub reserve: u64,
    /// Local actions sent at or after `report.timestamp - report_lag_ns` are treated as not yet
    /// included in a venue report. It should cover at least one round trip to the venue.
    pub report_lag_ns: u64,
    /// When set, a single action of weight 1 is allowed above its ceiling once this time has
    /// passed since the last admitted action.
    pub recovery_interval_ns: Option<u64>,
}

impl ActionQuotaConfig {
    /// Validates the static invariants of the configuration.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] when `credit_notional == 0`, `cancel_multiplier == 0`,
    /// or `recovery_interval_ns == Some(0)`.
    pub const fn validate(&self) -> Result<(), RiskError> {
        if self.credit_notional == 0 {
            return Err(RiskError::InvalidConfig(
                "action quota credit_notional must be positive",
            ));
        }
        if self.cancel_multiplier == 0 {
            return Err(RiskError::InvalidConfig(
                "action quota cancel_multiplier must be positive",
            ));
        }
        if matches!(self.recovery_interval_ns, Some(0)) {
            return Err(RiskError::InvalidConfig(
                "action quota recovery_interval_ns must be positive when set",
            ));
        }
        Ok(())
    }

    /// Returns `(limit, cancel_ceiling)` for a base limit and the notional credited on top of it.
    fn ceilings(&self, limit_base: u64, notional: u128) -> Result<(u64, u64), RiskError> {
        let credit = notional
            .checked_mul(u128::from(self.credit_actions))
            .ok_or(RiskError::ArithmeticOverflow)?
            / self.credit_notional;
        let limit = u64::try_from(credit)
            .ok()
            .and_then(|c| limit_base.checked_add(c))
            .ok_or(RiskError::ArithmeticOverflow)?;
        // Both terms fit in `u128`: each factor is at most 64 bits wide.
        let extra = u128::from(limit) + u128::from(self.cancel_extra);
        let scaled = u128::from(limit) * u128::from(self.cancel_multiplier);
        let cancel = u64::try_from(extra.min(scaled)).map_err(|_| RiskError::ArithmeticOverflow)?;
        Ok((limit, cancel))
    }
}

/// What the venue says about the limit in an [`ActionQuotaReport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ReportedCredit {
    /// Cumulative traded notional. The limit is computed from it.
    TradedNotional(u128),
    /// The limit itself. Later fills add to it from zero, because the venue does not say how much
    /// of the next credit was already earned.
    Limit(u64),
}

/// Usage of the quota as reported by the venue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ActionQuotaReport {
    /// Time at which the host received the report, on the same clock as the other calls.
    pub timestamp: TimestampNs,
    /// Cumulative number of actions used, from every session.
    pub used: u64,
    /// Traded notional or limit.
    pub credit: ReportedCredit,
}

/// Snapshot of an [`ActionQuota`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ActionQuotaStatus {
    /// Actions used.
    pub used: u64,
    /// Current limit, without the extra room for cancels.
    pub limit: u64,
    /// Ordinary orders left.
    pub remaining_ordinary: u64,
    /// Orders that only reduce risk left.
    pub remaining_risk_reducing: u64,
    /// Cancels left.
    pub remaining_cancel: u64,
    /// Earliest time for an action above the ceiling, when recovery is configured.
    pub recovery_at: Option<TimestampNs>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
struct QuotaEvent {
    ts: TimestampNs,
    amount: u128,
}

/// Which timestamp a merged event keeps.
#[derive(Clone, Copy)]
enum MergeTime {
    /// Sends: the newer one, so that they count as not reported for longer.
    Newer,
    /// Fills: the older one, so that they stop adding credit sooner.
    Older,
}

/// Fixed ring of events. When it is full, the two oldest are merged.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
struct EventLog {
    events: [QuotaEvent; ACTION_QUOTA_TRACKED_EVENTS],
    head: usize,
    len: usize,
}

impl EventLog {
    const fn new() -> Self {
        Self {
            events: [QuotaEvent {
                ts: TimestampNs(0),
                amount: 0,
            }; ACTION_QUOTA_TRACKED_EVENTS],
            head: 0,
            len: 0,
        }
    }

    const fn slot(&self, idx: usize) -> usize {
        (self.head + idx) % ACTION_QUOTA_TRACKED_EVENTS
    }

    fn iter(&self) -> impl Iterator<Item = &QuotaEvent> {
        (0..self.len).map(|idx| &self.events[self.slot(idx)])
    }

    /// Amounts never overflow here: the caller has checked the total that contains them.
    fn push(&mut self, ts: TimestampNs, amount: u128, merge: MergeTime) {
        if self.len > 0 {
            let last = self.slot(self.len - 1);
            if self.events[last].ts == ts {
                self.events[last].amount = self.events[last].amount.saturating_add(amount);
                return;
            }
        }
        if self.len == ACTION_QUOTA_TRACKED_EVENTS {
            let oldest = self.events[self.head];
            let second = self.slot(1);
            let target = &mut self.events[second];
            target.amount = target.amount.saturating_add(oldest.amount);
            target.ts = match merge {
                MergeTime::Newer => target.ts.max(oldest.ts),
                MergeTime::Older => target.ts.min(oldest.ts),
            };
            self.events[self.head] = QuotaEvent::default();
            self.head = second;
            self.len -= 1;
        }
        let slot = self.slot(self.len);
        self.events[slot] = QuotaEvent { ts, amount };
        self.len += 1;
    }

    /// Copy with only the events that satisfy `keep`, and the sum of their amounts.
    fn retained(&self, keep: impl Fn(TimestampNs) -> bool) -> Result<(Self, u128), RiskError> {
        let mut out = Self::new();
        let mut sum = 0_u128;
        for event in self.iter().filter(|e| keep(e.ts)) {
            out.events[out.len] = *event;
            out.len += 1;
            sum = sum
                .checked_add(event.amount)
                .ok_or(RiskError::ArithmeticOverflow)?;
        }
        Ok((out, sum))
    }
}

/// Cumulative action quota: an initial allowance plus a credit for traded volume, with extra room
/// for cancels and an optional reserve for orders that reduce risk.
///
/// * The quota is used when an action is sent. A rejection by the venue does not return it.
/// * The traded notional is kept whole and divided once, so many small fills earn the same credit
///   as one large fill.
/// * [`Self::resync`] replaces the local figures by those of the venue and adds the local actions
///   that the report may not include.
/// * A rejected or failed call changes nothing.
///
/// Memory is fixed and no call allocates. Until the first report, usage from before the process
/// started or from other sessions is unknown, so call [`Self::resync`] at startup.
///
/// ```
/// use risk_core::{
///     ActionQuota, ActionQuotaConfig, QuotaAction, QuotaActionClass, TimestampNs,
/// };
///
/// let mut quota = ActionQuota::new(
///     ActionQuotaConfig {
///         initial_allowance: 100,
///         credit_actions: 1,
///         credit_notional: 1_000,
///         cancel_extra: 50,
///         cancel_multiplier: 2,
///         reserve: 10,
///         report_lag_ns: 0,
///         recovery_interval_ns: None,
///     },
///     TimestampNs(0),
/// )?;
/// let orders = [QuotaAction { class: QuotaActionClass::Ordinary, weight: 90 }];
/// assert!(quota.try_consume(TimestampNs(1), &orders)?.is_approved());
/// assert_eq!(quota.remaining(QuotaActionClass::Ordinary), 0);
/// assert_eq!(quota.remaining(QuotaActionClass::RiskReducing), 10);
/// assert_eq!(quota.remaining(QuotaActionClass::Cancel), 60);
/// # Ok::<(), risk_core::RiskError>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "ActionQuotaState"))]
pub struct ActionQuota {
    config: ActionQuotaConfig,
    used: u64,
    limit_base: u64,
    notional: u128,
    limit: u64,
    cancel_ceiling: u64,
    last_ts: TimestampNs,
    last_action_ts: TimestampNs,
    last_report_ts: Option<TimestampNs>,
    sends: EventLog,
    fills: EventLog,
}

impl ActionQuota {
    /// Creates an unused quota. `initial_ts` also starts the first recovery interval.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] from [`ActionQuotaConfig::validate`], or
    /// [`RiskError::ArithmeticOverflow`] when the cancel ceiling does not fit in `u64`.
    pub fn new(config: ActionQuotaConfig, initial_ts: TimestampNs) -> Result<Self, RiskError> {
        config.validate()?;
        let (limit, cancel_ceiling) = config.ceilings(config.initial_allowance, 0)?;
        Ok(Self {
            config,
            used: 0,
            limit_base: config.initial_allowance,
            notional: 0,
            limit,
            cancel_ceiling,
            last_ts: initial_ts,
            last_action_ts: initial_ts,
            last_report_ts: None,
            sends: EventLog::new(),
            fills: EventLog::new(),
        })
    }

    /// Configuration of this quota.
    #[must_use]
    pub const fn config(&self) -> &ActionQuotaConfig {
        &self.config
    }

    /// Actions used so far.
    #[must_use]
    pub const fn used(&self) -> u64 {
        self.used
    }

    /// Current limit, without the extra room for cancels.
    #[must_use]
    pub const fn limit(&self) -> u64 {
        self.limit
    }

    /// Highest cumulative usage allowed after an action of `class`.
    #[must_use]
    pub const fn ceiling(&self, class: QuotaActionClass) -> u64 {
        match class {
            QuotaActionClass::Ordinary => self.limit.saturating_sub(self.config.reserve),
            QuotaActionClass::RiskReducing => self.limit,
            QuotaActionClass::Cancel => self.cancel_ceiling,
        }
    }

    /// Actions of `class` left. It does not count the recovery with time.
    #[must_use]
    pub const fn remaining(&self, class: QuotaActionClass) -> u64 {
        self.ceiling(class).saturating_sub(self.used)
    }

    /// Snapshot of usage, limit, and what is left for each class.
    #[must_use]
    pub fn status(&self) -> ActionQuotaStatus {
        ActionQuotaStatus {
            used: self.used,
            limit: self.limit,
            remaining_ordinary: self.remaining(QuotaActionClass::Ordinary),
            remaining_risk_reducing: self.remaining(QuotaActionClass::RiskReducing),
            remaining_cancel: self.remaining(QuotaActionClass::Cancel),
            recovery_at: self
                .config
                .recovery_interval_ns
                .map(|iv| TimestampNs(self.last_action_ts.0.saturating_add(iv))),
        }
    }

    /// Usage after `actions`, or `None` when the batch is not allowed.
    fn usage_after(
        &self,
        now: TimestampNs,
        actions: &[QuotaAction],
    ) -> Result<Option<u64>, RiskError> {
        if actions.is_empty() {
            return Err(RiskError::InvalidInput("action quota batch is empty"));
        }
        let mut total = self.used;
        let mut within = true;
        for action in actions {
            if action.weight == 0 {
                return Err(RiskError::InvalidInput(
                    "action quota weight must be positive",
                ));
            }
            total = total
                .checked_add(action.weight)
                .ok_or(RiskError::ArithmeticOverflow)?;
            within &= total <= self.ceiling(action.class);
        }
        if within || self.recovers(now, actions) {
            Ok(Some(total))
        } else {
            Ok(None)
        }
    }

    /// A single action above its ceiling, one per interval. Ordinary orders have no recovery when
    /// there is a reserve, so that they do not take the slot of an exit.
    fn recovers(&self, now: TimestampNs, actions: &[QuotaAction]) -> bool {
        let (Some(interval), [action]) = (self.config.recovery_interval_ns, actions) else {
            return false;
        };
        action.weight == 1
            && (action.class != QuotaActionClass::Ordinary || self.config.reserve == 0)
            && now.0.saturating_sub(self.last_action_ts.0) >= interval
    }

    /// Checks a batch without using quota. See [`Self::try_consume`].
    ///
    /// # Errors
    /// Same as [`Self::try_consume`].
    pub fn check(
        &self,
        now: TimestampNs,
        actions: &[QuotaAction],
    ) -> Result<RiskVerdict, RiskError> {
        Ok(match self.usage_after(now.max(self.last_ts), actions)? {
            Some(_) => RiskVerdict::Approved,
            None => RiskVerdict::Rejected(RejectReason::ActionQuotaExceeded),
        })
    }

    /// Uses quota for a batch that is about to be sent, or rejects the whole batch with
    /// [`RejectReason::ActionQuotaExceeded`].
    ///
    /// `actions` goes in the order in which the venue counts them: the usage accumulated up to each
    /// entry must fit the ceiling of its class. A batch of `n` orders is one entry of weight `n`.
    /// A timestamp before the last one is treated as the last one.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] for an empty batch or a zero weight, and
    /// [`RiskError::ArithmeticOverflow`] when the usage does not fit in `u64`.
    pub fn try_consume(
        &mut self,
        now: TimestampNs,
        actions: &[QuotaAction],
    ) -> Result<RiskVerdict, RiskError> {
        let now = now.max(self.last_ts);
        let Some(total) = self.usage_after(now, actions)? else {
            return Ok(RiskVerdict::Rejected(RejectReason::ActionQuotaExceeded));
        };
        self.sends
            .push(now, u128::from(total - self.used), MergeTime::Newer);
        self.used = total;
        self.last_ts = now;
        self.last_action_ts = now;
        Ok(RiskVerdict::Approved)
    }

    /// Adds the credit of a fill of `notional`. The host reports each fill once.
    ///
    /// Returns `false`, without adding credit, for a fill that is not later than the last report:
    /// the report already includes it.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] when `fill_ts` is later than `now`, and
    /// [`RiskError::ArithmeticOverflow`] when the notional or the limit overflows.
    pub fn record_fill(
        &mut self,
        now: TimestampNs,
        fill_ts: TimestampNs,
        notional: u128,
    ) -> Result<bool, RiskError> {
        let now = now.max(self.last_ts);
        if fill_ts > now {
            return Err(RiskError::InvalidInput(
                "action quota fill timestamp is in the future",
            ));
        }
        if self.last_report_ts.is_some_and(|last| fill_ts <= last) {
            return Ok(false);
        }
        let total = self
            .notional
            .checked_add(notional)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let (limit, cancel_ceiling) = self.config.ceilings(self.limit_base, total)?;
        self.fills.push(fill_ts, notional, MergeTime::Older);
        self.notional = total;
        self.limit = limit;
        self.cancel_ceiling = cancel_ceiling;
        self.last_ts = now;
        Ok(true)
    }

    /// Replaces the local usage and credit by those of the venue, whether higher or lower.
    ///
    /// Local actions sent at or after `report.timestamp - report_lag_ns` still count on top of the
    /// reported usage, and fills later than the report keep their credit. Returns `false`, without any
    /// change, for a report that is not later than the last one applied.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] when the report is later than `now`, and
    /// [`RiskError::ArithmeticOverflow`] when a resulting figure overflows.
    pub fn resync(
        &mut self,
        now: TimestampNs,
        report: &ActionQuotaReport,
    ) -> Result<bool, RiskError> {
        let now = now.max(self.last_ts);
        if report.timestamp > now {
            return Err(RiskError::InvalidInput(
                "action quota report timestamp is in the future",
            ));
        }
        if self
            .last_report_ts
            .is_some_and(|last| report.timestamp <= last)
        {
            return Ok(false);
        }
        let cutoff = report.timestamp.0.saturating_sub(self.config.report_lag_ns);
        let (sends, in_flight) = self.sends.retained(|ts| ts.0 >= cutoff)?;
        let (fills, later_notional) = self.fills.retained(|ts| ts > report.timestamp)?;
        let used = u64::try_from(in_flight)
            .ok()
            .and_then(|extra| report.used.checked_add(extra))
            .ok_or(RiskError::ArithmeticOverflow)?;
        let (limit_base, reported) = match report.credit {
            ReportedCredit::TradedNotional(total) => (self.config.initial_allowance, total),
            ReportedCredit::Limit(limit) => (limit, 0),
        };
        let notional = reported
            .checked_add(later_notional)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let (limit, cancel_ceiling) = self.config.ceilings(limit_base, notional)?;

        self.used = used;
        self.limit_base = limit_base;
        self.notional = notional;
        self.limit = limit;
        self.cancel_ceiling = cancel_ceiling;
        self.last_ts = now;
        self.last_report_ts = Some(report.timestamp);
        self.sends = sends;
        self.fills = fills;
        Ok(true)
    }
}

/// Serialized form of [`ActionQuota`], checked before it becomes a live quota.
#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
struct ActionQuotaState {
    config: ActionQuotaConfig,
    used: u64,
    limit_base: u64,
    notional: u128,
    limit: u64,
    cancel_ceiling: u64,
    last_ts: TimestampNs,
    last_action_ts: TimestampNs,
    last_report_ts: Option<TimestampNs>,
    sends: EventLog,
    fills: EventLog,
}

#[cfg(feature = "serde")]
impl TryFrom<ActionQuotaState> for ActionQuota {
    type Error = RiskError;

    fn try_from(s: ActionQuotaState) -> Result<Self, RiskError> {
        const INVALID: RiskError = RiskError::InvalidInput("inconsistent action quota state");
        s.config.validate()?;
        for log in [&s.sends, &s.fills] {
            if log.head >= ACTION_QUOTA_TRACKED_EVENTS || log.len > ACTION_QUOTA_TRACKED_EVENTS {
                return Err(INVALID);
            }
            if log.iter().any(|e| e.ts > s.last_ts) {
                return Err(INVALID);
            }
        }
        let (_, sent) = s.sends.retained(|_| true)?;
        let (_, filled) = s.fills.retained(|_| true)?;
        if sent > u128::from(s.used)
            || filled > s.notional
            || s.last_action_ts > s.last_ts
            || s.last_report_ts.is_some_and(|ts| ts > s.last_ts)
            || s.config.ceilings(s.limit_base, s.notional)? != (s.limit, s.cancel_ceiling)
        {
            return Err(INVALID);
        }
        Ok(Self {
            config: s.config,
            used: s.used,
            limit_base: s.limit_base,
            notional: s.notional,
            limit: s.limit,
            cancel_ceiling: s.cancel_ceiling,
            last_ts: s.last_ts,
            last_action_ts: s.last_action_ts,
            last_report_ts: s.last_report_ts,
            sends: s.sends,
            fills: s.fills,
        })
    }
}
