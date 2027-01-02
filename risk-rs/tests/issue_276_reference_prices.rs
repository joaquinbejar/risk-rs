//! Issue #276: separate price bands against oracle and mark, each with its own maximum age.

use proptest::prelude::*;
use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    HierarchicalGate, InstrumentId, InstrumentKind, LinearTierTable, NewOrderInput, OrderId,
    OrderShape, PositionEntry, PriceBand, ReferencePriceLimits, ReferenceQuote, RejectReason,
    RiskContext, RiskError, RiskVerdict, ScopeExposureView, ScopeKey, ScopeLimits,
    ScopeOrderLedger, Side, StrategyId, TimedPrice, TimestampNs, UnderlyingId, VenueId,
    ZeroFeeModel, check_price_band_and_freshness, check_reference_prices,
};

const NOW: TimestampNs = TimestampNs(1_000);

struct Host;

impl AccountExposureView for Host {
    fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(1_000_000)
    }
    fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(1_000_000)
    }
    fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn position_lots(&self, _: AccountId, _: InstrumentId) -> Result<i64, RiskError> {
        Ok(0)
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
        Ok(Some(1_000_000))
    }
}

fn ctx() -> RiskContext {
    RiskContext {
        venue: VenueId(1),
        account: AccountId(1),
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument: InstrumentId(1),
    }
}

fn order(side: Side, limit: u128) -> NewOrderInput {
    NewOrderInput {
        instrument_id: InstrumentId(1),
        kind: InstrumentKind::LinearFutureOrPerp,
        side,
        qty_lots: 1,
        limit_price_ticks: limit,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks: 10_000,
        index_price_ticks: 10_000,
        tick_size: 1,
        is_cancel: false,
        reduce_only: false,
        trigger: false,
    }
}

fn at(price_ticks: u128, ts: u64) -> Option<TimedPrice> {
    Some(TimedPrice {
        price_ticks,
        timestamp: TimestampNs(ts),
    })
}

fn quote(oracle: Option<TimedPrice>, mark: Option<TimedPrice>) -> ReferenceQuote {
    ReferenceQuote {
        index_ticks: 10_000,
        mark_ticks: Some(10_000),
        timestamp: NOW,
        oracle_price: oracle,
        mark_price: mark,
        ..ReferenceQuote::default()
    }
}

fn check(
    side: Side,
    limit: u128,
    q: &ReferenceQuote,
    limits: &ReferencePriceLimits,
) -> Result<(), RejectReason> {
    check_reference_prices(side, limit, Some(q), NOW, limits, None)
}

fn all_limits() -> ReferencePriceLimits {
    ReferencePriceLimits {
        oracle_band: PriceBand::two_sided(500),
        mark_band: PriceBand::two_sided(300),
        mark_oracle_band_bps: Some(400),
        max_oracle_age_ns: Some(100),
        max_mark_age_ns: Some(10),
    }
}

fn gate_with(scopes: &[(ScopeKey, ScopeLimits)]) -> HierarchicalGate {
    let mut gate = HierarchicalGate::new();
    for (scope, limits) in scopes {
        gate.set_scope_limits(*scope, *limits).unwrap();
    }
    gate
}

fn evaluate(
    gate: &HierarchicalGate,
    ord: &NewOrderInput,
    q: Option<&ReferenceQuote>,
) -> RiskVerdict {
    let ledger = ScopeOrderLedger::new();
    let direct = gate.evaluate(&ctx(), ord, 0, 0, &Host, &ledger, q, NOW);
    let rule = gate.compile_rule(&ctx());
    let compiled = gate.evaluate_compiled(&rule, &ctx(), ord, 0, 0, &Host, &ledger, q, NOW, false);
    assert_eq!(direct, compiled, "compiled and direct evaluation disagree");
    direct
}

#[test]
fn stale_oracle_is_rejected_behind_a_fresh_mark() {
    let limits = ReferencePriceLimits {
        oracle_band: PriceBand::one_sided(500),
        max_oracle_age_ns: Some(100),
        ..ReferencePriceLimits::default()
    };
    let gate = gate_with(&[(
        ScopeKey::Global,
        ScopeLimits {
            price_band_bps: Some(500),
            reference_prices: limits,
            ..ScopeLimits::default()
        },
    )]);
    let fresh = quote(at(10_000, 900), at(10_000, 1_000));
    let stale = quote(at(10_000, 899), at(10_000, 1_000));
    let ord = order(Side::Buy, 10_000);
    assert!(evaluate(&gate, &ord, Some(&fresh)).is_approved());
    assert_eq!(
        evaluate(&gate, &ord, Some(&stale)),
        RiskVerdict::Rejected(RejectReason::StaleOraclePrice)
    );
}

#[test]
fn general_age_limit_also_bounds_each_source() {
    let limits = ReferencePriceLimits {
        oracle_band: PriceBand::one_sided(500),
        max_mark_age_ns: Some(50),
        ..ReferencePriceLimits::default()
    };
    let run = |oracle_ts, mark_ts| {
        check_reference_prices(
            Side::Buy,
            10_000,
            Some(&quote(at(10_000, oracle_ts), at(10_000, mark_ts))),
            NOW,
            &limits,
            Some(20),
        )
    };
    assert_eq!(run(980, 980), Ok(()));
    assert_eq!(run(979, 980), Err(RejectReason::StaleOraclePrice));
    assert_eq!(run(980, 979), Err(RejectReason::StaleMarkPrice));
}

#[test]
fn order_bands_are_exact_on_both_sides() {
    let band = PriceBand {
        adverse_bps: Some(500),
        passive_bps: Some(1_000),
    };
    let on_oracle = ReferencePriceLimits {
        oracle_band: band,
        ..ReferencePriceLimits::default()
    };
    let on_mark = ReferencePriceLimits {
        mark_band: band,
        ..ReferencePriceLimits::default()
    };
    // The price that is not used is far away, so a mix of both sources would fail.
    let cases = [
        (
            on_oracle,
            quote(at(10_000, 1_000), at(50_000, 1_000)),
            RejectReason::OracleBandExceeded,
        ),
        (
            on_mark,
            quote(at(50_000, 1_000), at(10_000, 1_000)),
            RejectReason::MarkBandExceeded,
        ),
    ];
    for (limits, q, reason) in cases {
        for (side, low, high) in [(Side::Buy, 9_000, 10_500), (Side::Sell, 9_500, 11_000)] {
            assert_eq!(check(side, low, &q, &limits), Ok(()));
            assert_eq!(check(side, high, &q, &limits), Ok(()));
            assert_eq!(check(side, low - 1, &q, &limits), Err(reason));
            assert_eq!(check(side, high + 1, &q, &limits), Err(reason));
        }
    }
}

#[test]
fn one_sided_band_leaves_the_passive_side_open() {
    let limits = ReferencePriceLimits {
        oracle_band: PriceBand::one_sided(500),
        ..ReferencePriceLimits::default()
    };
    let q = quote(at(10_000, 1_000), None);
    assert_eq!(check(Side::Buy, 1, &q, &limits), Ok(()));
    assert_eq!(check(Side::Sell, 1_000_000, &q, &limits), Ok(()));
    assert!(check(Side::Buy, 10_501, &q, &limits).is_err());
    assert!(check(Side::Sell, 9_499, &q, &limits).is_err());
}

#[test]
fn mark_against_oracle_is_measured_on_the_oracle() {
    let limits = ReferencePriceLimits {
        mark_oracle_band_bps: Some(400),
        ..ReferencePriceLimits::default()
    };
    let run = |mark| {
        let q = quote(at(10_000, 1_000), at(mark, 1_000));
        check(Side::Buy, 10_000, &q, &limits)
    };
    assert_eq!(run(10_400), Ok(()));
    assert_eq!(run(9_600), Ok(()));
    assert_eq!(run(10_401), Err(RejectReason::MarkOracleBandExceeded));
    assert_eq!(run(9_599), Err(RejectReason::MarkOracleBandExceeded));
}

#[test]
fn ages_are_exact_for_each_source() {
    let limits = all_limits();
    let run = |oracle_ts, mark_ts| {
        let q = quote(at(10_000, oracle_ts), at(10_000, mark_ts));
        check(Side::Buy, 10_000, &q, &limits)
    };
    assert_eq!(run(900, 990), Ok(()));
    assert_eq!(run(1_000, 1_000), Ok(()));
    assert_eq!(run(899, 990), Err(RejectReason::StaleOraclePrice));
    assert_eq!(run(900, 989), Err(RejectReason::StaleMarkPrice));
    assert_eq!(run(1_001, 1_000), Err(RejectReason::LookAheadOraclePrice));
    assert_eq!(run(1_000, 1_001), Err(RejectReason::LookAheadMarkPrice));
}

#[test]
fn a_missing_price_fails_closed_and_shared_fields_do_not_replace_it() {
    let only_oracle = ReferencePriceLimits {
        oracle_band: PriceBand::one_sided(500),
        ..ReferencePriceLimits::default()
    };
    let only_mark = ReferencePriceLimits {
        mark_band: PriceBand::one_sided(500),
        ..ReferencePriceLimits::default()
    };
    let gap = ReferencePriceLimits {
        mark_oracle_band_bps: Some(500),
        ..ReferencePriceLimits::default()
    };
    let ok = at(10_000, 1_000);
    let zero = at(0, 1_000);
    let missing_oracle = Err(RejectReason::OraclePriceMissing);
    let missing_mark = Err(RejectReason::MarkPriceMissing);
    for (limits, oracle, mark, expected) in [
        (only_oracle, None, ok, missing_oracle),
        (only_oracle, zero, ok, missing_oracle),
        (only_oracle, ok, None, Ok(())),
        (only_mark, ok, None, missing_mark),
        (only_mark, ok, zero, missing_mark),
        (only_mark, None, ok, Ok(())),
        (gap, None, ok, missing_oracle),
        (gap, ok, None, missing_mark),
    ] {
        assert_eq!(
            check(Side::Buy, 10_000, &quote(oracle, mark), &limits),
            expected
        );
    }
    let gate = gate_with(&[(
        ScopeKey::Global,
        ScopeLimits {
            reference_prices: only_oracle,
            ..ScopeLimits::default()
        },
    )]);
    assert_eq!(
        evaluate(&gate, &order(Side::Buy, 10_000), None),
        RiskVerdict::Rejected(RejectReason::OraclePriceMissing)
    );
}

#[test]
fn scopes_take_the_stricter_value_of_each_side() {
    let limits = |band| ScopeLimits {
        reference_prices: ReferencePriceLimits {
            oracle_band: band,
            ..ReferencePriceLimits::default()
        },
        ..ScopeLimits::default()
    };
    let gate = gate_with(&[
        (ScopeKey::Global, limits(PriceBand::one_sided(300))),
        (
            ScopeKey::Instrument(InstrumentId(1)),
            limits(PriceBand::two_sided(800)),
        ),
    ]);
    assert_eq!(
        gate.compile_rule(&ctx())
            .scalar
            .reference_prices
            .oracle_band,
        PriceBand {
            adverse_bps: Some(300),
            passive_bps: Some(800),
        }
    );
    let q = quote(at(10_000, 1_000), None);
    for (limit, ok) in [
        (10_300, true),
        (10_301, false),
        (9_200, true),
        (9_199, false),
    ] {
        assert_eq!(
            evaluate(&gate, &order(Side::Buy, limit), Some(&q)).is_approved(),
            ok,
            "limit {limit}"
        );
    }
}

#[test]
fn several_failures_follow_the_documented_order() {
    let limits = all_limits();
    // Every step fails at once. Repairing the reported one shows the next.
    let far = 20_000;
    let steps = [
        (None, None, RejectReason::OraclePriceMissing),
        (at(10_000, 2_000), None, RejectReason::MarkPriceMissing),
        (
            at(10_000, 2_000),
            at(12_000, 2_000),
            RejectReason::LookAheadOraclePrice,
        ),
        (
            at(10_000, 1),
            at(12_000, 2_000),
            RejectReason::LookAheadMarkPrice,
        ),
        (at(10_000, 1), at(12_000, 1), RejectReason::StaleOraclePrice),
        (
            at(10_000, 1_000),
            at(12_000, 1),
            RejectReason::StaleMarkPrice,
        ),
        (
            at(10_000, 1_000),
            at(12_000, 1_000),
            RejectReason::MarkOracleBandExceeded,
        ),
        (
            at(10_000, 1_000),
            at(10_000, 1_000),
            RejectReason::OracleBandExceeded,
        ),
        (
            at(19_500, 1_000),
            at(19_000, 1_000),
            RejectReason::MarkBandExceeded,
        ),
    ];
    for (oracle, mark, reason) in steps {
        assert_eq!(
            check(Side::Buy, far, &quote(oracle, mark), &limits),
            Err(reason)
        );
    }
}

#[test]
fn bands_of_ten_thousand_bps_are_invalid() {
    let base = ReferencePriceLimits::default();
    let bad = [
        ReferencePriceLimits {
            oracle_band: PriceBand::one_sided(10_000),
            ..base
        },
        ReferencePriceLimits {
            oracle_band: PriceBand {
                adverse_bps: None,
                passive_bps: Some(10_000),
            },
            ..base
        },
        ReferencePriceLimits {
            mark_band: PriceBand::two_sided(10_000),
            ..base
        },
        ReferencePriceLimits {
            mark_oracle_band_bps: Some(10_000),
            ..base
        },
    ];
    let q = quote(at(10_000, 1_000), at(10_000, 1_000));
    for limits in bad {
        assert!(matches!(
            HierarchicalGate::new().set_scope_limits(
                ScopeKey::Global,
                ScopeLimits {
                    reference_prices: limits,
                    ..ScopeLimits::default()
                }
            ),
            Err(RiskError::InvalidConfig(_))
        ));
        assert_eq!(
            check(Side::Buy, 10_000, &q, &limits),
            Err(RejectReason::InvalidState)
        );
    }
}

#[test]
fn overflow_fails_closed() {
    let limits = ReferencePriceLimits {
        oracle_band: PriceBand::two_sided(500),
        ..ReferencePriceLimits::default()
    };
    let q = quote(at(u128::MAX, 1_000), None);
    assert_eq!(
        check(Side::Buy, 10_000, &q, &limits),
        Err(RejectReason::ArithmeticOverflow)
    );
    assert_eq!(
        check(Side::Buy, u128::MAX, &quote(at(1, 1_000), None), &limits),
        Err(RejectReason::ArithmeticOverflow)
    );
}

#[test]
fn a_rejected_reserve_or_resize_leaves_no_trace() {
    let (mut gate, _) = AdmissionGate::new(
        AdmissionGateConfig::default(),
        LinearTierTable::flat(1_000, 500, 1).unwrap(),
    )
    .unwrap();
    gate.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Global,
            ScopeLimits {
                reference_prices: all_limits(),
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    let good = quote(at(10_000, 1_000), at(10_000, 1_000));
    let stale = quote(at(10_000, 1), at(10_000, 1_000));
    let ord = order(Side::Buy, 10_000);
    let reserve = |gate: &mut AdmissionGate, q: &ReferenceQuote| {
        gate.reserve(
            &ctx(),
            &ord,
            &Host,
            &Host,
            &ZeroFeeModel,
            None,
            Some(q),
            NOW,
        )
    };
    assert_eq!(
        reserve(&mut gate, &stale).unwrap_err(),
        RejectReason::StaleOraclePrice
    );
    assert_eq!(gate.account_reserved(AccountId(1)), (0, 0));
    assert_eq!(gate.scope_orders().open_orders(ScopeKey::Global), 0);

    let hold = reserve(&mut gate, &good).unwrap();
    gate.commit(hold, OrderId(1));
    let before = (
        gate.account_reserved(AccountId(1)),
        gate.order_booking_stats(OrderId(1)),
    );
    let shape = |qty_lots, limit_price_ticks| OrderShape {
        side: Side::Buy,
        qty_lots,
        limit_price_ticks,
        reduce_only: false,
        trigger: false,
    };
    let err = gate
        .resize(
            &ctx(),
            OrderId(1),
            &shape(1, 10_000),
            &shape(1, 9_699),
            &Host,
            &Host,
            &ZeroFeeModel,
            None,
            Some(&good),
            NOW,
        )
        .unwrap_err();
    assert_eq!(err, RejectReason::MarkBandExceeded);
    assert_eq!(
        before,
        (
            gate.account_reserved(AccountId(1)),
            gate.order_booking_stats(OrderId(1)),
        )
    );
}

fn side() -> impl Strategy<Value = Side> {
    prop_oneof![Just(Side::Buy), Just(Side::Sell)]
}

fn price() -> impl Strategy<Value = Option<TimedPrice>> {
    proptest::option::weighted(
        0.9,
        (0_u128..200, 980_u64..1_004).prop_map(|(p, ts)| TimedPrice {
            price_ticks: p,
            timestamp: TimestampNs(ts),
        }),
    )
}

fn band() -> impl Strategy<Value = PriceBand> {
    (
        proptest::option::of(0_u32..10_000),
        proptest::option::of(0_u32..10_000),
    )
        .prop_map(|(adverse_bps, passive_bps)| PriceBand {
            adverse_bps,
            passive_bps,
        })
}

fn limits() -> impl Strategy<Value = ReferencePriceLimits> {
    (
        band(),
        band(),
        proptest::option::of(0_u32..10_000),
        proptest::option::of(0_u64..20),
        proptest::option::of(0_u64..20),
    )
        .prop_map(
            |(oracle_band, mark_band, gap, oracle_age, mark_age)| ReferencePriceLimits {
                oracle_band,
                mark_band,
                mark_oracle_band_bps: gap,
                max_oracle_age_ns: oracle_age,
                max_mark_age_ns: mark_age,
            },
        )
}

/// Signed deviation of `price` from `reference` in the adverse direction, times 10_000.
fn adverse(side: Side, price: i128, reference: i128) -> i128 {
    match side {
        Side::Buy => (price - reference) * 10_000,
        Side::Sell => (reference - price) * 10_000,
    }
}

/// Direct reading of the rules, written in a different form from the implementation.
fn model(
    side: Side,
    limit: u128,
    q: &ReferenceQuote,
    l: &ReferencePriceLimits,
    general_age: Option<u64>,
) -> Result<(), RejectReason> {
    let gap = l.mark_oracle_band_bps.is_some();
    let band_set = |b: PriceBand| b.adverse_bps.is_some() || b.passive_bps.is_some();
    let need_oracle = band_set(l.oracle_band) || gap || l.max_oracle_age_ns.is_some();
    let need_mark = band_set(l.mark_band) || gap || l.max_mark_age_ns.is_some();
    if !need_oracle && !need_mark {
        return Ok(());
    }
    let int = |v: u128| i128::try_from(v).unwrap();
    let price_of = |p: Option<TimedPrice>| p.map_or(0, |v| int(v.price_ticks));
    let age_of =
        |p: Option<TimedPrice>| p.map_or(0, |v| i128::from(NOW.0) - i128::from(v.timestamp.0));
    let (o, m) = (price_of(q.oracle_price), price_of(q.mark_price));
    let (oa, ma) = (age_of(q.oracle_price), age_of(q.mark_price));
    let too_old = |age: i128, own: Option<u64>| {
        [own, general_age]
            .into_iter()
            .flatten()
            .any(|max| age > i128::from(max))
    };
    let outside = |reference: i128, b: PriceBand| {
        let dev = adverse(side, int(limit), reference);
        b.adverse_bps
            .is_some_and(|bps| dev > reference * i128::from(bps))
            || b.passive_bps
                .is_some_and(|bps| -dev > reference * i128::from(bps))
    };
    let failures = [
        (need_oracle && o == 0, RejectReason::OraclePriceMissing),
        (need_mark && m == 0, RejectReason::MarkPriceMissing),
        (oa < 0, RejectReason::LookAheadOraclePrice),
        (ma < 0, RejectReason::LookAheadMarkPrice),
        (
            need_oracle && too_old(oa, l.max_oracle_age_ns),
            RejectReason::StaleOraclePrice,
        ),
        (
            need_mark && too_old(ma, l.max_mark_age_ns),
            RejectReason::StaleMarkPrice,
        ),
        (
            l.mark_oracle_band_bps
                .is_some_and(|bps| (m - o).abs() * 10_000 > o * i128::from(bps)),
            RejectReason::MarkOracleBandExceeded,
        ),
        (outside(o, l.oracle_band), RejectReason::OracleBandExceeded),
        (outside(m, l.mark_band), RejectReason::MarkBandExceeded),
    ];
    failures
        .into_iter()
        .find(|(failed, _)| *failed)
        .map_or(Ok(()), |(_, reason)| Err(reason))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4_096))]

    #[test]
    fn prop_check_matches_the_model(
        side in side(),
        limit in 0_u128..250,
        oracle in price(),
        mark in price(),
        limits in limits(),
        general_age in proptest::option::of(0_u64..20),
    ) {
        let q = quote(oracle, mark);
        prop_assert_eq!(
            check_reference_prices(side, limit, Some(&q), NOW, &limits, general_age),
            model(side, limit, &q, &limits, general_age)
        );
    }

    #[test]
    fn prop_scopes_can_only_tighten(
        side in side(),
        limit in 1_u128..250,
        oracle in price(),
        mark in price(),
        parent in limits(),
        child in limits(),
    ) {
        let scoped = |reference_prices| ScopeLimits { reference_prices, ..ScopeLimits::default() };
        let gate = gate_with(&[
            (ScopeKey::Global, scoped(parent)),
            (ScopeKey::Instrument(InstrumentId(1)), scoped(child)),
        ]);
        let q = quote(oracle, mark);
        let verdict = evaluate(&gate, &order(side, limit), Some(&q));
        let both = check(side, limit, &q, &parent).is_ok() && check(side, limit, &q, &child).is_ok();
        prop_assert_eq!(verdict.is_approved(), both);
    }

    #[test]
    fn prop_current_configuration_ignores_the_new_prices(
        side in side(),
        limit in 1_u128..250,
        shared_mark in proptest::option::of(0_u128..200),
        ts in 980_u64..1_004,
        oracle in price(),
        mark in price(),
        price_band_bps in proptest::option::of(0_u32..10_000),
        max_md_age_ns in proptest::option::of(0_u64..20),
    ) {
        let gate = gate_with(&[(
            ScopeKey::Global,
            ScopeLimits { price_band_bps, max_md_age_ns, ..ScopeLimits::default() },
        )]);
        let q = ReferenceQuote {
            index_ticks: 100,
            mark_ticks: shared_mark,
            timestamp: TimestampNs(ts),
            oracle_price: oracle,
            mark_price: mark,
            ..ReferenceQuote::default()
        };
        let expected = if price_band_bps.is_none() && max_md_age_ns.is_none() {
            Ok(())
        } else {
            check_price_band_and_freshness(side, limit, &q, NOW, max_md_age_ns, price_band_bps)
        };
        let verdict = evaluate(&gate, &order(side, limit), Some(&q));
        prop_assert_eq!(verdict, expected.map_or_else(RiskVerdict::Rejected, |()| RiskVerdict::Approved));
    }
}

#[cfg(feature = "serde")]
mod old_data {
    use super::*;
    use serde::Deserialize;
    use serde::de::value::{Error, MapDeserializer};
    use serde::de::{Deserializer, IntoDeserializer, Visitor};
    use serde::forward_to_deserialize_any;

    /// Self-describing value, enough to write the data of an earlier version by hand.
    #[derive(Clone)]
    enum Value {
        None,
        Bool(bool),
        Num(u64),
        Variant(&'static str),
        Map(Vec<(&'static str, Value)>),
    }

    impl<'de> IntoDeserializer<'de, Error> for Value {
        type Deserializer = Self;
        fn into_deserializer(self) -> Self {
            self
        }
    }

    impl<'de> Deserializer<'de> for Value {
        type Error = Error;

        fn deserialize_any<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Error> {
            match self {
                Self::None => v.visit_none(),
                Self::Bool(b) => v.visit_bool(b),
                Self::Num(n) => v.visit_u64(n),
                Self::Variant(s) => v.visit_str(s),
                Self::Map(m) => v.visit_map(MapDeserializer::new(m.into_iter())),
            }
        }

        fn deserialize_option<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Error> {
            match self {
                Self::None => v.visit_none(),
                other => v.visit_some(other),
            }
        }

        fn deserialize_newtype_struct<V: Visitor<'de>>(
            self,
            _: &'static str,
            v: V,
        ) -> Result<V::Value, Error> {
            v.visit_newtype_struct(self)
        }

        fn deserialize_enum<V: Visitor<'de>>(
            self,
            name: &'static str,
            variants: &'static [&'static str],
            v: V,
        ) -> Result<V::Value, Error> {
            let Self::Variant(s) = self else {
                return Err(serde::de::Error::custom("expected a variant"));
            };
            let de: serde::de::value::StrDeserializer<'_, Error> = s.into_deserializer();
            de.deserialize_enum(name, variants, v)
        }

        forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes
            byte_buf unit unit_struct seq tuple tuple_struct map struct identifier ignored_any
        }
    }

    #[test]
    fn quotes_and_limits_of_earlier_versions_are_read() {
        let old_quote = Value::Map(vec![
            ("index_ticks", Value::Num(100)),
            ("mark_ticks", Value::Num(101)),
            ("best_bid_ticks", Value::None),
            ("best_ask_ticks", Value::None),
            ("timestamp", Value::Num(7)),
        ]);
        assert_eq!(
            ReferenceQuote::deserialize(old_quote).unwrap(),
            ReferenceQuote {
                index_ticks: 100,
                mark_ticks: Some(101),
                timestamp: TimestampNs(7),
                ..ReferenceQuote::default()
            }
        );

        let old_limits = Value::Map(vec![
            ("kill_switch", Value::Variant("Active")),
            ("max_order_qty", Value::None),
            ("max_order_notional", Value::None),
            ("price_band_bps", Value::Num(500)),
            ("max_md_age_ns", Value::None),
            ("aggregates", Value::Map(vec![])),
            ("otr", Value::None),
            ("restricted", Value::Bool(false)),
        ]);
        assert_eq!(
            ScopeLimits::deserialize(old_limits).unwrap(),
            ScopeLimits {
                price_band_bps: Some(500),
                ..ScopeLimits::default()
            }
        );
    }
}
