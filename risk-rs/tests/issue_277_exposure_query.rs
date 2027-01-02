//! Issue #277: query of the resting orders that add exposure in a market.

use std::collections::BTreeMap;

use proptest::prelude::*;
use risk_rs::admission::ExposureAddingOrder;
use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    InstrumentId, InstrumentKind, LinearTierTable, NewOrderInput, OrderId, PositionEntry,
    RiskContext, RiskError, ScopeExposureView, ScopeKey, Side, StrategyId, TimestampNs,
    UnderlyingId, VenueId, ZeroFeeModel,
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

struct Book {
    gate: AdmissionGate,
    host: Host,
}

impl Book {
    fn new(positions: &[(u64, i64)]) -> Self {
        let tiers = LinearTierTable::flat(100, 50, 1).unwrap();
        Self {
            gate: AdmissionGate::new(AdmissionGateConfig::default(), tiers)
                .unwrap()
                .0,
            host: Host {
                positions: positions.iter().copied().collect(),
                cash: 1_000_000_000,
            },
        }
    }

    fn rest(
        &mut self,
        id: u64,
        account: u64,
        instrument: InstrumentId,
        kind: InstrumentKind,
        side: Side,
        qty: u64,
    ) {
        let ctx = RiskContext {
            venue: VenueId(1),
            account: AccountId(account),
            strategy: StrategyId(1),
            underlying: UnderlyingId(1),
            instrument,
        };
        let order = NewOrderInput {
            instrument_id: instrument,
            kind,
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
        };
        let hold = self
            .gate
            .reserve(
                &ctx,
                &order,
                &self.host,
                &self.host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(0),
            )
            .unwrap();
        self.gate.commit(hold, OrderId(id));
    }

    fn perp(&mut self, id: u64, account: u64, side: Side, qty: u64) {
        self.rest(
            id,
            account,
            MARKET,
            InstrumentKind::LinearFutureOrPerp,
            side,
            qty,
        );
    }

    fn query(&self) -> Vec<ExposureAddingOrder> {
        let mut out = Vec::new();
        self.gate
            .visit_exposure_adding_orders(MARKET, &self.host, |o| out.push(*o))
            .unwrap();
        out
    }

    fn ids(&self) -> Vec<u64> {
        self.query().iter().map(|o| o.order_id.0).collect()
    }
}

#[test]
fn reports_orders_that_add_in_every_account_of_the_market() {
    let mut book = Book::new(&[(1, 10), (2, -5), (3, 0)]);
    book.perp(1, 1, Side::Buy, 2);
    book.perp(2, 1, Side::Sell, 10);
    book.perp(3, 2, Side::Buy, 5);
    book.perp(4, 2, Side::Sell, 1);
    book.perp(5, 3, Side::Sell, 1);
    // Another market of the same account.
    book.rest(
        6,
        1,
        InstrumentId(8),
        InstrumentKind::LinearFutureOrPerp,
        Side::Buy,
        1,
    );
    assert_eq!(book.ids(), [1, 4, 5]);
    assert_eq!(
        book.query()[1],
        ExposureAddingOrder {
            order_id: OrderId(4),
            account: AccountId(2),
            side: Side::Sell,
            remaining_lots: 1,
            pending_cancel: false,
        }
    );
}

#[test]
fn keeps_the_oldest_reductions_that_fit_in_the_position() {
    let mut book = Book::new(&[(1, 10)]);
    book.perp(1, 1, Side::Sell, 6);
    book.perp(2, 1, Side::Sell, 5);
    book.perp(3, 1, Side::Sell, 4);
    // 6 and 4 fit in 10; 5 would cross zero after 6.
    assert_eq!(book.ids(), [2]);

    // A partial fill frees room only when the position says so.
    book.gate.on_fill(OrderId(1), 3, 0, 0);
    book.host.positions.insert(1, 7);
    assert_eq!(book.ids(), [2]);
    book.gate.release(OrderId(3));
    assert_eq!(book.ids(), [2]);
    book.gate.release(OrderId(1));
    assert_eq!(book.ids(), [] as [u64; 0]);
}

#[test]
fn a_pending_cancel_still_counts_and_is_marked() {
    let mut book = Book::new(&[(1, 10)]);
    book.perp(1, 1, Side::Sell, 10);
    book.perp(2, 1, Side::Sell, 1);
    book.perp(3, 1, Side::Buy, 1);
    book.gate.mark_pending_cancel(OrderId(1)).unwrap();
    book.gate.mark_pending_cancel(OrderId(3)).unwrap();
    let flags: Vec<_> = book
        .query()
        .iter()
        .map(|o| (o.order_id.0, o.pending_cancel))
        .collect();
    assert_eq!(flags, [(2, false), (3, true)]);
}

#[test]
fn spot_buys_always_add() {
    let mut book = Book::new(&[(1, 5)]);
    book.rest(1, 1, MARKET, InstrumentKind::Spot, Side::Buy, 1);
    book.rest(2, 1, MARKET, InstrumentKind::Spot, Side::Sell, 5);
    assert_eq!(book.ids(), [1]);
}

#[test]
fn the_buffer_form_reports_the_total_and_writes_what_fits() {
    let mut book = Book::new(&[(1, 0)]);
    for id in 1..=3 {
        book.perp(id, 1, Side::Buy, id);
    }
    let all = book.query();
    let mut buf = vec![all[2]; 2];
    let total = book
        .gate
        .exposure_adding_orders_into(MARKET, &book.host, &mut buf);
    assert_eq!(total, Ok(3));
    assert_eq!(buf, all[..2]);
    let total = book
        .gate
        .exposure_adding_orders_into(MARKET, &book.host, &mut []);
    assert_eq!(total, Ok(3));
}

#[test]
fn an_unknown_position_is_an_error() {
    let mut book = Book::new(&[(1, 0)]);
    book.perp(1, 1, Side::Buy, 1);
    book.host.positions.clear();
    let result = book
        .gate
        .visit_exposure_adding_orders(MARKET, &book.host, |_| {});
    assert!(matches!(result, Err(RiskError::HostView(_))));
}

proptest! {
    /// After the reported orders are released, no subset of fills can add exposure, and the query
    /// reports nothing else. Every order reported against the position really did not fit.
    #[test]
    fn what_is_left_can_only_reduce(
        positions in prop::array::uniform3(-20..20_i64),
        orders in prop::collection::vec((0..3_u64, any::<bool>(), 1..12_u64), 0..25),
    ) {
        let accounts: Vec<(u64, i64)> = (0..3_u64).zip(positions).collect();
        let mut book = Book::new(&accounts);
        for (id, &(account, buy, qty)) in (1..).zip(&orders) {
            book.perp(id, account, if buy { Side::Buy } else { Side::Sell }, qty);
        }
        let reported = book.query();
        for o in &reported {
            book.gate.release(o.order_id);
        }
        prop_assert!(book.query().is_empty());

        for (account, position) in accounts {
            let account = AccountId(account);
            let left = |want_buy: bool| -> u64 {
                (1..)
                    .zip(&orders)
                    .filter(|(id, o)| {
                        o.0 == account.0
                            && o.1 == want_buy
                            && !reported.iter().any(|r| r.order_id.0 == *id)
                    })
                    .map(|(_, o)| o.2)
                    .sum()
            };
            let (adding, reducing) = if position > 0 {
                (left(true), left(false))
            } else {
                (left(false), left(true))
            };
            prop_assert_eq!(adding, 0);
            prop_assert!(reducing <= position.unsigned_abs());
            for r in reported.iter().filter(|r| r.account == account) {
                let against = match r.side {
                    Side::Buy => position < 0,
                    Side::Sell => position > 0,
                };
                prop_assert!(!against || reducing + r.remaining_lots > position.unsigned_abs());
            }
        }
    }
}
