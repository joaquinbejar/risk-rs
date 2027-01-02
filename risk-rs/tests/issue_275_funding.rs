//! Issue #275: expected funding reserve and limits on the funding rate and the funding paid.

use std::collections::BTreeMap;

use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    AdmissionHold, FundingConfig, FundingData, FundingPaid, FundingPaidLimit, FundingPaidMode,
    FundingPayment, FundingRate, InstrumentId, InstrumentKind, IsolatedFill, IsolatedMargin,
    Leverage, LinearTierTable, MarginBucket, MarginMode, NewOrderInput, OrderId, OrderShape,
    PoolId, PositionEntry, ReferenceQuote, RejectReason, RiskContext, RiskError, ScopeExposureView,
    ScopeKey, Side, StrategyId, TimedPrice, TimestampNs, UnderlyingId, VenueId, ZeroFeeModel,
};

const ACCT: AccountId = AccountId(1);
const PERP: InstrumentId = InstrumentId(1);
const MARK: u128 = 1_000;
/// Different from the mark, to tell which one gives the notional.
const INDEX: u128 = 2_000;
const HOUR: u64 = 3_600_000_000_000;
const NOW: TimestampNs = TimestampNs(10 * HOUR);
/// Ten per cent of the mark.
const IM: i128 = 100;
/// Three payments of one per cent of the index.
const RESERVE: i128 = 60;

#[derive(Debug, Clone, Default)]
struct Host {
    collateral: i128,
    cross: Vec<PositionEntry>,
    isolated: BTreeMap<u64, IsolatedMargin>,
}

impl AccountExposureView for Host {
    fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(self.collateral)
    }
    fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(self.collateral)
    }
    fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn position_lots(&self, _: AccountId, i: InstrumentId) -> Result<i64, RiskError> {
        if let Some(m) = self.isolated.get(&i.0) {
            return Ok(m.position_lots());
        }
        Ok(self
            .cross
            .iter()
            .find(|p| p.instrument_id == i)
            .map_or(0, |p| p.position_lots))
    }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> {
        Ok(&self.cross)
    }
    fn isolated_margin(&self, _: AccountId, i: InstrumentId) -> Result<IsolatedMargin, RiskError> {
        self.isolated
            .get(&i.0)
            .copied()
            .ok_or(RiskError::InvalidInput("no isolated figures"))
    }
}

impl ScopeExposureView for Host {
    fn scope_position_lots(&self, _: ScopeKey, i: InstrumentId) -> Result<i64, RiskError> {
        self.position_lots(ACCT, i)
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

fn ctx(instrument: u64) -> RiskContext {
    RiskContext {
        venue: VenueId(1),
        account: ACCT,
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument: InstrumentId(instrument),
    }
}

fn order(instrument: u64, side: Side, qty: u64) -> NewOrderInput {
    NewOrderInput {
        instrument_id: InstrumentId(instrument),
        kind: InstrumentKind::LinearFutureOrPerp,
        side,
        qty_lots: qty,
        limit_price_ticks: MARK,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks: MARK,
        index_price_ticks: MARK,
        tick_size: 1,
        is_cancel: false,
        reduce_only: false,
        trigger: false,
    }
}

fn position(instrument: u64, lots: i64) -> PositionEntry {
    PositionEntry {
        instrument_id: InstrumentId(instrument),
        kind: InstrumentKind::LinearFutureOrPerp,
        position_lots: lots,
        basis_quanta: 0,
        mark_price_ticks: MARK,
        index_price_ticks: MARK,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
    }
}

fn rate(num: i64, den: u64) -> FundingRate {
    FundingRate::new(num, den).unwrap()
}

fn data(rate: FundingRate) -> FundingData {
    FundingData {
        rate,
        timestamp: NOW,
        next_payment: TimestampNs(11 * HOUR),
        index_price: TimedPrice {
            price_ticks: INDEX,
            timestamp: NOW,
        },
    }
}

fn reserve_config() -> FundingConfig {
    FundingConfig {
        reserve_payments: 3,
        payment_interval_ns: HOUR,
        max_rate_age_ns: 100,
        max_index_age_ns: 100,
        ..FundingConfig::default()
    }
}

fn paid_config(mode: FundingPaidMode, max_quanta: u128) -> FundingConfig {
    FundingConfig {
        max_paid: Some(FundingPaidLimit { mode, max_quanta }),
        ..FundingConfig::default()
    }
}

fn gate() -> AdmissionGate {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    AdmissionGate::new(AdmissionGateConfig::default(), tiers)
        .unwrap()
        .0
}

fn gate_with(config: FundingConfig, rate: FundingRate) -> AdmissionGate {
    let mut gate = gate();
    gate.set_funding(PERP, config, data(rate)).unwrap();
    gate
}

fn host(collateral: i128, lots: i64) -> Host {
    Host {
        collateral,
        cross: if lots == 0 {
            Vec::new()
        } else {
            vec![position(1, lots)]
        },
        ..Host::default()
    }
}

fn try_at(
    gate: &mut AdmissionGate,
    host: &Host,
    order: &NewOrderInput,
    quote: Option<&ReferenceQuote>,
    now: TimestampNs,
) -> Result<AdmissionHold, RejectReason> {
    let ctx = ctx(order.instrument_id.0);
    gate.reserve(&ctx, order, host, host, &ZeroFeeModel, None, quote, now)
}

/// Reserves and rolls back.
fn check_at(
    gate: &mut AdmissionGate,
    host: &Host,
    order: &NewOrderInput,
    now: TimestampNs,
) -> Result<(), RejectReason> {
    try_at(gate, host, order, None, now).map(|hold| gate.rollback(hold))
}

fn check(gate: &mut AdmissionGate, host: &Host, order: &NewOrderInput) -> Result<(), RejectReason> {
    try_at(gate, host, order, None, NOW).map(|hold| gate.rollback(hold))
}

/// Requires exactly `required`: one quantum less is not enough.
fn assert_requires(gate: &mut AdmissionGate, host: &Host, order: &NewOrderInput, required: i128) {
    let mut host = host.clone();
    host.collateral = required;
    assert_eq!(check(gate, &host, order), Ok(()));
    host.collateral = required - 1;
    assert_eq!(
        check(gate, &host, order),
        Err(RejectReason::InsufficientCollateral)
    );
}

fn trade(gate: &mut AdmissionGate, host: &mut Host, id: u64, side: Side, qty: u64) {
    let hold = try_at(gate, host, &order(1, side, qty), None, NOW).unwrap();
    gate.commit(hold, OrderId(id));
    let before = host.position_lots(ACCT, PERP).unwrap();
    let after = match side {
        Side::Buy => before + qty as i64,
        Side::Sell => before - qty as i64,
    };
    host.cross = if after == 0 {
        Vec::new()
    } else {
        vec![position(1, after)]
    };
    gate.on_fill(OrderId(id), qty, 0, 0);
    gate.release(OrderId(id));
}

fn payment(id: u64, lots: i64, amount: i128) -> FundingPayment {
    FundingPayment {
        id,
        timestamp: TimestampNs((10 + id) * HOUR),
        position_lots: lots,
        amount_quanta: amount,
    }
}

fn paid(paid: u128, received: u128, last: u64) -> FundingPaid {
    FundingPaid {
        paid_quanta: paid,
        received_quanta: received,
        last_payment_id: Some(last),
    }
}

#[test]
fn nothing_changes_without_configuration() {
    let mut plain = gate();
    assert_requires(&mut plain, &host(0, 10), &order(1, Side::Buy, 5), 15 * IM);
    assert_eq!(plain.funding().config(PERP), None);
    // Another instrument with funding does not change this one.
    let mut other = gate();
    other
        .set_funding(InstrumentId(9), reserve_config(), data(rate(1, 100)))
        .unwrap();
    assert_requires(&mut other, &host(0, 10), &order(1, Side::Buy, 5), 15 * IM);
}

#[test]
fn only_the_side_that_pays_has_a_reserve() {
    for (num, side, lots, per_lot) in [
        (1, Side::Buy, 10, IM + RESERVE),
        (1, Side::Sell, -10, IM),
        (-1, Side::Buy, 10, IM),
        (-1, Side::Sell, -10, IM + RESERVE),
        (0, Side::Buy, 10, IM),
    ] {
        let mut gate = gate_with(reserve_config(), rate(num, 100));
        assert_requires(&mut gate, &host(0, 0), &order(1, side, 5), 5 * per_lot);
        assert_requires(&mut gate, &host(0, lots), &order(1, side, 5), 15 * per_lot);
    }
}

#[test]
fn notional_comes_from_the_index_price() {
    let mut gate = gate_with(reserve_config(), rate(1, 100));
    assert_requires(
        &mut gate,
        &host(0, 0),
        &order(1, Side::Buy, 1),
        IM + RESERVE,
    );
    // A newer oracle price in the quote replaces it; an older one or one in the future does not.
    let quote = |price_ticks, timestamp| ReferenceQuote {
        oracle_price: Some(TimedPrice {
            price_ticks,
            timestamp: TimestampNs(timestamp),
        }),
        ..ReferenceQuote::default()
    };
    let later = TimestampNs(NOW.0 + 10);
    for (q, expected) in [
        (quote(9_000, NOW.0 - 1), 60),
        (quote(9_000, NOW.0 + 11), 60),
        (quote(3_000, NOW.0 + 5), 90),
    ] {
        let rich = host(1_000, 0);
        let hold = try_at(&mut gate, &rich, &order(1, Side::Buy, 1), Some(&q), later).unwrap();
        gate.rollback(hold);
        let mut exact = host(IM + expected, 0);
        let hold = try_at(&mut gate, &exact, &order(1, Side::Buy, 1), None, later).unwrap();
        gate.rollback(hold);
        exact.collateral -= 1;
        assert!(try_at(&mut gate, &exact, &order(1, Side::Buy, 1), None, later).is_err());
    }
}

#[test]
fn reserve_is_exact_and_rounds_up_once() {
    // 0.125 bps of 2_000 is 0.025 for each lot and payment.
    let mut gate = gate_with(reserve_config(), rate(1, 80_000));
    assert_requires(&mut gate, &host(0, 0), &order(1, Side::Buy, 1), IM + 1);
    assert_requires(
        &mut gate,
        &host(0, 0),
        &order(1, Side::Buy, 40),
        40 * IM + 3,
    );
    assert_requires(
        &mut gate,
        &host(0, 0),
        &order(1, Side::Buy, 41),
        41 * IM + 4,
    );
}

#[test]
fn stale_data_rejects_only_orders_that_add_exposure() {
    let rich = host(1_000_000, 10);
    let late = TimestampNs(NOW.0 + 101);
    let limit = FundingConfig {
        max_rate: Some(rate(1, 2)),
        max_rate_age_ns: 100,
        ..FundingConfig::default()
    };
    for (config, now, reason) in [
        (limit, late, RejectReason::StaleFundingRate),
        (reserve_config(), late, RejectReason::StaleFundingRate),
        (
            FundingConfig {
                max_rate_age_ns: HOUR,
                ..reserve_config()
            },
            late,
            RejectReason::StaleOraclePrice,
        ),
        (
            limit,
            TimestampNs(NOW.0 - 1),
            RejectReason::LookAheadFundingRate,
        ),
    ] {
        let mut gate = gate_with(config, rate(1, 100));
        for side in [Side::Buy, Side::Sell] {
            // A sale of 11 flips the position, so it also adds exposure.
            let qty = if side == Side::Buy { 1 } else { 11 };
            let result = try_at(&mut gate, &rich, &order(1, side, qty), None, now);
            assert_eq!(result.map(|_| ()), Err(reason));
        }
        let hold = try_at(&mut gate, &rich, &order(1, Side::Sell, 10), None, now).unwrap();
        gate.rollback(hold);
    }
    // The paid limit alone does not need a fresh rate.
    let mut gate = gate_with(paid_config(FundingPaidMode::Net, 5), rate(1, 100));
    assert_eq!(
        check_at(&mut gate, &rich, &order(1, Side::Buy, 1), late),
        Ok(())
    );
}

#[test]
fn old_data_of_another_position_of_the_bucket_fails_closed() {
    let mut gate = gate_with(reserve_config(), rate(1, 100));
    let late = TimestampNs(NOW.0 + 101);
    let rich = host(1_000_000, 10);
    assert_eq!(
        try_at(&mut gate, &rich, &order(2, Side::Buy, 1), None, late).map(|_| ()),
        Err(RejectReason::StaleFundingRate)
    );
    let flat = host(1_000_000, 0);
    assert_eq!(
        check_at(&mut gate, &flat, &order(2, Side::Buy, 1), late),
        Ok(())
    );
}

#[test]
fn rate_limit_blocks_the_side_that_pays() {
    let config = FundingConfig {
        max_rate: Some(rate(1, 200)),
        max_rate_age_ns: 100,
        ..FundingConfig::default()
    };
    let rich = host(1_000_000, 0);
    for (current, buy, sell) in [
        (rate(1, 201), true, true),
        (rate(1, 200), false, true),
        (rate(1, 100), false, true),
        (rate(-1, 200), true, false),
        (rate(-1, 201), true, true),
    ] {
        let mut gate = gate_with(config, current);
        for (side, passes) in [(Side::Buy, buy), (Side::Sell, sell)] {
            let expected = if passes {
                Ok(())
            } else {
                Err(RejectReason::FundingRateExceeded)
            };
            assert_eq!(check(&mut gate, &rich, &order(1, side, 1)), expected);
        }
    }
    // A short closes with a buy although buys pay too much, but it does not flip.
    let mut gate = gate_with(config, rate(1, 100));
    let short = host(1_000_000, -10);
    assert_eq!(check(&mut gate, &short, &order(1, Side::Buy, 10)), Ok(()));
    assert_eq!(
        check(&mut gate, &short, &order(1, Side::Buy, 11)),
        Err(RejectReason::FundingRateExceeded)
    );
}

#[test]
fn a_repeated_payment_counts_once() {
    let mut gate = gate_with(paid_config(FundingPaidMode::Net, 100), rate(1, 100));
    let mut record = |p| gate.record_funding_payment(ACCT, PERP, p);
    assert_eq!(record(payment(5, 10, 60)), Ok(true));
    assert_eq!(record(payment(5, 10, 60)), Ok(false));
    assert_eq!(record(payment(4, 10, 60)), Ok(false));
    // A new identifier with an old time contradicts itself.
    let odd = FundingPayment {
        timestamp: payment(5, 10, 0).timestamp,
        ..payment(6, 10, 60)
    };
    assert!(record(odd).is_err());
    assert!(record(payment(6, 0, 60)).is_err());
    assert_eq!(gate.funding().paid(ACCT, PERP), paid(60, 0, 5));
    assert!(
        gate.record_funding_payment(ACCT, InstrumentId(9), payment(1, 1, 1))
            .is_err()
    );
}

#[test]
fn paid_limit_leaves_only_reductions() {
    for (mode, reached) in [
        (FundingPaidMode::Net, false),
        (FundingPaidMode::Gross, true),
    ] {
        let mut gate = gate_with(paid_config(mode, 100), rate(1, 100));
        let long = host(1_000_000, 10);
        gate.record_funding_payment(ACCT, PERP, payment(1, 10, 99))
            .unwrap();
        assert_eq!(check(&mut gate, &long, &order(1, Side::Buy, 1)), Ok(()));
        gate.record_funding_payment(ACCT, PERP, payment(2, 10, -50))
            .unwrap();
        gate.record_funding_payment(ACCT, PERP, payment(3, 10, 1))
            .unwrap();
        assert_eq!(
            check(&mut gate, &long, &order(1, Side::Buy, 1)).is_err(),
            reached
        );
        gate.record_funding_payment(ACCT, PERP, payment(4, 10, 50))
            .unwrap();
        for (side, qty) in [(Side::Buy, 1), (Side::Sell, 11)] {
            assert_eq!(
                check(&mut gate, &long, &order(1, side, qty)),
                Err(RejectReason::FundingPaidExceeded)
            );
        }
        assert_eq!(check(&mut gate, &long, &order(1, Side::Sell, 10)), Ok(()));
        // Another account has its own counters.
        assert_eq!(
            gate.funding().paid(AccountId(2), PERP),
            FundingPaid::default()
        );
    }
}

#[test]
fn counters_follow_the_position() {
    let start = |lots| {
        let mut gate = gate_with(paid_config(FundingPaidMode::Net, 1_000), rate(1, 100));
        gate.record_funding_payment(ACCT, PERP, payment(1, lots, 70))
            .unwrap();
        (gate, host(1_000_000, lots))
    };
    for (lots, closing, opening) in [(10, Side::Sell, Side::Buy), (-10, Side::Buy, Side::Sell)] {
        let (mut gate, mut host) = start(lots);
        trade(&mut gate, &mut host, 1, closing, 4);
        assert_eq!(gate.funding().paid(ACCT, PERP), paid(70, 0, 1), "partial");
        trade(&mut gate, &mut host, 2, opening, 3);
        assert_eq!(gate.funding().paid(ACCT, PERP), paid(70, 0, 1), "increase");
        trade(&mut gate, &mut host, 3, closing, 9);
        assert_eq!(gate.funding().paid(ACCT, PERP), FundingPaid::default());

        let (mut gate, mut host) = start(lots);
        trade(&mut gate, &mut host, 1, closing, 11);
        assert_eq!(gate.funding().paid(ACCT, PERP), FundingPaid::default());
        // A late copy of the old payment does not count in the new position.
        assert_eq!(
            gate.record_funding_payment(ACCT, PERP, payment(1, lots, 70)),
            Ok(false)
        );
        // Identifiers can start again.
        let first = FundingPayment {
            id: 1,
            ..payment(2, -lots.signum(), 5)
        };
        assert_eq!(gate.record_funding_payment(ACCT, PERP, first), Ok(true));
        assert_eq!(gate.funding().paid(ACCT, PERP), paid(5, 0, 1));
    }
}

#[test]
fn counters_restart_when_the_gate_does_not_see_the_close() {
    let limit = paid_config(FundingPaidMode::Net, 50);
    let mut gate = gate_with(limit, rate(1, 100));
    gate.record_funding_payment(ACCT, PERP, payment(1, 10, 70))
        .unwrap();
    // The host closed the position in a liquidation: the counters no longer apply.
    let mut flat = host(1_000_000, 0);
    assert_eq!(check(&mut gate, &flat, &order(1, Side::Buy, 1)), Ok(()));
    trade(&mut gate, &mut flat, 1, Side::Buy, 1);
    assert_eq!(gate.funding().paid(ACCT, PERP), FundingPaid::default());
    // A payment of a position of the other side starts new counters.
    gate.record_funding_payment(ACCT, PERP, payment(2, 1, 70))
        .unwrap();
    gate.record_funding_payment(ACCT, PERP, payment(3, -1, 7))
        .unwrap();
    assert_eq!(gate.funding().paid(ACCT, PERP), paid(7, 0, 3));
    assert!(gate.restart_funding_counters(ACCT, PERP));
    assert_eq!(gate.funding().paid(ACCT, PERP), FundingPaid::default());
    assert!(!gate.restart_funding_counters(AccountId(2), PERP));
}

#[test]
fn a_payment_moves_from_the_reserve_to_the_balance() {
    let mut gate = gate_with(reserve_config(), rate(1, 100));
    let probe = order(1, Side::Buy, 1);
    // Each payment of 10 lots is 200. What the position needs plus what it paid is constant,
    // except for the lot of the probe, which also stops reserving the payment.
    for reported in 0..=4_i128 {
        if reported > 0 {
            gate.record_funding_payment(ACCT, PERP, payment(reported as u64, 10, 200))
                .unwrap();
        }
        let left = (3 - reported).max(0);
        assert_requires(&mut gate, &host(0, 10), &probe, 11 * IM + 11 * 20 * left);
        assert_eq!(
            gate.funding().terms(ACCT, PERP).unwrap().payments,
            left as u32
        );
    }
    // New terms with a later first payment: the payments already reported stay out.
    let rolled = |hour| FundingData {
        next_payment: TimestampNs(hour * HOUR),
        ..data(rate(1, 100))
    };
    for (hour, left) in [(13, 1), (14, 2), (15, 3)] {
        assert_eq!(gate.update_funding(PERP, rolled(hour)), Ok(true));
        assert_requires(&mut gate, &host(0, 10), &probe, 11 * IM + 11 * 20 * left);
    }
    // The flip restarts the counters but not what is already in the balance.
    gate.update_funding(PERP, rolled(13)).unwrap();
    let mut book = host(1_000_000, 10);
    trade(&mut gate, &mut book, 1, Side::Sell, 20);
    assert_eq!(gate.funding().terms(ACCT, PERP).unwrap().payments, 1);
}

fn isolated(balance: i128, lots: i64, pool: i128) -> (AdmissionGate, Host) {
    let mut gate = gate_with(reserve_config(), rate(1, 100));
    let mut host = Host {
        collateral: pool,
        ..Host::default()
    };
    host.isolated.insert(1, IsolatedMargin::default());
    gate.set_margin_mode(ACCT, PERP, MarginMode::Isolated, &host)
        .unwrap();
    host.isolated.insert(
        1,
        IsolatedMargin {
            collateral_quanta: balance,
            position: (lots != 0).then_some(position(1, lots)),
        },
    );
    (gate, host)
}

#[test]
fn an_isolated_position_charges_its_own_margin() {
    let needed = 10 * (IM + RESERVE);
    // The position needs its reserve in its own balance, whatever the pool has.
    let (mut gate, host) = isolated(needed - 1, 10, 1_000_000);
    assert_eq!(
        check(&mut gate, &host, &order(1, Side::Buy, 1)),
        Err(RejectReason::IsolatedMarginInsufficient)
    );
    // The pool backs only what the order opens.
    let (mut gate, mut host) = isolated(needed, 10, 0);
    assert_requires(&mut gate, &host, &order(1, Side::Buy, 1), IM + RESERVE);
    // And an order of another instrument does not pay for the isolated position.
    assert_requires(&mut gate, &host, &order(2, Side::Buy, 1), IM);

    let margin = |gate: &mut AdmissionGate, host: &Host, bucket| {
        gate.bucket_margin(ACCT, bucket, host, &ZeroFeeModel, None)
            .unwrap()
    };
    let own = margin(&mut gate, &host, MarginBucket::Isolated(PERP));
    assert_eq!(own.margin.initial_margin_positions_only, needed);
    assert_eq!(own.margin.maintenance_margin, 10 * IM / 2);
    assert_eq!(own.free_quanta, 0);
    let pool = margin(&mut gate, &host, MarginBucket::Pool(PoolId::DEFAULT));
    assert_eq!(pool.margin.required_with_orders, 0);

    // A resting order reserves from the pool its margin and its funding.
    host.collateral = 10_000;
    let hold = try_at(&mut gate, &host, &order(1, Side::Buy, 2), None, NOW).unwrap();
    gate.commit(hold, OrderId(1));
    let pool = margin(&mut gate, &host, MarginBucket::Pool(PoolId::DEFAULT));
    assert_eq!(pool.reserved_quanta, 2 * (IM + RESERVE));
    // The reserve cannot be withdrawn.
    assert_eq!(
        gate.check_isolated_withdrawal(ACCT, PERP, 1, 0, &host, &ZeroFeeModel, None),
        Err(RejectReason::IsolatedMarginInsufficient)
    );
    // The fill moves it to the position, which ends with what it needs.
    let settled = gate
        .settle_isolated_fill(
            ACCT,
            &IsolatedFill {
                instrument_id: PERP,
                side: Side::Buy,
                qty_lots: 2,
                price_ticks: MARK,
                position_lots: 10,
                margin_quanta: needed,
                realized_pnl_quanta: 0,
                fee_quanta: 0,
                mark_price_ticks: MARK,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
            },
        )
        .unwrap();
    assert_eq!(settled.margin_quanta, 12 * (IM + RESERVE));
    assert_eq!(settled.from_pool_quanta, 2 * (IM + RESERVE));
}

#[test]
fn a_cross_position_charges_its_pool() {
    let mut gate = gate_with(reserve_config(), rate(1, 100));
    // The position of instrument 1 takes from what an order on instrument 2 can use.
    let needed = 10 * (IM + RESERVE) + IM;
    assert_requires(&mut gate, &host(0, 10), &order(2, Side::Buy, 1), needed);
    let pool = gate
        .bucket_margin(
            ACCT,
            MarginBucket::Pool(PoolId::DEFAULT),
            &host(2_000, 10),
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    assert_eq!(pool.margin.required_with_orders, 10 * (IM + RESERVE));
    assert_eq!(pool.free_quanta, 2_000 - 10 * (IM + RESERVE));
    // A spot purchase cannot spend the reserve either.
    let spot = NewOrderInput {
        kind: InstrumentKind::Spot,
        ..order(3, Side::Buy, 1)
    };
    assert_requires(
        &mut gate,
        &host(0, 10),
        &spot,
        10 * (IM + RESERVE) + MARK as i128,
    );
    // Nor can a lower leverage.
    let two = Leverage::new(2, 1).unwrap();
    let mut set = |collateral| {
        gate.set_leverage(
            ACCT,
            PERP,
            Some(two),
            &host(collateral, 10),
            &ZeroFeeModel,
            None,
        )
    };
    assert_eq!(
        set(10 * (500 + RESERVE) - 1),
        Err(RejectReason::InsufficientCollateral)
    );
    assert_eq!(set(10 * (500 + RESERVE)), Ok(()));
}

#[test]
fn a_replacement_counts_the_order_once() {
    let mut gate = gate_with(reserve_config(), rate(1, 100));
    let exact = host(5 * (IM + RESERVE), 0);
    let hold = try_at(&mut gate, &exact, &order(1, Side::Buy, 3), None, NOW).unwrap();
    gate.commit(hold, OrderId(1));
    let shape = |qty_lots| OrderShape {
        side: Side::Buy,
        qty_lots,
        limit_price_ticks: MARK,
        reduce_only: false,
        trigger: false,
    };
    let mut resize = |qty| {
        gate.resize(
            &ctx(1),
            OrderId(1),
            &shape(3),
            &shape(qty),
            &exact,
            &exact,
            &ZeroFeeModel,
            None,
            None,
            NOW,
        )
        .map(|hold| gate.rollback(hold))
    };
    assert_eq!(resize(5), Ok(()));
    assert_eq!(resize(6), Err(RejectReason::InsufficientCollateral));
}

#[test]
fn updates_keep_the_newest_rate_and_index() {
    let mut gate = gate_with(reserve_config(), rate(1, 100));
    let at = |num, rate_time, price_ticks, index_time| FundingData {
        rate: rate(num, 100),
        timestamp: TimestampNs(rate_time),
        next_payment: NOW,
        index_price: TimedPrice {
            price_ticks,
            timestamp: TimestampNs(index_time),
        },
    };
    let now = NOW.0;
    assert_eq!(
        gate.update_funding(PERP, at(2, now - 1, 7, now + 1)),
        Ok(false)
    );
    let stored = gate.funding().data(PERP).unwrap();
    assert_eq!(
        (stored.rate, stored.index_price.price_ticks),
        (rate(1, 100), 7)
    );
    assert_eq!(gate.update_funding(PERP, at(2, now + 1, 8, now)), Ok(true));
    let stored = gate.funding().data(PERP).unwrap();
    assert_eq!(
        (stored.rate, stored.index_price.price_ticks),
        (rate(2, 100), 7)
    );
    assert!(
        gate.update_funding(PERP, at(3, now + 2, 0, now + 2))
            .is_err()
    );
    assert_eq!(gate.funding().data(PERP), Some(stored));
    assert!(gate.update_funding(InstrumentId(9), stored).is_err());
    assert!(gate.clear_funding(PERP));
    assert!(!gate.clear_funding(PERP));
    assert_eq!(gate.funding().terms(ACCT, PERP), None);
}

#[test]
fn invalid_configurations_change_nothing() {
    let mut gate = gate_with(reserve_config(), rate(1, 100));
    let before = gate.funding().clone();
    let bad_index = FundingData {
        index_price: TimedPrice {
            price_ticks: 0,
            timestamp: NOW,
        },
        ..data(rate(1, 100))
    };
    for (config, data) in [
        (
            FundingConfig {
                payment_interval_ns: 0,
                ..reserve_config()
            },
            data(rate(1, 100)),
        ),
        (
            FundingConfig {
                max_rate: Some(rate(-1, 100)),
                ..reserve_config()
            },
            data(rate(1, 100)),
        ),
        (paid_config(FundingPaidMode::Gross, 0), data(rate(1, 100))),
        (reserve_config(), bad_index),
    ] {
        assert!(gate.set_funding(PERP, config, data).is_err());
    }
    assert_eq!(*gate.funding(), before);
    assert!(FundingRate::new(1, 0).is_err());
    assert_eq!(FundingRate::new(i64::MIN, 2).unwrap().num(), i64::MIN / 2);
    assert_eq!(rate(-4, 320_000), rate(-1, 80_000));
}

#[test]
fn an_amount_that_does_not_fit_rejects_and_reductions_pass() {
    let mut gate = gate();
    let huge = FundingData {
        index_price: TimedPrice {
            price_ticks: u128::MAX / 2,
            timestamp: NOW,
        },
        ..data(rate(i64::MAX, 1))
    };
    gate.set_funding(PERP, reserve_config(), huge).unwrap();
    let rich = host(1_000_000, 10);
    assert_eq!(
        check(&mut gate, &rich, &order(1, Side::Buy, 1)),
        Err(RejectReason::ArithmeticOverflow)
    );
    assert_eq!(check(&mut gate, &rich, &order(1, Side::Sell, 1)), Ok(()));
    let mut gate = gate_with(paid_config(FundingPaidMode::Gross, 1), rate(1, 100));
    let max = payment(1, 10, i128::MAX);
    gate.record_funding_payment(ACCT, PERP, max).unwrap();
    gate.record_funding_payment(
        ACCT,
        PERP,
        FundingPayment {
            ..payment(2, 10, i128::MAX)
        },
    )
    .unwrap();
    let before = gate.funding().clone();
    assert!(
        gate.record_funding_payment(ACCT, PERP, payment(3, 10, i128::MAX))
            .is_err()
    );
    assert_eq!(*gate.funding(), before);
}

#[test]
fn state_survives_a_restore_and_a_clone() {
    let mut gate = gate_with(reserve_config(), rate(1, 100));
    gate.record_funding_payment(ACCT, PERP, payment(1, 10, 200))
        .unwrap();
    let mut restored = self::gate();
    restored.restore_funding(gate.funding().clone()).unwrap();
    for gate in [&mut restored, &mut gate.clone()] {
        assert_eq!(gate.funding().paid(ACCT, PERP), paid(200, 0, 1));
        assert_requires(gate, &host(0, 10), &order(1, Side::Buy, 1), 11 * (IM + 40));
        assert_eq!(
            gate.record_funding_payment(ACCT, PERP, payment(1, 10, 200)),
            Ok(false)
        );
    }
}

#[cfg(feature = "serde")]
#[test]
fn the_book_round_trips_and_rejects_bad_data() {
    let mut gate = gate_with(reserve_config(), rate(-1, 80_000));
    gate.record_funding_payment(ACCT, PERP, payment(1, 10, 200))
        .unwrap();
    let json = serde_json::to_string(gate.funding()).unwrap();
    assert_eq!(
        serde_json::from_str::<risk_rs::FundingBook>(&json).unwrap(),
        *gate.funding()
    );
    assert!(serde_json::from_str::<FundingRate>(r#"{"num":1,"den":0}"#).is_err());
    let broken = json.replace("\"price_ticks\":2000", "\"price_ticks\":0");
    let book = serde_json::from_str(&broken).unwrap();
    assert!(gate.restore_funding(book).is_err());
}
