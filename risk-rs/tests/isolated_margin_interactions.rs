//! Isolated margin (#271) with chosen leverage (#269), open order classes (#273), price bands
//! (#276), reduce-only causes (#277) and the open interest limit (#279).

use std::collections::BTreeMap;

use risk_rs::prelude::*;

const ONE: AccountId = AccountId(1);
const TWO: AccountId = AccountId(2);
/// Instrument that the tests isolate for `ONE`.
const A: InstrumentId = InstrumentId(1);

/// Positions have a mark of 100 unless a test changes it: one lot needs 10 at the rate of `flat`.
#[derive(Default)]
struct Host {
    funds: i128,
    mark: u128,
    cross: BTreeMap<AccountId, Vec<PositionEntry>>,
    isolated: BTreeMap<AccountId, IsolatedMargin>,
}

impl Host {
    fn entry(&self, lots: i64) -> PositionEntry {
        PositionEntry {
            instrument_id: A,
            kind: InstrumentKind::LinearFutureOrPerp,
            position_lots: lots,
            basis_quanta: 0,
            mark_price_ticks: self.mark,
            index_price_ticks: self.mark,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
        }
    }

    fn cross(&mut self, account: AccountId, lots: i64) {
        self.cross.insert(account, vec![self.entry(lots)]);
    }

    /// Isolated position of `ONE` with its balance.
    fn isolate(&mut self, lots: i64, balance: i128) {
        let position = (lots != 0).then(|| self.entry(lots));
        self.isolated.insert(
            ONE,
            IsolatedMargin {
                collateral_quanta: balance,
                position,
            },
        );
    }
}

impl AccountExposureView for Host {
    fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(self.funds)
    }
    fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(self.funds)
    }
    fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn position_lots(&self, account: AccountId, _: InstrumentId) -> Result<i64, RiskError> {
        let cross = self.cross.get(&account).into_iter().flatten();
        let isolated = self
            .isolated
            .get(&account)
            .and_then(|m| m.position.as_ref());
        Ok(cross.chain(isolated).map(|p| p.position_lots).sum())
    }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn open_positions(&self, account: AccountId) -> Result<&[PositionEntry], RiskError> {
        Ok(self.cross.get(&account).map_or(&[], Vec::as_slice))
    }
    fn isolated_margin(
        &self,
        account: AccountId,
        _: InstrumentId,
    ) -> Result<IsolatedMargin, RiskError> {
        Ok(self.isolated.get(&account).copied().unwrap_or_default())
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
    host: Host,
    quote: Option<ReferenceQuote>,
    now: u64,
}

impl Desk {
    fn new(tiers: LinearTierTable) -> Self {
        Self {
            gate: AdmissionGate::new(AdmissionGateConfig::default(), tiers)
                .unwrap()
                .0,
            host: Host {
                funds: 1_000_000,
                mark: 100,
                ..Host::default()
            },
            quote: None,
            now: 0,
        }
    }

    fn isolated(tiers: LinearTierTable) -> Self {
        let mut desk = Self::new(tiers);
        desk.mode(MarginMode::Isolated).unwrap();
        desk
    }

    fn mode(&mut self, mode: MarginMode) -> Result<(), RejectReason> {
        self.gate.set_margin_mode(ONE, A, mode, &self.host)
    }

    fn reserve(
        &mut self,
        account: AccountId,
        order: &NewOrderInput,
    ) -> Result<AdmissionHold, RejectReason> {
        self.gate.reserve(
            &ctx(account),
            order,
            &self.host,
            &self.host,
            &ZeroFeeModel,
            None,
            self.quote.as_ref(),
            TimestampNs(self.now),
        )
    }

    /// Verdict of an order that is not sent.
    fn probe(&mut self, account: AccountId, order: &NewOrderInput) -> Result<(), RejectReason> {
        let hold = self.reserve(account, order)?;
        self.gate.rollback(hold);
        Ok(())
    }

    fn place(&mut self, account: AccountId, id: u64, order: &NewOrderInput) {
        let hold = self.reserve(account, order).unwrap();
        self.gate.try_commit(hold, OrderId(id)).unwrap();
    }

    /// Fills the whole order and releases it.
    fn fill(&mut self, id: u64, lots: u64, time: u64) {
        self.gate
            .on_fill_at(OrderId(id), lots, 0, 0, TimestampNs(time));
        self.gate.release(OrderId(id));
    }

    fn resize(
        &mut self,
        id: u64,
        old: &NewOrderInput,
        new: &NewOrderInput,
    ) -> Result<AdmissionHold, RejectReason> {
        self.gate.resize(
            &ctx(ONE),
            OrderId(id),
            &shape(old),
            &shape(new),
            &self.host,
            &self.host,
            &ZeroFeeModel,
            None,
            self.quote.as_ref(),
            TimestampNs(self.now),
        )
    }

    fn leverage(&mut self, max: u64) -> Result<(), RejectReason> {
        let chosen = Some(Leverage::new(max, 1).unwrap());
        self.gate
            .set_leverage(ONE, A, chosen, &self.host, &ZeroFeeModel, None)
    }

    fn cap(&mut self, room: u128, time: u64) {
        let config = OpenInterestConfig {
            unit: OpenInterestUnit::Lots,
            source: OpenInterestSource::ConservativeEstimate,
            max_data_age_ns: 1_000,
        };
        self.gate.set_open_interest_limit(A, Some(config));
        let data = OpenInterestData {
            open_interest: 500,
            cap: 500 + room,
            timestamp: TimestampNs(time),
        };
        assert!(self.gate.update_open_interest(A, data).unwrap());
    }

    /// Lots of the resting orders and of the unconfirmed fills.
    fn usage(&self, account: Option<AccountId>) -> (u128, u128) {
        let usage = self.gate.open_interest_usage(A, account).unwrap();
        (usage.resting_lots, usage.unconfirmed_fill_lots)
    }

    fn cause(&mut self, active: bool) {
        let gate = self.gate.hierarchy_mut();
        let cause = ReduceOnlyCause::SessionClosed;
        let changed = if active {
            gate.set_reduce_only_cause(A, cause)
        } else {
            gate.clear_reduce_only_cause(A, cause)
        };
        assert!(changed.unwrap());
    }

    fn limits(&mut self, limits: ScopeLimits) {
        self.gate
            .hierarchy_mut()
            .set_scope_limits(ScopeKey::Global, limits)
            .unwrap();
    }

    fn adding(&self) -> Vec<u64> {
        let mut found = Vec::new();
        self.gate
            .visit_exposure_adding_orders(A, &self.host, |o| found.push(o.order_id.0))
            .unwrap();
        found.sort_unstable();
        found
    }
}

fn flat() -> LinearTierTable {
    LinearTierTable::flat(1_000, 500, 1).unwrap()
}

fn ctx(account: AccountId) -> RiskContext {
    RiskContext {
        venue: VenueId(1),
        account,
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument: A,
    }
}

fn order(side: Side, qty_lots: u64) -> NewOrderInput {
    NewOrderInput {
        instrument_id: A,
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

fn buy(qty_lots: u64) -> NewOrderInput {
    order(Side::Buy, qty_lots)
}

fn sell(qty_lots: u64) -> NewOrderInput {
    order(Side::Sell, qty_lots)
}

fn shape(order: &NewOrderInput) -> OrderShape {
    OrderShape {
        side: order.side,
        qty_lots: order.qty_lots,
        limit_price_ticks: order.limit_price_ticks,
        reduce_only: order.reduce_only,
        trigger: order.trigger,
    }
}

/// The limit belongs to the instrument: a change of margin mode retires the line of the account
/// but keeps the unconfirmed fills, and isolated orders share the capacity with cross ones.
#[test]
fn open_interest_survives_a_change_of_margin_mode() {
    for pre_registered in [false, true] {
        let mut desk = Desk::new(flat());
        if pre_registered {
            desk.gate.pre_register_account_line(ONE, A);
        }
        desk.cap(10, 0);
        desk.place(ONE, 1, &buy(4));
        desk.fill(1, 4, 5);
        desk.host.cross(ONE, 4);
        desk.place(ONE, 2, &sell(4));
        desk.fill(2, 4, 6);
        desk.host.cross.clear();
        assert_eq!(desk.usage(None), (0, 4));

        desk.now = 7;
        desk.mode(MarginMode::Isolated).unwrap();
        assert_eq!(desk.usage(Some(ONE)), (0, 4));
        assert_eq!(
            desk.probe(ONE, &buy(7)),
            Err(RejectReason::OpenInterestCapExceeded)
        );
        desk.place(ONE, 3, &buy(6));
        // A rejected change leaves the reserve of the order.
        assert_eq!(
            desk.mode(MarginMode::Cross),
            Err(RejectReason::MarginModeInUse)
        );
        assert_eq!(desk.usage(Some(ONE)), (6, 4));
        assert_eq!(
            desk.probe(TWO, &buy(1)),
            Err(RejectReason::OpenInterestCapExceeded)
        );

        // The isolated position, and not the pool, decides what an order opens.
        desk.fill(3, 6, 8);
        desk.host.isolate(6, 60);
        assert_eq!(desk.usage(None), (0, 10));
        desk.place(ONE, 4, &sell(6));
        assert_eq!(desk.usage(None), (0, 10));
        assert_eq!(
            desk.probe(ONE, &sell(1)),
            Err(RejectReason::OpenInterestCapExceeded)
        );
        desk.fill(4, 6, 9);
        desk.host.isolate(0, 0);

        // The line starts again from flat: no lot of the closed position is discounted.
        desk.mode(MarginMode::Cross).unwrap();
        assert_eq!(desk.usage(None), (0, 10));
        desk.now = 10;
        desk.cap(10, 10);
        desk.place(ONE, 5, &sell(3));
        desk.place(TWO, 6, &buy(7));
        assert_eq!(desk.usage(None), (10, 0));
    }
}

/// A position that the host closed without an order of the gate leaves nothing in the line that
/// the change of mode retires.
#[test]
fn a_retired_line_does_not_keep_its_tracked_position() {
    let mut desk = Desk::isolated(flat());
    desk.gate.pre_register_account_line(ONE, A);
    desk.cap(100, 0);
    desk.place(ONE, 1, &buy(6));
    desk.fill(1, 6, 5);
    desk.host.isolate(6, 60);
    desk.place(ONE, 2, &sell(1));
    desk.gate.release(OrderId(2));
    desk.host.isolate(0, 0);

    desk.mode(MarginMode::Cross).unwrap();
    desk.place(ONE, 3, &sell(6));
    assert_eq!(desk.usage(Some(ONE)), (6, 6));
    desk.gate.release(OrderId(3));
    desk.mode(MarginMode::IsolatedNoWithdrawal).unwrap();
    desk.place(ONE, 4, &sell(6));
    assert_eq!(desk.usage(Some(ONE)), (6, 6));
    assert_eq!(desk.usage(Some(TWO)), (0, 0));
}

/// The query measures the orders of an isolated bucket against the isolated position, next to
/// accounts in cross mode on the same instrument.
#[test]
fn the_exposure_query_sees_isolated_positions() {
    let mut desk = Desk::isolated(flat());
    desk.host.isolate(5, 50);
    desk.host.cross(TWO, -5);
    desk.place(ONE, 1, &sell(3));
    desk.place(ONE, 2, &sell(3));
    desk.place(ONE, 3, &buy(2));
    desk.place(TWO, 4, &buy(5));
    desk.place(TWO, 5, &sell(1));
    assert_eq!(desk.adding(), [2, 3, 5]);

    for id in desk.adding() {
        desk.gate.release(OrderId(id));
    }
    assert!(desk.adding().is_empty());
}

/// The path that skips rules without limits must not skip a band or a cause of an isolated order.
#[test]
fn a_band_or_a_cause_alone_reaches_isolated_orders() {
    let mut desk = Desk::isolated(flat());
    desk.quote = Some(ReferenceQuote {
        index_ticks: 100,
        oracle_price: Some(TimedPrice {
            price_ticks: 90,
            timestamp: TimestampNs(0),
        }),
        ..ReferenceQuote::default()
    });
    assert_eq!(desk.probe(ONE, &buy(1)), Ok(()));
    desk.limits(ScopeLimits {
        reference_prices: ReferencePriceLimits {
            oracle_band: PriceBand::one_sided(100),
            ..ReferencePriceLimits::default()
        },
        ..ScopeLimits::default()
    });
    assert_eq!(
        desk.probe(ONE, &buy(1)),
        Err(RejectReason::OracleBandExceeded)
    );
    desk.limits(ScopeLimits::default());
    assert_eq!(desk.probe(ONE, &buy(1)), Ok(()));
    desk.cause(true);
    assert_eq!(
        desk.probe(ONE, &buy(1)),
        Err(RejectReason::ReduceOnlySessionClosed)
    );
    desk.cause(false);
    assert_eq!(desk.probe(ONE, &buy(1)), Ok(()));
}

/// A closed market must never trap a position that is short of margin: its reductions pass with
/// an empty balance and an empty pool.
#[test]
fn a_reduction_short_of_isolated_margin_passes_while_a_cause_is_active() {
    let mut desk = Desk::isolated(flat());
    desk.host.funds = 0;
    for balance in [0, 1, -20] {
        desk.host.isolate(5, balance);
        assert!(desk.probe(ONE, &buy(1)).is_err());
        desk.cause(true);
        assert_eq!(
            desk.probe(ONE, &buy(1)),
            Err(RejectReason::ReduceOnlySessionClosed)
        );
        assert_eq!(
            desk.probe(ONE, &sell(6)),
            Err(RejectReason::ReduceOnlySessionClosed)
        );
        assert_eq!(desk.probe(ONE, &sell(5)), Ok(()));

        // Also as a resting order that grows up to the position, and no further.
        desk.place(ONE, 1, &sell(2));
        let hold = desk.resize(1, &sell(2), &sell(5)).unwrap();
        desk.gate.rollback(hold);
        assert_eq!(
            desk.resize(1, &sell(2), &sell(6)).unwrap_err(),
            RejectReason::ReduceOnlySessionClosed
        );
        assert!(desk.adding().is_empty());
        desk.gate.release(OrderId(1));
        desk.cause(false);
    }
}

/// An isolated order that changes class meets the order slots first, then the maximum leverage of
/// its own bucket, and only then the margin. A reduction passes the last two.
#[test]
fn a_class_change_of_an_isolated_order_meets_slots_then_leverage() {
    let half = MarginRate::new(1, 2).unwrap();
    // 25x up to a notional of 1_000 and 15x above it.
    let tiers = [(0, 25), (1_000, 15)]
        .into_iter()
        .map(|(floor, max)| {
            RationalMarginTier::from_max_leverage(floor, Leverage::new(max, 1).unwrap(), half)
                .unwrap()
        })
        .collect();
    let mut desk = Desk::isolated(LinearTierTable::from_rational(tiers, 1).unwrap());
    desk.limits(ScopeLimits {
        aggregates: ScopeAggregateThresholds {
            open_order_limit: Some(OpenOrderLimit {
                limit: 10,
                protective_threshold: Some(2),
                reserved_slots: 0,
            }),
            ..ScopeAggregateThresholds::default()
        },
        ..ScopeLimits::default()
    });
    desk.leverage(25).unwrap();
    desk.host.isolate(5, 1_000);
    desk.place(ONE, 1, &buy(1));
    desk.place(ONE, 2, &buy(1));
    desk.place(ONE, 3, &sell(1));
    let trigger = |order| NewOrderInput {
        trigger: true,
        ..order
    };

    assert_eq!(
        desk.resize(1, &buy(1), &trigger(buy(9))).unwrap_err(),
        RejectReason::ProtectiveOrderLimitExceeded
    );
    assert_eq!(
        desk.resize(1, &buy(1), &buy(9)).unwrap_err(),
        RejectReason::LeverageAboveMaximum
    );
    desk.gate.release(OrderId(2));
    assert_eq!(
        desk.resize(1, &buy(1), &trigger(buy(9))).unwrap_err(),
        RejectReason::LeverageAboveMaximum
    );
    // The order count sees both margin modes as one account.
    assert_eq!(desk.gate.scope_orders().open_orders(ScopeKey::Global), 2);

    // The leverage of the bucket is above the maximum and its balance is gone: it still reduces.
    desk.host.mark = 300;
    desk.host.isolate(5, 0);
    desk.host.funds = 0;
    let marked = |order| NewOrderInput {
        mark_price_ticks: 300,
        ..order
    };
    assert_eq!(
        desk.probe(ONE, &marked(buy(1))),
        Err(RejectReason::LeverageAboveMaximum)
    );
    assert_eq!(desk.probe(ONE, &marked(sell(4))), Ok(()));
    let hold = desk.resize(3, &sell(1), &trigger(sell(5))).unwrap();
    desk.gate.try_commit(hold, OrderId(3)).unwrap();
    assert_eq!(desk.gate.leverage(ONE, A), Leverage::new(25, 1).ok());
}
