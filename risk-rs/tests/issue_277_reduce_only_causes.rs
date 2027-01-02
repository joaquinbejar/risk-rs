//! Issue #277: independent reduce-only causes per market and expiry of the market rules.

use std::collections::BTreeMap;

use proptest::prelude::*;
use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    FillSubsetSemantics, HierarchicalGate, InstrumentId, InstrumentKind, KillSwitchMode,
    LinearTierTable, NewOrderInput, OptionBuybackPolicy, OrderId, OrderShape, PositionEntry,
    PrivilegedOrigin, ReduceOnlyCause, ReduceOnlyCauses, RejectReason, RiskContext, RiskError,
    RiskVerdict, ScopeExposureView, ScopeKey, ScopeLimits, ScopeOrderLedger, Side, StrategyId,
    StrictCashDefaultPolicy, TimestampNs, UnderlyingId, VenueId, ZeroFeeModel,
};

#[derive(Default)]
struct Host {
    positions: BTreeMap<u64, i64>,
    cash: i128,
}

impl AccountExposureView for Host {
    fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(self.cash)
    }
    fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(1_000_000_000)
    }
    fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
        Ok(1_000_000_000)
    }
    fn position_lots(&self, account: AccountId, _: InstrumentId) -> Result<i64, RiskError> {
        self.positions
            .get(&account.0)
            .copied()
            .ok_or_else(|| RiskError::HostView("unknown account".to_string()))
    }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> {
        Ok(&[])
    }
}

impl ScopeExposureView for Host {
    fn scope_position_lots(&self, _: ScopeKey, _: InstrumentId) -> Result<i64, RiskError> {
        Ok(0)
    }
    fn scope_gross_notional(&self, _: ScopeKey) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn scope_net_notional(&self, _: ScopeKey) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn scope_equity_quanta(&self, _: ScopeKey) -> Result<Option<i128>, RiskError> {
        Ok(None)
    }
}

const MARKET: InstrumentId = InstrumentId(7);
/// Above the dense range, to cover the sparse tables.
const SPARSE_MARKET: InstrumentId = InstrumentId(1_000_007);
const HOST_CAUSES: [ReduceOnlyCause; 3] = [
    ReduceOnlyCause::SessionClosed,
    ReduceOnlyCause::VenueNotice,
    ReduceOnlyCause::HostDefined,
];

fn ctx(instrument: InstrumentId) -> RiskContext {
    RiskContext {
        venue: VenueId(1),
        account: AccountId(1),
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument,
    }
}

fn order(instrument: InstrumentId, side: Side, qty_lots: u64) -> NewOrderInput {
    NewOrderInput {
        instrument_id: instrument,
        kind: InstrumentKind::LinearFutureOrPerp,
        side,
        qty_lots,
        limit_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks: 100,
        index_price_ticks: 100,
        tick_size: 1,
        is_cancel: false,
        reduce_only: false,
        trigger: false,
    }
}

/// Evaluates directly and through a compiled rule, and checks that both agree.
fn evaluate(
    gate: &HierarchicalGate,
    order: &NewOrderInput,
    position: i128,
    resting_reducing: u64,
    now: u64,
) -> RiskVerdict {
    let ctx = ctx(order.instrument_id);
    let ledger = ScopeOrderLedger::new();
    let host = Host::default();
    let now = TimestampNs(now);
    let direct = gate.evaluate(
        &ctx,
        order,
        position,
        resting_reducing,
        &host,
        &ledger,
        None,
        now,
    );
    let rule = gate.compile_rule(&ctx);
    let compiled = gate.evaluate_compiled(
        &rule,
        &ctx,
        order,
        position,
        resting_reducing,
        &host,
        &ledger,
        None,
        now,
        false,
    );
    assert_eq!(direct, compiled);
    direct
}

fn admission_gate(config: AdmissionGateConfig) -> AdmissionGate {
    AdmissionGate::new(config, LinearTierTable::flat(1_000, 500, 1).unwrap())
        .unwrap()
        .0
}

fn reserve(
    gate: &mut AdmissionGate,
    host: &Host,
    order: &NewOrderInput,
    now: u64,
) -> Result<risk_rs::AdmissionHold, RejectReason> {
    gate.reserve(
        &ctx(order.instrument_id),
        order,
        host,
        host,
        &ZeroFeeModel,
        None,
        None,
        TimestampNs(now),
    )
}

const APPROVED: RiskVerdict = RiskVerdict::Approved;

fn rejected(cause: ReduceOnlyCause) -> RiskVerdict {
    RiskVerdict::Rejected(cause.reject_reason())
}

#[test]
fn clearing_one_of_two_causes_keeps_reduce_only() {
    for market in [MARKET, SPARSE_MARKET] {
        let mut gate = HierarchicalGate::new();
        let buy = order(market, Side::Buy, 5);
        assert!(
            gate.set_reduce_only_cause(market, ReduceOnlyCause::SessionClosed)
                .unwrap()
        );
        assert!(
            gate.set_reduce_only_cause(market, ReduceOnlyCause::VenueNotice)
                .unwrap()
        );
        assert_eq!(
            evaluate(&gate, &buy, 10, 0, 0),
            rejected(ReduceOnlyCause::SessionClosed)
        );

        assert!(
            gate.clear_reduce_only_cause(market, ReduceOnlyCause::SessionClosed)
                .unwrap()
        );
        assert_eq!(
            evaluate(&gate, &buy, 10, 0, 0),
            rejected(ReduceOnlyCause::VenueNotice)
        );

        assert!(
            gate.clear_reduce_only_cause(market, ReduceOnlyCause::VenueNotice)
                .unwrap()
        );
        assert_eq!(evaluate(&gate, &buy, 10, 0, 0), APPROVED);
        assert_eq!(gate, HierarchicalGate::new());
    }
}

#[test]
fn a_cause_only_affects_its_market() {
    let mut gate = HierarchicalGate::new();
    gate.set_reduce_only_cause(MARKET, ReduceOnlyCause::VenueNotice)
        .unwrap();
    assert_eq!(
        evaluate(&gate, &order(SPARSE_MARKET, Side::Buy, 5), 0, 0, 0),
        APPROVED
    );
}

#[test]
fn rules_expire_exactly_at_the_limit_without_a_host_call() {
    let mut gate = HierarchicalGate::new();
    assert!(gate.set_market_rules_expiry(MARKET, Some(TimestampNs(1_000))));
    let buy = order(MARKET, Side::Buy, 5);
    let host = Host::default();
    let ledger = ScopeOrderLedger::new();

    // One rule compiled before the expiry serves both calls.
    let rule = gate.compile_rule(&ctx(MARKET));
    let at = |now| {
        gate.evaluate_compiled(
            &rule,
            &ctx(MARKET),
            &buy,
            0,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(now),
            false,
        )
    };
    assert_eq!(at(999), APPROVED);
    assert_eq!(at(1_000), rejected(ReduceOnlyCause::RulesExpired));
    assert_eq!(evaluate(&gate, &buy, 0, 0, 999), APPROVED);
    assert_eq!(
        evaluate(&gate, &buy, 0, 0, 1_000),
        rejected(ReduceOnlyCause::RulesExpired)
    );

    // New rules with a later expiry, or without one, open the market again.
    assert!(gate.set_market_rules_expiry(MARKET, Some(TimestampNs(1_001))));
    assert_eq!(evaluate(&gate, &buy, 0, 0, 1_000), APPROVED);
    assert!(gate.set_market_rules_expiry(MARKET, None));
    assert_eq!(evaluate(&gate, &buy, 0, 0, u64::MAX), APPROVED);
}

#[test]
fn reduce_and_close_pass_and_flip_counts_as_an_increase() {
    for cause in ReduceOnlyCause::ALL {
        let mut gate = HierarchicalGate::new();
        if cause == ReduceOnlyCause::RulesExpired {
            gate.set_market_rules_expiry(MARKET, Some(TimestampNs(0)));
        } else {
            gate.set_reduce_only_cause(MARKET, cause).unwrap();
        }
        for (side, position) in [(Side::Sell, 10), (Side::Buy, -10)] {
            let check =
                |qty, resting| evaluate(&gate, &order(MARKET, side, qty), position, resting, 0);
            assert_eq!(check(4, 0), APPROVED, "reduce");
            assert_eq!(check(10, 0), APPROVED, "close");
            assert_eq!(check(11, 0), rejected(cause), "flip");
            assert_eq!(check(5, 6), rejected(cause), "flip with resting orders");
        }
        assert_eq!(
            evaluate(&gate, &order(MARKET, Side::Buy, 1), 10, 0, 0),
            rejected(cause)
        );
        assert_eq!(
            evaluate(&gate, &order(MARKET, Side::Buy, 1), 0, 0, 0),
            rejected(cause)
        );
        let cancel = NewOrderInput {
            is_cancel: true,
            ..order(MARKET, Side::Buy, 1)
        };
        assert_eq!(evaluate(&gate, &cancel, 0, 0, 0), APPROVED);
    }
}

#[test]
fn halted_wins_over_causes_and_kill_switch_keeps_its_own_reason() {
    let mut gate = HierarchicalGate::new();
    gate.set_reduce_only_cause(MARKET, ReduceOnlyCause::SessionClosed)
        .unwrap();
    let set_mode = |gate: &mut HierarchicalGate, scope, kill_switch| {
        gate.set_scope_limits(
            scope,
            ScopeLimits {
                kill_switch,
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    };
    let sell = order(MARKET, Side::Sell, 5);
    let buy = order(MARKET, Side::Buy, 5);

    for scope in [ScopeKey::Global, ScopeKey::Instrument(MARKET)] {
        set_mode(&mut gate, scope, KillSwitchMode::Halted);
        for o in [&sell, &buy] {
            assert_eq!(
                evaluate(&gate, o, 10, 0, 0),
                RiskVerdict::Rejected(RejectReason::KillSwitchHalted)
            );
        }
        set_mode(&mut gate, scope, KillSwitchMode::ReduceOnly);
        assert_eq!(evaluate(&gate, &sell, 10, 0, 0), APPROVED);
        assert_eq!(
            evaluate(&gate, &buy, 10, 0, 0),
            RiskVerdict::Rejected(RejectReason::ReduceOnlyRequired)
        );
        // Writing the limits of a scope never clears a cause.
        set_mode(&mut gate, scope, KillSwitchMode::Active);
        assert_eq!(
            evaluate(&gate, &buy, 10, 0, 0),
            rejected(ReduceOnlyCause::SessionClosed)
        );
    }
}

#[test]
fn the_reason_follows_the_documented_order_and_the_query_returns_all() {
    let buy = order(MARKET, Side::Buy, 5);
    for bits in 1..16_u8 {
        let want = ReduceOnlyCauses::from_bits(bits).unwrap();
        // Insertion order must not matter.
        for reverse in [false, true] {
            let mut gate = HierarchicalGate::new();
            let mut causes: Vec<_> = want.iter().collect();
            if reverse {
                causes.reverse();
            }
            for cause in causes {
                if cause == ReduceOnlyCause::RulesExpired {
                    gate.set_market_rules_expiry(MARKET, Some(TimestampNs(5)));
                } else {
                    gate.set_reduce_only_cause(MARKET, cause).unwrap();
                }
            }
            assert_eq!(gate.reduce_only_causes(MARKET, TimestampNs(5)), want);
            assert_eq!(
                evaluate(&gate, &buy, 0, 0, 5),
                rejected(want.first().unwrap())
            );
        }
    }
    assert_eq!(ReduceOnlyCauses::from_bits(16), None);
    assert_eq!(ReduceOnlyCauses::EMPTY.first(), None);
}

#[test]
fn changes_report_whether_they_did_something_and_keep_the_epoch_otherwise() {
    let mut gate = HierarchicalGate::new();
    let cause = ReduceOnlyCause::HostDefined;
    let start = gate.config_epoch();
    assert!(!gate.clear_reduce_only_cause(MARKET, cause).unwrap());
    assert!(!gate.set_market_rules_expiry(MARKET, None));
    for result in [
        gate.set_reduce_only_cause(MARKET, ReduceOnlyCause::RulesExpired),
        gate.clear_reduce_only_cause(MARKET, ReduceOnlyCause::RulesExpired),
    ] {
        assert!(matches!(result, Err(RiskError::InvalidInput(_))));
    }
    assert_eq!(gate.config_epoch(), start);

    assert!(gate.set_reduce_only_cause(MARKET, cause).unwrap());
    let changed = gate.config_epoch();
    assert_ne!(changed, start);
    assert!(!gate.set_reduce_only_cause(MARKET, cause).unwrap());
    assert_eq!(gate.config_epoch(), changed);

    let clone = gate.clone();
    assert_eq!(clone, gate);
    assert_ne!(clone, HierarchicalGate::new());
    assert_eq!(
        clone.reduce_only_causes(MARKET, TimestampNs(0)),
        ReduceOnlyCauses::EMPTY.with(cause)
    );
}

#[test]
fn a_rule_compiled_before_a_cause_is_refreshed() {
    let mut gate = HierarchicalGate::new();
    let stale = gate.compile_rule(&ctx(MARKET));
    gate.set_reduce_only_cause(MARKET, ReduceOnlyCause::VenueNotice)
        .unwrap();
    let verdict = gate.evaluate_compiled(
        &stale,
        &ctx(MARKET),
        &order(MARKET, Side::Buy, 1),
        0,
        0,
        &Host::default(),
        &ScopeOrderLedger::new(),
        None,
        TimestampNs(0),
        false,
    );
    assert_eq!(verdict, rejected(ReduceOnlyCause::VenueNotice));
}

#[test]
fn admission_applies_causes_and_expiry_through_its_rule_cache() {
    let mut gate = admission_gate(AdmissionGateConfig::default());
    let host = Host {
        positions: BTreeMap::from([(1, 10)]),
        cash: 1_000_000,
    };
    // Only an expiry is configured, so the cached rule must not be treated as empty.
    gate.hierarchy_mut()
        .set_market_rules_expiry(MARKET, Some(TimestampNs(1_000)));
    let buy = order(MARKET, Side::Buy, 3);
    let hold = reserve(&mut gate, &host, &buy, 999).unwrap();
    gate.commit(hold, OrderId(1));

    let before = gate.account_reserved(AccountId(1));
    let messages = gate.scope_orders().otr_stats(ScopeKey::Global);
    assert_eq!(
        reserve(&mut gate, &host, &buy, 1_000).unwrap_err(),
        RejectReason::ReduceOnlyRulesExpired
    );
    // A resize that adds exposure is refused too, and nothing changes.
    let shape = |qty_lots| OrderShape {
        side: Side::Buy,
        qty_lots,
        limit_price_ticks: 100,
        reduce_only: false,
        trigger: false,
    };
    let resized = gate.resize(
        &ctx(MARKET),
        OrderId(1),
        &shape(3),
        &shape(4),
        &host,
        &host,
        &ZeroFeeModel,
        None,
        None,
        TimestampNs(1_000),
    );
    assert_eq!(resized.unwrap_err(), RejectReason::ReduceOnlyRulesExpired);
    assert_eq!(gate.account_reserved(AccountId(1)), before);
    assert_eq!(gate.scope_orders().otr_stats(ScopeKey::Global), messages);
    assert_eq!(gate.scope_orders().open_orders(ScopeKey::Global), 1);

    // Resting and pending reductions count against the position.
    let first = reserve(&mut gate, &host, &order(MARKET, Side::Sell, 6), 1_000).unwrap();
    assert_eq!(
        reserve(&mut gate, &host, &order(MARKET, Side::Sell, 5), 1_000).unwrap_err(),
        RejectReason::ReduceOnlyRulesExpired
    );
    let second = reserve(&mut gate, &host, &order(MARKET, Side::Sell, 4), 1_000).unwrap();
    gate.commit(first, OrderId(2));
    gate.rollback(second);

    gate.hierarchy_mut().set_market_rules_expiry(MARKET, None);
    let hold = reserve(&mut gate, &host, &buy, 1_000).unwrap();
    gate.rollback(hold);
}

#[test]
fn admission_applies_a_cause_when_nothing_else_is_configured() {
    for cause in HOST_CAUSES {
        let mut gate = admission_gate(AdmissionGateConfig::default());
        let host = Host {
            positions: BTreeMap::from([(1, 10)]),
            cash: 1_000_000,
        };
        let buy = order(MARKET, Side::Buy, 3);
        // Fill the rule cache with an empty rule before the cause exists.
        let hold = reserve(&mut gate, &host, &buy, 0).unwrap();
        gate.rollback(hold);

        gate.hierarchy_mut()
            .set_reduce_only_cause(MARKET, cause)
            .unwrap();
        // The second call reads the cached rule.
        for _ in 0..2 {
            assert_eq!(
                reserve(&mut gate, &host, &buy, 0).unwrap_err(),
                cause.reject_reason()
            );
        }
        let hold = reserve(&mut gate, &host, &order(MARKET, Side::Sell, 10), 0).unwrap();
        gate.rollback(hold);
    }
}

#[test]
fn privileged_orders_are_not_stopped_by_a_cause() {
    let (mut gate, cap) = AdmissionGate::new(
        AdmissionGateConfig {
            enable_privileged_cap: true,
            ..AdmissionGateConfig::default()
        },
        LinearTierTable::flat(1_000, 500, 1).unwrap(),
    )
    .unwrap();
    gate.hierarchy_mut()
        .set_reduce_only_cause(MARKET, ReduceOnlyCause::VenueNotice)
        .unwrap();
    let host = Host {
        positions: BTreeMap::from([(1, 0)]),
        cash: 1_000_000,
    };
    let hold = gate
        .evaluate_privileged(
            &cap.unwrap(),
            PrivilegedOrigin::AdminIntervention,
            &ctx(MARKET),
            &order(MARKET, Side::Buy, 1),
            &host,
            &ZeroFeeModel,
        )
        .unwrap();
    gate.rollback(hold);
}

#[test]
fn a_cause_enables_the_reduce_only_cash_exemption_of_option_buybacks() {
    let mut gate = admission_gate(AdmissionGateConfig {
        option_buyback_policy: OptionBuybackPolicy::StrictCash(
            StrictCashDefaultPolicy::AllowInReduceOnly,
        ),
        fill_subset_semantics: FillSubsetSemantics::WorstCaseFillSubset,
        ..AdmissionGateConfig::default()
    });
    let host = Host {
        positions: BTreeMap::from([(1, -10)]),
        cash: 0,
    };
    let buyback = NewOrderInput {
        kind: InstrumentKind::Option,
        ..order(MARKET, Side::Buy, 2)
    };
    assert_eq!(
        reserve(&mut gate, &host, &buyback, 0).unwrap_err(),
        RejectReason::InsufficientCash
    );
    gate.hierarchy_mut()
        .set_reduce_only_cause(MARKET, ReduceOnlyCause::SessionClosed)
        .unwrap();
    let hold = reserve(&mut gate, &host, &buyback, 0).unwrap();
    gate.rollback(hold);
}

#[derive(Debug, Clone)]
enum Op {
    Set(usize),
    Clear(usize),
    Expiry(Option<u64>),
    Mode(KillSwitchMode),
    Evaluate {
        buy: bool,
        qty: u64,
        position: i64,
        resting: u64,
        now: u64,
    },
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0..3_usize).prop_map(Op::Set),
        (0..3_usize).prop_map(Op::Clear),
        prop::option::of(0..20_u64).prop_map(Op::Expiry),
        prop_oneof![
            4 => Just(KillSwitchMode::Active),
            1 => Just(KillSwitchMode::ReduceOnly),
            1 => Just(KillSwitchMode::Halted),
        ]
        .prop_map(Op::Mode),
        (any::<bool>(), 1..8_u64, -8..8_i64, 0..4_u64, 0..20_u64).prop_map(
            |(buy, qty, position, resting, now)| Op::Evaluate {
                buy,
                qty,
                position,
                resting,
                now,
            }
        ),
    ]
}

proptest! {
    /// The gate and the admission path agree with a plain model over random sequences.
    #[test]
    fn random_sequences_match_a_model(ops in prop::collection::vec(op(), 1..60)) {
        let mut gate = HierarchicalGate::new();
        let mut admission = admission_gate(AdmissionGateConfig::default());
        let mut active = [false; 3];
        let mut expiry: Option<u64> = None;
        let mut mode = KillSwitchMode::Active;
        for op in ops {
            match op {
                Op::Set(i) => {
                    let changed = gate.set_reduce_only_cause(MARKET, HOST_CAUSES[i]).unwrap();
                    prop_assert_eq!(changed, !active[i]);
                    admission.hierarchy_mut().set_reduce_only_cause(MARKET, HOST_CAUSES[i]).unwrap();
                    active[i] = true;
                }
                Op::Clear(i) => {
                    let changed = gate.clear_reduce_only_cause(MARKET, HOST_CAUSES[i]).unwrap();
                    prop_assert_eq!(changed, active[i]);
                    admission.hierarchy_mut().clear_reduce_only_cause(MARKET, HOST_CAUSES[i]).unwrap();
                    active[i] = false;
                }
                Op::Expiry(at) => {
                    gate.set_market_rules_expiry(MARKET, at.map(TimestampNs));
                    admission.hierarchy_mut().set_market_rules_expiry(MARKET, at.map(TimestampNs));
                    expiry = at;
                }
                Op::Mode(kill_switch) => {
                    let limits = ScopeLimits { kill_switch, ..ScopeLimits::default() };
                    gate.set_scope_limits(ScopeKey::Global, limits).unwrap();
                    admission.hierarchy_mut().set_scope_limits(ScopeKey::Global, limits).unwrap();
                    mode = kill_switch;
                }
                Op::Evaluate { buy, qty, position, resting, now } => {
                    let against = if buy { position < 0 } else { position > 0 };
                    let reduces = |resting: u64| against && qty + resting <= position.unsigned_abs();
                    let expected = |resting: u64| {
                        if mode == KillSwitchMode::Halted {
                            return Some(RejectReason::KillSwitchHalted);
                        }
                        if reduces(resting) {
                            return None;
                        }
                        if mode == KillSwitchMode::ReduceOnly {
                            return Some(RejectReason::ReduceOnlyRequired);
                        }
                        if active[0] {
                            Some(RejectReason::ReduceOnlySessionClosed)
                        } else if active[1] {
                            Some(RejectReason::ReduceOnlyVenueNotice)
                        } else if expiry.is_some_and(|at| now >= at) {
                            Some(RejectReason::ReduceOnlyRulesExpired)
                        } else if active[2] {
                            Some(RejectReason::ReduceOnlyHostDefined)
                        } else {
                            None
                        }
                    };
                    let side = if buy { Side::Buy } else { Side::Sell };
                    let o = order(MARKET, side, qty);
                    let want = expected(resting).map_or(APPROVED, RiskVerdict::Rejected);
                    prop_assert_eq!(evaluate(&gate, &o, i128::from(position), resting, now), want);

                    let host = Host { positions: BTreeMap::from([(1, position)]), cash: 1_000_000 };
                    match reserve(&mut admission, &host, &o, now) {
                        Ok(hold) => {
                            admission.rollback(hold);
                            prop_assert_eq!(expected(0), None);
                        }
                        Err(reason) => prop_assert_eq!(expected(0), Some(reason)),
                    }
                }
            }
        }
    }
}
