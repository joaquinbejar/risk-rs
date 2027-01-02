//! Open interest cap per market as a conservative admission check (#279).

use std::collections::BTreeMap;

use proptest::prelude::*;
use risk_rs::prelude::*;

const PERP: InstrumentId = InstrumentId(7);
const LOTS: OpenInterestConfig = OpenInterestConfig {
    unit: OpenInterestUnit::Lots,
    source: OpenInterestSource::ConservativeEstimate,
    max_data_age_ns: 1_000,
};
const ACCOUNT_LOTS: OpenInterestConfig = OpenInterestConfig {
    source: OpenInterestSource::AccountCapacity,
    ..LOTS
};

fn entry(lots: i64) -> PositionEntry {
    PositionEntry {
        instrument_id: PERP,
        kind: InstrumentKind::LinearFutureOrPerp,
        position_lots: lots,
        basis_quanta: 0,
        mark_price_ticks: 100,
        index_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
    }
}

#[derive(Default)]
struct Host(BTreeMap<u64, [PositionEntry; 1]>);

impl Host {
    fn lots(&self, account: u64) -> i64 {
        self.0.get(&account).map_or(0, |p| p[0].position_lots)
    }
    fn set(&mut self, account: u64, lots: i64) {
        self.0.insert(account, [entry(lots)]);
    }
}

impl AccountExposureView for Host {
    fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(1_000_000_000)
    }
    fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(1_000_000_000)
    }
    fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
        Ok(1_000_000_000)
    }
    fn position_lots(&self, account: AccountId, _: InstrumentId) -> Result<i64, RiskError> {
        Ok(self.lots(account.0))
    }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn open_positions(&self, account: AccountId) -> Result<&[PositionEntry], RiskError> {
        Ok(self.0.get(&account.0).map_or(&[], |p| p.as_slice()))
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

struct Desk {
    gate: AdmissionGate,
    cap: PrivilegedCap,
    host: Host,
}

fn ctx(account: u64) -> RiskContext {
    RiskContext {
        venue: VenueId(1),
        account: AccountId(account),
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument: PERP,
    }
}

fn order(side: Side, qty: u64) -> NewOrderInput {
    NewOrderInput {
        instrument_id: PERP,
        kind: InstrumentKind::LinearFutureOrPerp,
        side,
        qty_lots: qty,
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

impl Desk {
    fn new(config: Option<OpenInterestConfig>) -> Self {
        let (mut gate, cap) = AdmissionGate::new(
            AdmissionGateConfig {
                enable_privileged_cap: true,
                ..AdmissionGateConfig::default()
            },
            LinearTierTable::flat(1_000, 500, 1).unwrap(),
        )
        .unwrap();
        gate.set_open_interest_limit(PERP, config);
        Self {
            gate,
            cap: cap.unwrap(),
            host: Host::default(),
        }
    }

    /// Market with `room` lots left below the cap.
    fn with_room(room: u128) -> Self {
        let mut desk = Self::new(Some(LOTS));
        assert!(desk.market(1_000, 1_000 + room, 0));
        desk
    }

    fn market(&mut self, open_interest: u128, cap: u128, time: u64) -> bool {
        self.gate
            .update_open_interest(
                PERP,
                OpenInterestData {
                    open_interest,
                    cap,
                    timestamp: TimestampNs(time),
                },
            )
            .unwrap()
    }

    fn capacity(&mut self, account: u64, available: u128, time: u64) -> bool {
        self.gate
            .update_account_open_interest_capacity(
                AccountId(account),
                PERP,
                AccountOpenInterestCapacity {
                    available,
                    timestamp: TimestampNs(time),
                },
            )
            .unwrap()
    }

    fn reserve_order(
        &mut self,
        account: u64,
        order: &NewOrderInput,
        now: u64,
    ) -> Result<AdmissionHold, RejectReason> {
        self.gate.reserve(
            &ctx(account),
            order,
            &self.host,
            &self.host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(now),
        )
    }

    fn reserve(
        &mut self,
        account: u64,
        side: Side,
        qty: u64,
        now: u64,
    ) -> Result<AdmissionHold, RejectReason> {
        self.reserve_order(account, &order(side, qty), now)
    }

    fn place(
        &mut self,
        account: u64,
        side: Side,
        qty: u64,
        now: u64,
        id: u64,
    ) -> Result<(), RejectReason> {
        let hold = self.reserve(account, side, qty, now)?;
        self.gate.commit(hold, OrderId(id));
        Ok(())
    }

    fn resize(
        &mut self,
        account: u64,
        id: u64,
        old: (Side, u64),
        new: (Side, u64),
        now: u64,
    ) -> Result<AdmissionHold, RejectReason> {
        let shape = |(side, qty_lots)| OrderShape {
            side,
            qty_lots,
            limit_price_ticks: 100,
            reduce_only: false,
            trigger: false,
        };
        self.gate.resize(
            &ctx(account),
            OrderId(id),
            &shape(old),
            &shape(new),
            &self.host,
            &self.host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(now),
        )
    }

    /// Fill reported to the gate and applied to the host position.
    fn fill(&mut self, account: u64, id: u64, side: Side, qty: u64, time: u64) {
        self.gate
            .on_fill_at(OrderId(id), qty, 0, 0, TimestampNs(time));
        self.apply(account, side, qty);
    }

    fn apply(&mut self, account: u64, side: Side, qty: u64) {
        let signed = i64::try_from(qty).unwrap() * if side == Side::Buy { 1 } else { -1 };
        let lots = self.host.lots(account) + signed;
        self.host.set(account, lots);
    }

    /// `(resting, unconfirmed)` lots of the whole gate.
    fn usage(&self) -> (u128, u128) {
        let u = self.gate.open_interest_usage(PERP, None).unwrap();
        (u.resting_lots, u.unconfirmed_fill_lots)
    }

    /// Asserts a reservation and gives it back.
    fn expect(&mut self, side: Side, qty: u64, now: u64, want: Result<(), RejectReason>) {
        let before = self.usage();
        let got = self
            .reserve(1, side, qty, now)
            .map(|h| self.gate.rollback(h));
        assert_eq!(got, want, "{side:?} {qty} at {now}");
        assert_eq!(self.usage(), before, "a probe must leave no reserve");
    }
}

const CAP: Result<(), RejectReason> = Err(RejectReason::OpenInterestCapExceeded);
const NO_DATA: Result<(), RejectReason> = Err(RejectReason::OpenInterestDataUnavailable);
const FUTURE: Result<(), RejectReason> = Err(RejectReason::OpenInterestDataFromFuture);

#[test]
fn without_a_cap_nothing_is_checked() {
    let mut desk = Desk::new(None);
    desk.place(1, Side::Buy, 1_000_000, 0, 1).unwrap();
    assert_eq!(desk.gate.open_interest_usage(PERP, None), None);
    assert_eq!(*desk.gate.open_interest(), OpenInterestBook::default());

    // A limit on another instrument does not reach this one.
    desk.gate
        .set_open_interest_limit(InstrumentId(8), Some(LOTS));
    desk.place(1, Side::Buy, 1_000, 0, 2).unwrap();

    // Removing the limit restores the original behaviour.
    desk.gate.set_open_interest_limit(PERP, Some(LOTS));
    assert!(desk.reserve(1, Side::Buy, 1, 0).is_err());
    desk.gate.set_open_interest_limit(PERP, None);
    desk.place(1, Side::Buy, 1, 0, 3).unwrap();
}

/// Lots that each operation opens from a position of 10: the cap is met exactly, missed by one
/// unit, and left one unit away.
#[test]
fn every_operation_at_the_cap_and_one_unit_at_each_side() {
    for (position, side, qty, opens) in [
        (0, Side::Buy, 10, 10),
        (0, Side::Sell, 10, 10),
        (10, Side::Buy, 5, 5),
        (-10, Side::Sell, 5, 5),
        (10, Side::Sell, 15, 5),
        (-10, Side::Buy, 15, 5),
    ] {
        for source in [LOTS, ACCOUNT_LOTS] {
            for (room, want) in [(opens - 1, CAP), (opens, Ok(())), (opens + 1, Ok(()))] {
                let mut desk = Desk::new(Some(source));
                desk.host.set(1, position);
                desk.market(1_000, 1_000 + room, 0);
                desk.capacity(1, room, 0);
                desk.expect(side, qty, 0, want);
            }
        }
    }
    for (position, side) in [(10, Side::Sell), (-10, Side::Buy)] {
        // Reductions and closes pass at the cap, beyond it and without data.
        for qty in [1, 9, 10] {
            let mut desk = Desk::with_room(0);
            desk.host.set(1, position);
            desk.expect(side, qty, 0, Ok(()));
            desk.market(5_000, 1_000, 1);
            desk.expect(side, qty, 1, Ok(()));
            desk.gate.clear_open_interest_data(PERP).unwrap();
            desk.expect(side, qty, 1, Ok(()));
        }
    }
}

#[test]
fn both_sources_follow_the_same_sequence() {
    let run = |config: OpenInterestConfig| {
        let mut desk = Desk::new(Some(config));
        desk.market(900, 920, 0);
        desk.capacity(1, 20, 0);
        let mut log = vec![];
        log.push((desk.place(1, Side::Buy, 12, 0, 1), desk.usage()));
        log.push((desk.place(1, Side::Buy, 9, 0, 2), desk.usage()));
        log.push((desk.place(1, Side::Buy, 8, 0, 3), desk.usage()));
        desk.fill(1, 1, Side::Buy, 12, 10);
        desk.gate.release(OrderId(1));
        log.push((desk.place(1, Side::Buy, 1, 10, 4), desk.usage()));
        log.push((desk.place(1, Side::Sell, 12, 10, 5), desk.usage()));
        log.push((desk.place(1, Side::Sell, 1, 10, 6), desk.usage()));
        desk.market(912, 920, 11);
        desk.capacity(1, 8, 11);
        log.push((desk.place(1, Side::Buy, 1, 11, 7), desk.usage()));
        desk.gate.release(OrderId(3));
        log.push((desk.place(1, Side::Buy, 8, 11, 8), desk.usage()));
        log
    };
    let log = run(LOTS);
    assert_eq!(log, run(ACCOUNT_LOTS));
    let verdicts: Vec<_> = log.iter().map(|(v, _)| *v).collect();
    assert_eq!(
        verdicts,
        [Ok(()), CAP, Ok(()), CAP, Ok(()), CAP, CAP, Ok(())]
    );
}

#[test]
fn account_capacity_is_separate_per_account_and_the_estimate_is_shared() {
    let mut desk = Desk::with_room(10);
    desk.place(1, Side::Buy, 6, 0, 1).unwrap();
    assert_eq!(desk.place(2, Side::Sell, 5, 0, 2), CAP);
    desk.place(2, Side::Sell, 4, 0, 2).unwrap();

    let mut desk = Desk::new(Some(ACCOUNT_LOTS));
    desk.capacity(1, 10, 0);
    desk.capacity(2, 5, 0);
    desk.place(1, Side::Buy, 10, 0, 1).unwrap();
    desk.place(2, Side::Buy, 5, 0, 2).unwrap();
    assert_eq!(desk.place(2, Side::Buy, 1, 0, 3), CAP);
    assert_eq!(desk.place(3, Side::Buy, 1, 0, 3), NO_DATA);
}

#[test]
fn concurrent_orders_cannot_use_the_same_capacity() {
    let mut desk = Desk::with_room(10);
    let first = desk.reserve(1, Side::Buy, 10, 0).unwrap();
    assert_eq!(desk.reserve(1, Side::Buy, 1, 0).map(drop), CAP);
    assert_eq!(desk.reserve(2, Side::Buy, 1, 0).map(drop), CAP);
    desk.gate.rollback(first);
    desk.place(2, Side::Buy, 10, 0, 1).unwrap();
}

/// Two orders cannot both count as the reduction of the same position.
#[test]
fn a_position_is_only_reduced_once() {
    let mut desk = Desk::with_room(4);
    desk.host.set(1, 10);
    desk.place(1, Side::Sell, 10, 0, 1).unwrap();
    assert_eq!(desk.place(1, Side::Sell, 5, 0, 2), CAP);
    desk.place(1, Side::Sell, 4, 0, 2).unwrap();
    assert_eq!(desk.usage(), (4, 0));

    // The second order fills first and takes the reduction: the first one now opens.
    desk.fill(1, 2, Side::Sell, 4, 1);
    assert_eq!(desk.usage(), (4, 0));
    // Without the first order nothing opens.
    desk.gate.release(OrderId(1));
    assert_eq!(desk.usage(), (0, 0));
}

#[test]
fn cancel_rollback_partial_fill_and_new_data_return_the_exact_capacity() {
    let mut desk = Desk::with_room(10);

    desk.place(1, Side::Buy, 7, 0, 1).unwrap();
    desk.gate.mark_pending_cancel(OrderId(1)).unwrap();
    desk.expect(Side::Buy, 4, 0, CAP);
    desk.gate.release(OrderId(1));
    desk.gate.release(OrderId(1));
    assert_eq!(desk.usage(), (0, 0));
    desk.expect(Side::Buy, 10, 0, Ok(()));
    desk.expect(Side::Buy, 11, 0, CAP);

    desk.place(1, Side::Buy, 10, 0, 2).unwrap();
    desk.fill(1, 2, Side::Buy, 3, 50);
    assert_eq!(desk.usage(), (7, 3));
    desk.expect(Side::Buy, 1, 50, CAP);
    desk.gate.release(OrderId(2));
    assert_eq!(desk.usage(), (0, 3));
    desk.expect(Side::Buy, 7, 50, Ok(()));
    desk.expect(Side::Buy, 8, 50, CAP);

    // Data at the time of the fill does not prove that it includes the fill.
    desk.market(1_000, 1_010, 50);
    assert_eq!(desk.usage(), (0, 3));
    desk.market(1_003, 1_010, 51);
    assert_eq!(desk.usage(), (0, 0));
    desk.expect(Side::Buy, 7, 51, Ok(()));
    desk.expect(Side::Buy, 8, 51, CAP);
}

#[test]
fn a_fill_reported_after_newer_data_is_not_counted_twice() {
    let mut desk = Desk::with_room(10);
    desk.place(1, Side::Buy, 10, 0, 1).unwrap();
    desk.market(1_004, 1_010, 60);
    desk.fill(1, 1, Side::Buy, 4, 55);
    assert_eq!(desk.usage(), (6, 0));
}

#[test]
fn only_the_opening_part_of_a_flip_waits_for_data() {
    let mut desk = Desk::with_room(5);
    desk.host.set(1, 10);
    desk.place(1, Side::Sell, 15, 0, 1).unwrap();
    assert_eq!(desk.usage(), (5, 0));
    desk.fill(1, 1, Side::Sell, 8, 1);
    assert_eq!(desk.usage(), (5, 0));
    desk.fill(1, 1, Side::Sell, 4, 2);
    assert_eq!(desk.usage(), (3, 2));
    desk.fill(1, 1, Side::Sell, 3, 3);
    assert_eq!(desk.usage(), (0, 5));
}

#[test]
fn a_replacement_reserves_only_the_increase() {
    let mut desk = Desk::with_room(10);
    desk.place(1, Side::Buy, 8, 0, 1).unwrap();
    assert_eq!(
        desk.resize(1, 1, (Side::Buy, 8), (Side::Buy, 11), 0)
            .map(drop),
        CAP
    );
    assert_eq!(desk.usage(), (8, 0));
    let hold = desk
        .resize(1, 1, (Side::Buy, 8), (Side::Buy, 10), 0)
        .unwrap();
    assert_eq!(desk.usage(), (10, 0));
    desk.gate.rollback(hold);
    assert_eq!(desk.usage(), (8, 0));

    // A smaller size passes even without usable data, and returns the difference on commit.
    desk.gate.clear_open_interest_data(PERP).unwrap();
    let hold = desk
        .resize(1, 1, (Side::Buy, 8), (Side::Buy, 6), 0)
        .unwrap();
    assert_eq!(desk.usage(), (8, 0));
    desk.gate.commit(hold, OrderId(1));
    assert_eq!(desk.usage(), (6, 0));
}

/// The replaced order can be the only one of its line, which the gate then recycles.
#[test]
fn a_replacement_under_a_new_id_keeps_the_position() {
    let mut desk = Desk::with_room(5);
    desk.host.set(1, 10);
    desk.place(1, Side::Sell, 10, 0, 1).unwrap();
    let hold = desk
        .resize(1, 1, (Side::Sell, 10), (Side::Sell, 12), 0)
        .unwrap();
    desk.gate.commit(hold, OrderId(2));
    assert_eq!(desk.usage(), (2, 0));
    desk.fill(1, 2, Side::Sell, 11, 1);
    assert_eq!(desk.usage(), (1, 1));
}

#[test]
fn missing_stale_and_future_data_fail_closed() {
    for config in [LOTS, ACCOUNT_LOTS] {
        let mut desk = Desk::new(Some(config));
        desk.expect(Side::Buy, 1, 5_000, NO_DATA);
        desk.market(0, 100, 5_000);
        desk.capacity(1, 100, 5_000);
        desk.expect(Side::Buy, 1, 4_999, FUTURE);
        desk.expect(Side::Buy, 1, 5_000, Ok(()));
        desk.expect(Side::Buy, 1, 6_000, Ok(()));
        desk.expect(Side::Buy, 1, 6_001, NO_DATA);
        desk.host.set(1, -1);
        desk.expect(Side::Buy, 1, 6_001, Ok(()));
        desk.expect(Side::Buy, 1, 4_999, Ok(()));
        desk.expect(Side::Buy, 2, 6_001, NO_DATA);
    }
}

#[test]
fn older_data_is_ignored_and_a_wrong_future_time_can_be_cleared() {
    let mut desk = Desk::with_room(10);
    assert!(desk.market(1_009, 1_010, 20));
    assert!(!desk.market(0, 1_010, 19));
    desk.expect(Side::Buy, 2, 20, CAP);
    assert!(desk.market(1_005, 1_010, 20), "same time is a correction");
    desk.expect(Side::Buy, 5, 20, Ok(()));

    assert!(desk.market(0, 1_010, u64::MAX));
    assert!(!desk.market(0, 1_010, 21));
    desk.gate.clear_open_interest_data(PERP).unwrap();
    assert!(desk.market(1_005, 1_010, 21));
    desk.expect(Side::Buy, 6, 21, CAP);
}

#[test]
fn a_change_of_unit_discards_the_data() {
    let mut desk = Desk::with_room(10);
    desk.gate.set_open_interest_limit(PERP, Some(ACCOUNT_LOTS));
    desk.gate.set_open_interest_limit(PERP, Some(LOTS));
    desk.expect(Side::Buy, 10, 0, Ok(()));
    desk.gate.set_open_interest_limit(
        PERP,
        Some(OpenInterestConfig {
            unit: OpenInterestUnit::Notional,
            ..LOTS
        }),
    );
    desk.expect(Side::Buy, 1, 0, NO_DATA);
}

#[test]
fn notional_is_valued_at_the_mark_and_rounded_up_once() {
    let mut desk = Desk::new(Some(OpenInterestConfig {
        unit: OpenInterestUnit::Notional,
        ..LOTS
    }));
    let mut candidate = order(Side::Buy, 2);
    candidate.contract_num = 1;
    candidate.contract_den = 3;
    candidate.limit_price_ticks = 50;
    // 2 lots * 100 / 3 = 66.67, which needs 67.
    for (room, ok) in [(66, false), (67, true)] {
        desk.market(1_000, 1_000 + room, 0);
        let got = desk.reserve_order(1, &candidate, 0);
        assert_eq!(got.is_ok(), ok);
        if let Ok(hold) = got {
            desk.gate.rollback(hold);
        }
    }
    desk.market(u128::MAX, u128::MAX, 0);
    assert_eq!(
        desk.reserve_order(1, &candidate, 0).map(drop),
        Err(RejectReason::ArithmeticOverflow)
    );
}

#[test]
fn a_fill_without_a_time_waits_for_an_explicit_confirmation() {
    let mut desk = Desk::with_room(10);
    desk.place(1, Side::Buy, 10, 0, 1).unwrap();
    desk.gate.on_fill(OrderId(1), 4, 0, 0);
    desk.apply(1, Side::Buy, 4);
    desk.fill(1, 1, Side::Buy, 6, 10);
    desk.market(1_010, 1_020, 900);
    assert_eq!(desk.usage(), (0, 4));
    desk.expect(Side::Buy, 7, 900, CAP);
    desk.gate
        .acknowledge_untimed_open_interest_fills(PERP)
        .unwrap();
    assert_eq!(desk.usage(), (0, 0));
    desk.expect(Side::Buy, 10, 900, Ok(()));
}

/// More fills than the fixed record holds: they are merged and never returned early.
#[test]
fn many_fills_are_merged_without_losing_capacity() {
    for config in [LOTS, ACCOUNT_LOTS] {
        let mut desk = Desk::new(Some(config));
        desk.market(0, 1_000, 0);
        for account in 1..=20 {
            desk.capacity(account, 1_000, 0);
            desk.place(account, Side::Buy, 10, 0, account).unwrap();
        }
        for n in 0..200 {
            let account = n % 20 + 1;
            desk.fill(account, account, Side::Buy, 1, 100 + n);
            assert_eq!(desk.usage(), (199 - u128::from(n), u128::from(n) + 1));
        }
        desk.market(100, 1_000, 200);
        for account in 1..=20 {
            desk.capacity(account, 1_000, 200);
        }
        let (_, waiting) = desk.usage();
        assert!((100..=200).contains(&waiting), "{waiting}");

        desk.market(200, 1_000, 300);
        for account in 1..=20 {
            desk.capacity(account, 1_000, 300);
            let used = desk
                .gate
                .open_interest_usage(PERP, Some(AccountId(account)))
                .unwrap();
            assert_eq!(used.total_lots(), Some(0));
        }
    }
}

#[test]
fn privileged_orders_skip_the_check_but_reserve_capacity() {
    let mut desk = Desk::with_room(5);
    let hold = desk
        .gate
        .evaluate_privileged(
            &desk.cap,
            PrivilegedOrigin::AdminIntervention,
            &ctx(1),
            &order(Side::Buy, 9),
            &desk.host,
            &ZeroFeeModel,
        )
        .unwrap();
    assert_eq!(desk.usage(), (9, 0));
    assert_eq!(desk.reserve(2, Side::Buy, 1, 0).map(drop), CAP);
    desk.gate.commit(hold, OrderId(1));
    assert_eq!(desk.usage(), (9, 0));
}

#[test]
fn spot_orders_have_no_open_interest() {
    let mut desk = Desk::with_room(0);
    let mut spot = order(Side::Buy, 5);
    spot.kind = InstrumentKind::Spot;
    let hold = desk.reserve_order(1, &spot, 0).unwrap();
    desk.gate.commit(hold, OrderId(1));
    desk.gate.on_fill_at(OrderId(1), 5, 0, 0, TimestampNs(1));
    assert_eq!(desk.usage(), (0, 0));
}

#[test]
fn data_for_an_instrument_without_a_limit_is_an_error() {
    let mut desk = Desk::new(None);
    let data = OpenInterestData {
        open_interest: 0,
        cap: 1,
        timestamp: TimestampNs(0),
    };
    assert!(matches!(
        desk.gate.update_open_interest(PERP, data),
        Err(RiskError::InvalidInput(_))
    ));
    assert!(desk.gate.clear_open_interest_data(PERP).is_err());
    assert!(
        desk.gate
            .acknowledge_untimed_open_interest_fills(PERP)
            .is_err()
    );
}

#[test]
fn a_clone_keeps_orders_and_fills_and_drops_holds() {
    let mut desk = Desk::with_room(20);
    desk.place(1, Side::Buy, 6, 0, 1).unwrap();
    desk.fill(1, 1, Side::Buy, 2, 1);
    let hold = desk.reserve(1, Side::Buy, 3, 1).unwrap();
    assert_eq!(desk.usage(), (7, 2));
    let standby = desk.gate.clone();
    let usage = standby.open_interest_usage(PERP, None).unwrap();
    assert_eq!((usage.resting_lots, usage.unconfirmed_fill_lots), (4, 2));
    desk.gate.rollback(hold);
}

#[cfg(feature = "serde")]
#[test]
fn the_book_can_be_saved_and_restored() {
    let mut desk = Desk::with_room(10);
    desk.place(1, Side::Buy, 6, 0, 1).unwrap();
    desk.fill(1, 1, Side::Buy, 6, 5);
    desk.gate.release(OrderId(1));
    let saved = serde_json::to_string(desk.gate.open_interest()).unwrap();

    let mut fresh = Desk::new(None);
    fresh.host.set(1, 6);
    fresh
        .gate
        .restore_open_interest(serde_json::from_str(&saved).unwrap())
        .unwrap();
    assert_eq!(fresh.gate.open_interest(), desk.gate.open_interest());
    fresh.expect(Side::Buy, 4, 5, Ok(()));
    fresh.expect(Side::Buy, 5, 5, CAP);

    let broken = saved.replace("\"fills_len\":1", "\"fills_len\":99");
    assert_ne!(broken, saved);
    assert!(
        fresh
            .gate
            .restore_open_interest(serde_json::from_str(&broken).unwrap())
            .is_err()
    );
    assert_eq!(fresh.gate.open_interest(), desk.gate.open_interest());
}

/// Straightforward model: every figure is recomputed from the list of orders and fills.
#[derive(Default)]
struct Model {
    orders: BTreeMap<u64, (u64, Side, u64)>,
    fills: Vec<(u64, u64, u128)>,
    market: (u128, u64),
    accounts: BTreeMap<u64, (u128, u64)>,
}

impl Model {
    fn opening(&self, host: &Host, account: u64, extra: Option<(Side, u64)>) -> u128 {
        let lots = |side: Side| -> i128 {
            self.orders
                .values()
                .filter(|o| o.0 == account && o.1 == side)
                .map(|o| o.2)
                .chain(extra.iter().filter(|e| e.0 == side).map(|e| e.1))
                .map(i128::from)
                .sum()
        };
        let position = i128::from(host.lots(account));
        let long = (position + lots(Side::Buy)).max(0) - position.max(0);
        let short = (lots(Side::Sell) - position).max(0) - (-position).max(0);
        // An order set that only reduces never opens a negative amount.
        u128::try_from(long.max(0) + short.max(0)).unwrap()
    }

    fn unconfirmed(&self, account: Option<u64>, per_account: bool) -> u128 {
        self.fills
            .iter()
            .filter(|f| account.is_none_or(|a| a == f.0))
            .filter(|f| {
                let data = if per_account {
                    self.accounts[&f.0].1
                } else {
                    self.market.1
                };
                f.1 >= data
            })
            .map(|f| f.2)
            .sum()
    }
}

#[derive(Debug, Clone)]
enum Op {
    Place(u64, Side, u64, bool),
    Resize(usize, u64, bool),
    Fill(usize, u64),
    Cancel(usize),
    Data(u128),
}

fn op() -> impl Strategy<Value = Op> {
    let side = prop_oneof![Just(Side::Buy), Just(Side::Sell)];
    prop_oneof![
        4 => (1..=3_u64, side, 1..=12_u64, any::<bool>())
            .prop_map(|(a, s, q, c)| Op::Place(a, s, q, c)),
        2 => (any::<usize>(), 1..=12_u64, any::<bool>()).prop_map(|(i, q, c)| Op::Resize(i, q, c)),
        3 => (any::<usize>(), 1..=12_u64).prop_map(|(i, q)| Op::Fill(i, q)),
        1 => any::<usize>().prop_map(Op::Cancel),
        1 => (0..=40_u128).prop_map(Op::Data),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn random_sequences_match_a_full_recalculation(
        ops in proptest::collection::vec(op(), 1..60),
        per_account in any::<bool>(),
    ) {
        let mut desk = Desk::new(Some(if per_account { ACCOUNT_LOTS } else { LOTS }));
        let mut model = Model { market: (30, 0), ..Model::default() };
        desk.market(0, 30, 0);
        for account in 1..=3 {
            desk.capacity(account, 30, 0);
            model.accounts.insert(account, (30, 0));
        }
        let mut next_id = 1;
        // Recent fills stay well below the size of the fixed record.
        for (step, op) in (1_u64..).zip(ops) {
            let now = step;
            let ids: Vec<u64> = model.orders.keys().copied().collect();
            let pick = |i: usize| (!ids.is_empty()).then(|| ids[i % ids.len()]);
            let allowed = |model: &Model, host: &Host, account: u64, extra: (Side, u64)| {
                let before = model.opening(host, account, None);
                let after = model.opening(host, account, Some(extra));
                if after == before {
                    return true;
                }
                if per_account {
                    after + model.unconfirmed(Some(account), true) <= model.accounts[&account].0
                } else {
                    let others: u128 = (1..=3)
                        .filter(|a| *a != account)
                        .map(|a| model.opening(host, a, None))
                        .sum();
                    after + others + model.unconfirmed(None, false) <= model.market.0
                }
            };
            match op {
                Op::Place(account, side, qty, commit) => {
                    let want = allowed(&model, &desk.host, account, (side, qty));
                    let got = desk.reserve(account, side, qty, now);
                    prop_assert_eq!(got.is_ok(), want);
                    match got {
                        Ok(hold) if commit => {
                            desk.gate.commit(hold, OrderId(next_id));
                            model.orders.insert(next_id, (account, side, qty));
                            next_id += 1;
                        }
                        Ok(hold) => desk.gate.rollback(hold),
                        Err(reason) => {
                            prop_assert_eq!(reason, RejectReason::OpenInterestCapExceeded);
                        }
                    }
                }
                Op::Resize(i, qty, same_id) => {
                    if let Some(id) = pick(i) {
                        let (account, side, old) = model.orders[&id];
                        let extra = (side, qty.saturating_sub(old));
                        let want = allowed(&model, &desk.host, account, extra);
                        let got = desk.resize(account, id, (side, old), (side, qty), now);
                        prop_assert_eq!(got.is_ok(), want);
                        if let Ok(hold) = got {
                            let new_id = if same_id { id } else { next_id };
                            next_id += 1;
                            desk.gate.commit(hold, OrderId(new_id));
                            model.orders.remove(&id);
                            model.orders.insert(new_id, (account, side, qty));
                        }
                    }
                }
                Op::Fill(i, qty) => {
                    if let Some(id) = pick(i) {
                        let (account, side, left) = model.orders[&id];
                        let qty = qty.min(left);
                        let position = i128::from(desk.host.lots(account));
                        let against = if side == Side::Buy { -position } else { position }.max(0);
                        let opened = (i128::from(qty) - against).max(0);
                        model.fills.push((account, now, u128::try_from(opened).unwrap()));
                        desk.fill(account, id, side, qty, now);
                        if qty == left {
                            desk.gate.release(OrderId(id));
                            model.orders.remove(&id);
                        } else {
                            model.orders.insert(id, (account, side, left - qty));
                        }
                    }
                }
                Op::Cancel(i) => {
                    if let Some(id) = pick(i) {
                        desk.gate.release(OrderId(id));
                        model.orders.remove(&id);
                    }
                }
                Op::Data(room) => {
                    model.market = (room, now);
                    desk.market(0, room, now);
                    for account in 1..=3 {
                        desk.capacity(account, room, now);
                        model.accounts.insert(account, (room, now));
                    }
                }
            }
            let waiting = model.unconfirmed(None, per_account);
            let records = model
                .fills
                .iter()
                .filter(|f| f.2 > 0 && f.1 >= model.market.1)
                .count();
            // Beyond the fixed record the merge can only hold capacity for longer.
            prop_assume!(records <= 16);
            let resting: u128 = (1..=3).map(|a| model.opening(&desk.host, a, None)).sum();
            prop_assert_eq!(desk.usage(), (resting, waiting));
        }
    }
}
