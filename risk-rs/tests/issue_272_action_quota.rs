//! Issue #272: action quota that grows with traded volume, with extra room for cancels.

use proptest::prelude::*;
use risk_rs::{
    ACTION_QUOTA_TRACKED_EVENTS, ActionQuota, ActionQuotaConfig, ActionQuotaReport, QuotaAction,
    QuotaActionClass, RejectReason, ReportedCredit, RiskError, RiskVerdict, TimestampNs,
};

use QuotaActionClass::{Cancel, Ordinary, RiskReducing};

const REJECTED: RiskVerdict = RiskVerdict::Rejected(RejectReason::ActionQuotaExceeded);

/// Initial limit 1_000, one action per 10 of notional, cancels up to `min(limit + 300, 2 * limit)`.
fn config() -> ActionQuotaConfig {
    ActionQuotaConfig {
        initial_allowance: 1_000,
        credit_actions: 1,
        credit_notional: 10,
        cancel_extra: 300,
        cancel_multiplier: 2,
        reserve: 0,
        report_lag_ns: 0,
        recovery_interval_ns: None,
    }
}

fn quota(config: ActionQuotaConfig) -> ActionQuota {
    ActionQuota::new(config, TimestampNs(0)).unwrap()
}

fn act(class: QuotaActionClass, weight: u64) -> QuotaAction {
    QuotaAction { class, weight }
}

fn send(q: &mut ActionQuota, now: u64, class: QuotaActionClass, weight: u64) -> RiskVerdict {
    q.try_consume(TimestampNs(now), &[act(class, weight)])
        .unwrap()
}

fn report(timestamp: u64, used: u64, credit: ReportedCredit) -> ActionQuotaReport {
    ActionQuotaReport {
        timestamp: TimestampNs(timestamp),
        used,
        credit,
    }
}

fn notional(total: u128) -> ReportedCredit {
    ReportedCredit::TradedNotional(total)
}

#[test]
fn orders_and_cancels_stop_at_their_exact_limit() {
    let mut q = quota(config());
    assert_eq!(send(&mut q, 1, Ordinary, 999), RiskVerdict::Approved);
    assert_eq!(send(&mut q, 2, Ordinary, 1), RiskVerdict::Approved);
    assert_eq!(q.remaining(Ordinary), 0);
    assert_eq!(send(&mut q, 3, Ordinary, 1), REJECTED);
    assert_eq!(send(&mut q, 3, RiskReducing, 1), REJECTED);

    assert_eq!(q.remaining(Cancel), 300);
    assert_eq!(send(&mut q, 4, Cancel, 299), RiskVerdict::Approved);
    assert_eq!(send(&mut q, 5, Cancel, 1), RiskVerdict::Approved);
    assert_eq!(send(&mut q, 6, Cancel, 1), REJECTED);
    assert_eq!(q.used(), 1_300);
}

#[test]
fn cancel_ceiling_takes_the_smaller_term() {
    let small = quota(ActionQuotaConfig {
        initial_allowance: 100,
        ..config()
    });
    assert_eq!(small.ceiling(Cancel), 200);
    assert_eq!(quota(config()).ceiling(Cancel), 1_300);
    let equal = quota(ActionQuotaConfig {
        initial_allowance: 300,
        ..config()
    });
    assert_eq!(equal.ceiling(Cancel), 600);
}

#[test]
fn batch_that_crosses_the_limit_is_rejected_whole() {
    let mut q = quota(config());
    assert_eq!(send(&mut q, 1, Ordinary, 995), RiskVerdict::Approved);
    let before = q.clone();
    assert_eq!(send(&mut q, 2, Ordinary, 6), REJECTED);
    assert_eq!(q, before, "a rejected batch must change nothing");
    assert_eq!(send(&mut q, 2, Ordinary, 5), RiskVerdict::Approved);

    assert_eq!(send(&mut q, 3, Cancel, 301), REJECTED);
    assert_eq!(send(&mut q, 3, Cancel, 300), RiskVerdict::Approved);
}

#[test]
fn reserve_stops_new_orders_while_cancels_and_reductions_continue() {
    let mut q = quota(ActionQuotaConfig {
        reserve: 50,
        ..config()
    });
    assert_eq!(send(&mut q, 1, Ordinary, 950), RiskVerdict::Approved);
    assert_eq!(send(&mut q, 2, Ordinary, 1), REJECTED);
    let s = q.status();
    assert_eq!(
        (
            s.remaining_ordinary,
            s.remaining_risk_reducing,
            s.remaining_cancel
        ),
        (0, 50, 350)
    );
    assert_eq!(send(&mut q, 3, RiskReducing, 50), RiskVerdict::Approved);
    assert_eq!(send(&mut q, 4, RiskReducing, 1), REJECTED);
    assert_eq!(send(&mut q, 5, Cancel, 300), RiskVerdict::Approved);
    assert_eq!(send(&mut q, 6, Cancel, 1), REJECTED);
}

#[test]
fn reserve_above_the_limit_leaves_nothing_for_ordinary_orders() {
    let mut q = quota(ActionQuotaConfig {
        reserve: 5_000,
        ..config()
    });
    assert_eq!(q.remaining(Ordinary), 0);
    assert_eq!(send(&mut q, 1, Ordinary, 1), REJECTED);
    assert_eq!(send(&mut q, 1, RiskReducing, 1), RiskVerdict::Approved);
}

#[test]
fn mixed_batches_at_each_ceiling() {
    // Ceilings: ordinary 950, risk reducing 1_000, cancels 1_300.
    let base = quota(ActionQuotaConfig {
        reserve: 50,
        ..config()
    });
    let run = |batch: &[QuotaAction]| {
        let mut q = base.clone();
        let checked = q.check(TimestampNs(1), batch).unwrap();
        let verdict = q.try_consume(TimestampNs(1), batch).unwrap();
        assert_eq!(checked, verdict);
        if !verdict.is_approved() {
            assert_eq!(q, base);
        }
        verdict.is_approved()
    };
    assert!(run(&[
        act(Ordinary, 950),
        act(RiskReducing, 50),
        act(Cancel, 300)
    ]));
    assert!(!run(&[
        act(Ordinary, 951),
        act(RiskReducing, 1),
        act(Cancel, 1)
    ]));
    assert!(!run(&[
        act(Ordinary, 950),
        act(RiskReducing, 51),
        act(Cancel, 1)
    ]));
    assert!(!run(&[
        act(Ordinary, 950),
        act(RiskReducing, 50),
        act(Cancel, 301)
    ]));
    // The order of the batch is the order in which the venue counts.
    assert!(!run(&[act(Cancel, 1), act(Ordinary, 950)]));
    assert!(run(&[act(Cancel, 1), act(Ordinary, 949)]));
}

#[test]
fn invalid_batches_and_configurations_are_errors() {
    let mut q = quota(config());
    let before = q.clone();
    assert!(matches!(
        q.try_consume(TimestampNs(1), &[]),
        Err(RiskError::InvalidInput(_))
    ));
    assert!(matches!(
        q.try_consume(TimestampNs(1), &[act(Cancel, 1), act(Cancel, 0)]),
        Err(RiskError::InvalidInput(_))
    ));
    assert_eq!(
        q.try_consume(TimestampNs(1), &[act(Cancel, u64::MAX), act(Cancel, 1)]),
        Err(RiskError::ArithmeticOverflow)
    );
    assert_eq!(q, before);

    for bad in [
        ActionQuotaConfig {
            credit_notional: 0,
            ..config()
        },
        ActionQuotaConfig {
            cancel_multiplier: 0,
            ..config()
        },
        ActionQuotaConfig {
            recovery_interval_ns: Some(0),
            ..config()
        },
    ] {
        assert!(matches!(
            ActionQuota::new(bad, TimestampNs(0)),
            Err(RiskError::InvalidConfig(_))
        ));
    }
    assert_eq!(
        ActionQuota::new(
            ActionQuotaConfig {
                initial_allowance: u64::MAX,
                ..config()
            },
            TimestampNs(0)
        ),
        Err(RiskError::ArithmeticOverflow)
    );
}

#[test]
fn credit_keeps_fractions_and_overflow_changes_nothing() {
    let mut q = quota(config());
    for i in 1..=9 {
        assert!(q.record_fill(TimestampNs(i), TimestampNs(i), 1).unwrap());
        assert_eq!(q.limit(), 1_000);
    }
    assert!(q.record_fill(TimestampNs(10), TimestampNs(10), 1).unwrap());
    assert_eq!(q.limit(), 1_001);

    let before = q.clone();
    for huge in [u128::MAX, u128::MAX - 10, u128::from(u64::MAX) * 10] {
        assert_eq!(
            q.record_fill(TimestampNs(11), TimestampNs(11), huge),
            Err(RiskError::ArithmeticOverflow)
        );
    }
    assert!(matches!(
        q.record_fill(TimestampNs(11), TimestampNs(12), 1),
        Err(RiskError::InvalidInput(_))
    ));
    assert_eq!(q, before);
}

#[test]
fn resync_accepts_usage_above_and_below_the_local_one() {
    let mut q = quota(config());
    send(&mut q, 10, Ordinary, 100);
    // Another session used the same address.
    assert!(
        q.resync(TimestampNs(20), &report(15, 700, notional(50)))
            .unwrap()
    );
    assert_eq!((q.used(), q.limit()), (700, 1_005));
    // The venue did not count some of the local actions.
    assert!(
        q.resync(TimestampNs(30), &report(25, 40, notional(50)))
            .unwrap()
    );
    assert_eq!((q.used(), q.limit()), (40, 1_005));
}

#[test]
fn old_duplicate_and_overlapping_reports_with_actions_in_flight() {
    let mut q = quota(ActionQuotaConfig {
        report_lag_ns: 10,
        ..config()
    });
    send(&mut q, 100, Ordinary, 1);
    send(&mut q, 189, Ordinary, 2);
    send(&mut q, 190, Ordinary, 4);
    send(&mut q, 205, Cancel, 8);
    // Actions from 190 on may not be in the report.
    assert!(
        q.resync(TimestampNs(210), &report(200, 3, notional(0)))
            .unwrap()
    );
    assert_eq!(q.used(), 3 + 4 + 8);

    let applied = q.clone();
    for stale in [report(200, 900, notional(9)), report(199, 0, notional(99))] {
        assert!(!q.resync(TimestampNs(220), &stale).unwrap());
        assert_eq!(q, applied);
    }

    // The next report overlaps: it includes the action of 190, and that of 205 is still in doubt.
    assert!(
        q.resync(TimestampNs(220), &report(212, 7, notional(0)))
            .unwrap()
    );
    assert_eq!(q.used(), 7 + 8);
    assert!(
        q.resync(TimestampNs(300), &report(300, 15, notional(0)))
            .unwrap()
    );
    assert_eq!(q.used(), 15);

    let before = q.clone();
    assert!(matches!(
        q.resync(TimestampNs(310), &report(311, 0, notional(0))),
        Err(RiskError::InvalidInput(_))
    ));
    assert_eq!(
        q.resync(TimestampNs(310), &report(310, 0, notional(u128::MAX))),
        Err(RiskError::ArithmeticOverflow)
    );
    assert_eq!(q, before, "a failed report must change nothing");
}

#[test]
fn fills_count_once_around_a_report() {
    let mut q = quota(config());
    q.record_fill(TimestampNs(90), TimestampNs(90), 100)
        .unwrap();
    q.record_fill(TimestampNs(105), TimestampNs(105), 15)
        .unwrap();
    assert!(
        q.resync(TimestampNs(110), &report(100, 0, notional(105)))
            .unwrap()
    );
    // 105 from the report and 15 from the fill after it.
    assert_eq!(q.limit(), 1_012);
    // A fill known late that the report already includes.
    assert!(
        !q.record_fill(TimestampNs(111), TimestampNs(100), 1_000)
            .unwrap()
    );
    assert_eq!(q.limit(), 1_012);
}

#[test]
fn report_with_a_limit_replaces_the_computed_one() {
    let mut q = quota(config());
    q.record_fill(TimestampNs(5), TimestampNs(5), 1_000)
        .unwrap();
    assert!(
        q.resync(
            TimestampNs(10),
            &report(10, 20, ReportedCredit::Limit(5_000))
        )
        .unwrap()
    );
    assert_eq!((q.used(), q.limit()), (20, 5_000));
    assert_eq!(q.ceiling(Cancel), 5_300);
    q.record_fill(TimestampNs(11), TimestampNs(11), 25).unwrap();
    assert_eq!(q.limit(), 5_002);
    // Back to a limit computed from the traded notional.
    q.resync(TimestampNs(20), &report(20, 20, notional(40)))
        .unwrap();
    assert_eq!(q.limit(), 1_004);
}

#[test]
fn many_actions_before_a_report_are_not_counted_again() {
    let mut q = quota(ActionQuotaConfig {
        initial_allowance: 100_000,
        ..config()
    });
    for i in 1..=10_000 {
        assert!(send(&mut q, i, Ordinary, 1).is_approved());
    }
    // The last 5 actions are newer than the report.
    q.resync(TimestampNs(10_000), &report(9_996, 9_995, notional(0)))
        .unwrap();
    assert_eq!(q.used(), 9_995 + 5);
}

#[test]
fn recovery_allows_one_action_per_interval() {
    let mut q = quota(ActionQuotaConfig {
        recovery_interval_ns: Some(100),
        ..config()
    });
    assert!(send(&mut q, 1_000, Ordinary, 1_000).is_approved());
    assert_eq!(q.status().recovery_at, Some(TimestampNs(1_100)));
    assert_eq!(send(&mut q, 1_099, Ordinary, 1), REJECTED);
    assert_eq!(send(&mut q, 1_100, Ordinary, 2), REJECTED);
    assert!(send(&mut q, 1_100, Ordinary, 1).is_approved());
    assert_eq!(send(&mut q, 1_199, Ordinary, 1), REJECTED);
    assert!(send(&mut q, 1_200, RiskReducing, 1).is_approved());
    assert_eq!(q.used(), 1_002);

    // With a reserve, the slot is kept for exits.
    let mut q = quota(ActionQuotaConfig {
        recovery_interval_ns: Some(100),
        reserve: 10,
        ..config()
    });
    assert!(send(&mut q, 1, RiskReducing, 1_000).is_approved());
    assert_eq!(send(&mut q, 500, Ordinary, 1), REJECTED);
    assert!(send(&mut q, 500, RiskReducing, 1).is_approved());
}

#[test]
fn backward_timestamps_do_not_open_the_recovery() {
    let mut q = quota(ActionQuotaConfig {
        recovery_interval_ns: Some(100),
        ..config()
    });
    assert!(send(&mut q, 1_000, Ordinary, 1_000).is_approved());
    assert_eq!(send(&mut q, 5, Ordinary, 1), REJECTED);
    assert!(send(&mut q, 1_100, Ordinary, 1).is_approved());
    assert!(send(&mut q, 7, Cancel, 1).is_approved());
    assert_eq!(q.status().recovery_at, Some(TimestampNs(1_200)));
}

#[derive(Debug, Clone)]
enum Op {
    Send(QuotaActionClass, u64),
    Fill(u64, u128),
    Report(u64, u64, u128),
}

fn op() -> impl Strategy<Value = Op> {
    let class = prop_oneof![Just(Ordinary), Just(RiskReducing), Just(Cancel)];
    prop_oneof![
        4 => (class, 1_u64..20).prop_map(|(c, w)| Op::Send(c, w)),
        3 => (0_u64..30, 0_u128..200).prop_map(|(age, n)| Op::Fill(age, n)),
        1 => (0_u64..30, 0_u64..1_500, 0_u128..5_000).prop_map(|(a, u, v)| Op::Report(a, u, v)),
    ]
}

/// Unbounded reference: every send and every fill is remembered.
#[derive(Default)]
struct Model {
    sends: Vec<(u64, u64)>,
    fills: Vec<(u64, u128)>,
    used: u64,
    notional: u128,
    last_report: Option<u64>,
}

impl Model {
    fn used(&self) -> u64 {
        self.used + self.sends.iter().map(|s| s.1).sum::<u64>()
    }
    fn limit(&self) -> u64 {
        let total = self.notional + self.fills.iter().map(|f| f.1).sum::<u128>();
        1_000 + u64::try_from(total / 10).unwrap()
    }
}

fn run(ops: &[(u64, Op)], lag: u64) -> (ActionQuota, Model, Vec<RiskVerdict>) {
    let mut q = quota(ActionQuotaConfig {
        report_lag_ns: lag,
        reserve: 20,
        ..config()
    });
    let mut m = Model::default();
    let mut verdicts = Vec::new();
    let mut now = 100_u64;
    for (dt, op) in ops {
        now += dt;
        match *op {
            Op::Send(class, weight) => {
                let fits = q.used() + weight <= q.ceiling(class);
                let verdict = send(&mut q, now, class, weight);
                assert_eq!(verdict.is_approved(), fits);
                if fits {
                    m.sends.push((now, weight));
                }
                verdicts.push(verdict);
            }
            Op::Fill(age, n) => {
                let ts = now - age;
                let counted = q.record_fill(TimestampNs(now), TimestampNs(ts), n).unwrap();
                assert_eq!(counted, m.last_report.is_none_or(|last| ts > last));
                if counted {
                    m.fills.push((ts, n));
                }
            }
            Op::Report(age, used, total) => {
                let ts = now - age;
                let applied = q
                    .resync(TimestampNs(now), &report(ts, used, notional(total)))
                    .unwrap();
                assert_eq!(applied, m.last_report.is_none_or(|last| ts > last));
                if applied {
                    m.sends.retain(|s| s.0 >= ts.saturating_sub(lag));
                    m.fills.retain(|f| f.0 > ts);
                    (m.used, m.notional, m.last_report) = (used, total, Some(ts));
                }
            }
        }
    }
    (q, m, verdicts)
}

proptest! {
    #[test]
    fn small_fills_earn_the_same_as_one_large(
        parts in prop::collection::vec(0_u128..1_000_000, 1..200),
        actions in 0_u64..50,
        per in 1_u128..10_000,
    ) {
        let cfg = ActionQuotaConfig { credit_actions: actions, credit_notional: per, ..config() };
        let (mut many, mut one) = (quota(cfg), quota(cfg));
        for (i, part) in parts.iter().enumerate() {
            let ts = TimestampNs(i as u64 + 1);
            many.record_fill(ts, ts, *part).unwrap();
        }
        let total: u128 = parts.iter().sum();
        one.record_fill(TimestampNs(1), TimestampNs(1), total).unwrap();
        let expected = 1_000 + u64::try_from(total * u128::from(actions) / per).unwrap();
        prop_assert_eq!(many.limit(), expected);
        prop_assert_eq!(one.limit(), expected);
        prop_assert_eq!(many.ceiling(Cancel), one.ceiling(Cancel));
    }

    /// While the events fit in the fixed memory, the result is that of an unbounded record.
    #[test]
    fn matches_the_unbounded_record_within_the_tracked_events(
        ops in prop::collection::vec((0_u64..20, op()), 1..ACTION_QUOTA_TRACKED_EVENTS),
        lag in 0_u64..40,
    ) {
        let (q, m, _) = run(&ops, lag);
        prop_assert_eq!(q.used(), m.used());
        prop_assert_eq!(q.limit(), m.limit());
    }

    /// Beyond it, the error is always on the side of less quota.
    #[test]
    fn merged_events_never_give_more_quota(
        ops in prop::collection::vec((0_u64..3, op()), 1..400),
        lag in 0_u64..200,
    ) {
        let (q, m, _) = run(&ops, lag);
        prop_assert!(q.used() >= m.used());
        prop_assert!(q.limit() <= m.limit());
    }

    #[test]
    fn replay_gives_the_same_verdicts_and_state(
        ops in prop::collection::vec((0_u64..20, op()), 1..150),
        lag in 0_u64..40,
    ) {
        let (a, _, va) = run(&ops, lag);
        let (b, _, vb) = run(&ops, lag);
        prop_assert_eq!(a, b);
        prop_assert_eq!(va, vb);
    }
}

#[cfg(feature = "serde")]
mod serde_state {
    use super::*;

    #[test]
    fn a_restored_quota_continues_like_the_original() {
        let mut q = quota(ActionQuotaConfig {
            reserve: 20,
            recovery_interval_ns: Some(1_000),
            ..config()
        });
        for i in 1..=50 {
            send(&mut q, i * 10, Ordinary, 3);
            q.record_fill(TimestampNs(i * 10), TimestampNs(i * 10), 7)
                .unwrap();
        }
        q.resync(TimestampNs(500), &report(455, 130, notional(333)))
            .unwrap();
        let text = serde_json::to_string(&q).unwrap();
        let mut restored: ActionQuota = serde_json::from_str(&text).unwrap();
        assert_eq!(restored, q);
        for copy in [&mut q, &mut restored] {
            send(copy, 510, Cancel, 4);
            copy.resync(TimestampNs(520), &report(505, 150, notional(350)))
                .unwrap();
        }
        assert_eq!(restored, q);
    }

    #[test]
    fn an_inconsistent_state_is_refused() {
        let mut q = quota(config());
        send(&mut q, 10, Ordinary, 5);
        let good = serde_json::to_value(&q).unwrap();
        for (field, value) in [
            ("used", 4),
            ("limit", 2_000),
            ("cancel_ceiling", 9_999),
            ("last_ts", 9),
            ("last_report_ts", 11),
        ] {
            let mut bad = good.clone();
            bad[field] = value.into();
            assert!(
                serde_json::from_value::<ActionQuota>(bad).is_err(),
                "{field} should be refused"
            );
        }
        for (field, value) in [("head", 32), ("len", 33)] {
            let mut bad = good.clone();
            bad["sends"][field] = value.into();
            assert!(serde_json::from_value::<ActionQuota>(bad).is_err());
        }
        let mut bad = good.clone();
        bad["config"]["credit_notional"] = 0.into();
        assert!(serde_json::from_value::<ActionQuota>(bad).is_err());
        assert!(serde_json::from_value::<ActionQuota>(good).is_ok());
    }
}
