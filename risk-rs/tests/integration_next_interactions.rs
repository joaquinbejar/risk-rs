//! Interactions between reference price bands (#276), reduce-only causes (#277) and the open
//! interest limit (#279), and with chosen leverage (#269), collateral pools (#270) and open order
//! classes (#273).

use std::cell::RefCell;
use std::collections::BTreeMap;

use risk_rs::prelude::*;

const MAIN: PoolId = PoolId::DEFAULT;
const ALT: PoolId = PoolId(7);
const ONE: AccountId = AccountId(1);
const TWO: AccountId = AccountId(2);
/// Instruments of the default pool and of `ALT`.
const I_MAIN: InstrumentId = InstrumentId(1);
const I_ALT: InstrumentId = InstrumentId(2);
const ZERO: TimestampNs = TimestampNs(0);

struct Host {
    funds: BTreeMap<(AccountId, PoolId), i128>,
    positions: BTreeMap<(AccountId, PoolId), Vec<PositionEntry>>,
    asked: RefCell<Vec<(AccountId, InstrumentId)>>,
}

impl Host {
    fn new(funds: i128) -> Self {
        let keys = [(ONE, MAIN), (ONE, ALT), (TWO, MAIN), (TWO, ALT)];
        Self {
            funds: keys.into_iter().map(|k| (k, funds)).collect(),
            positions: BTreeMap::new(),
            asked: RefCell::default(),
        }
    }

    fn set(&mut self, account: AccountId, pool: PoolId, instrument: InstrumentId, lots: i64) {
        let entries = self.positions.entry((account, pool)).or_default();
        entries.retain(|p| p.instrument_id != instrument);
        if lots != 0 {
            entries.push(PositionEntry {
                instrument_id: instrument,
                kind: InstrumentKind::LinearFutureOrPerp,
                position_lots: lots,
                basis_quanta: 0,
                mark_price_ticks: 100,
                index_price_ticks: 100,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                tick_size: 1,
            });
        }
    }
}

impl AccountExposureView for Host {
    fn cash_quanta(&self, account: AccountId) -> Result<i128, RiskError> {
        self.pool_cash_quanta(account, MAIN)
    }
    fn collateral_quanta(&self, account: AccountId) -> Result<i128, RiskError> {
        self.pool_cash_quanta(account, MAIN)
    }
    fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn position_lots(&self, account: AccountId, i: InstrumentId) -> Result<i64, RiskError> {
        self.asked.borrow_mut().push((account, i));
        Ok(self
            .positions
            .iter()
            .filter(|((owner, _), _)| *owner == account)
            .flat_map(|(_, entries)| entries)
            .filter(|p| p.instrument_id == i)
            .map(|p| p.position_lots)
            .sum())
    }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn open_positions(&self, account: AccountId) -> Result<&[PositionEntry], RiskError> {
        self.pool_open_positions(account, MAIN)
    }
    fn pool_cash_quanta(&self, account: AccountId, pool: PoolId) -> Result<i128, RiskError> {
        Ok(self.funds[&(account, pool)])
    }
    fn pool_collateral_quanta(&self, account: AccountId, pool: PoolId) -> Result<i128, RiskError> {
        self.pool_cash_quanta(account, pool)
    }
    fn pool_open_positions(
        &self,
        account: AccountId,
        pool: PoolId,
    ) -> Result<&[PositionEntry], RiskError> {
        Ok(self
            .positions
            .get(&(account, pool))
            .map_or(&[], Vec::as_slice))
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
        Ok(Some(1_000))
    }
}

struct Desk {
    gate: AdmissionGate,
    host: Host,
    quote: Option<ReferenceQuote>,
    now: u64,
}

impl Desk {
    fn new(config: AdmissionGateConfig, tiers: LinearTierTable) -> Self {
        Self {
            gate: AdmissionGate::new(config, tiers).unwrap().0,
            host: Host::new(1_000_000_000),
            quote: None,
            now: 0,
        }
    }

    fn plain() -> Self {
        Self::new(AdmissionGateConfig::default(), flat())
    }

    /// Desk with `I_MAIN` in the default pool and `I_ALT` in a pool of another asset.
    fn pooled(config: AdmissionGateConfig) -> Self {
        let mut desk = Self::new(config, flat());
        let pool = CollateralPool {
            id: ALT,
            asset: AssetId(9),
            cash_quantum: 1,
        };
        desk.gate.register_collateral_pool(pool, flat()).unwrap();
        desk.gate.assign_instrument_pool(I_MAIN, MAIN).unwrap();
        desk.gate.assign_instrument_pool(I_ALT, ALT).unwrap();
        desk
    }

    fn reserve(
        &mut self,
        account: AccountId,
        order: &NewOrderInput,
    ) -> Result<AdmissionHold, RejectReason> {
        self.gate.reserve(
            &ctx(account, order.instrument_id),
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

    fn resize(
        &mut self,
        id: u64,
        old: &NewOrderInput,
        new: &NewOrderInput,
    ) -> Result<AdmissionHold, RejectReason> {
        self.gate.resize(
            &ctx(ONE, old.instrument_id),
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

    fn set_leverage(&mut self, leverage: Option<Leverage>) -> Result<(), RejectReason> {
        self.gate
            .set_leverage(ONE, I_MAIN, leverage, &self.host, &ZeroFeeModel, None)
    }

    fn cap(&mut self, instrument: InstrumentId, unit: OpenInterestUnit, room: u128, time: u64) {
        let config = OpenInterestConfig {
            unit,
            source: OpenInterestSource::ConservativeEstimate,
            max_data_age_ns: 1_000,
        };
        self.gate.set_open_interest_limit(instrument, Some(config));
        let data = OpenInterestData {
            open_interest: 500,
            cap: 500 + room,
            timestamp: TimestampNs(time),
        };
        assert!(self.gate.update_open_interest(instrument, data).unwrap());
    }

    fn usage(&self, instrument: InstrumentId, account: Option<AccountId>) -> (u128, u128) {
        let usage = self.gate.open_interest_usage(instrument, account).unwrap();
        (usage.resting_lots, usage.unconfirmed_fill_lots)
    }

    fn cause(&mut self, instrument: InstrumentId, cause: ReduceOnlyCause, active: bool) {
        let gate = self.gate.hierarchy_mut();
        let changed = if active {
            gate.set_reduce_only_cause(instrument, cause)
        } else {
            gate.clear_reduce_only_cause(instrument, cause)
        };
        assert!(changed.unwrap());
    }

    fn limits(&mut self, limits: ScopeLimits) {
        self.gate
            .hierarchy_mut()
            .set_scope_limits(ScopeKey::Global, limits)
            .unwrap();
    }

    fn adding(&self, instrument: InstrumentId) -> Vec<(u64, u64)> {
        let mut found = Vec::new();
        self.host.asked.borrow_mut().clear();
        self.gate
            .visit_exposure_adding_orders(instrument, &self.host, |o| {
                found.push((o.account.0, o.order_id.0));
            })
            .unwrap();
        found.sort_unstable();
        found
    }
}

fn flat() -> LinearTierTable {
    LinearTierTable::flat(1_000, 500, 1).unwrap()
}

fn lev(num: u64) -> Option<Leverage> {
    Some(Leverage::new(num, 1).unwrap())
}

fn ctx(account: AccountId, instrument: InstrumentId) -> RiskContext {
    RiskContext {
        venue: VenueId(1),
        account,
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

fn shape(order: &NewOrderInput) -> OrderShape {
    OrderShape {
        side: order.side,
        qty_lots: order.qty_lots,
        limit_price_ticks: order.limit_price_ticks,
        reduce_only: order.reduce_only,
        trigger: order.trigger,
    }
}

fn oracle_quote(price_ticks: u128) -> ReferenceQuote {
    ReferenceQuote {
        index_ticks: 100,
        oracle_price: Some(TimedPrice {
            price_ticks,
            timestamp: ZERO,
        }),
        ..ReferenceQuote::default()
    }
}

fn oracle_limits(adverse_bps: u32) -> ScopeLimits {
    ScopeLimits {
        reference_prices: ReferencePriceLimits {
            oracle_band: PriceBand::one_sided(adverse_bps),
            ..ReferencePriceLimits::default()
        },
        ..ScopeLimits::default()
    }
}

/// The admission path skips the evaluation of a rule without limits. Each of the two new parts of
/// a rule must be enough to keep it, alone and after the other one is removed.
#[test]
fn a_rule_with_only_bands_or_only_a_market_state_is_not_skipped() {
    let mut desk = Desk::plain();
    desk.quote = Some(oracle_quote(90));
    let buy = order(I_MAIN, Side::Buy, 1);
    const BAND: Result<(), RejectReason> = Err(RejectReason::OracleBandExceeded);
    const EXPIRED: Result<(), RejectReason> = Err(RejectReason::ReduceOnlyRulesExpired);

    assert_eq!(desk.probe(ONE, &buy), Ok(()));
    desk.limits(oracle_limits(500));
    assert_eq!(desk.probe(ONE, &buy), BAND);

    // An expiry in the future changes nothing until its time, without another call.
    desk.gate
        .hierarchy_mut()
        .set_market_rules_expiry(I_MAIN, Some(TimestampNs(10)));
    assert_eq!(desk.probe(ONE, &buy), BAND);
    desk.now = 10;
    assert_eq!(desk.probe(ONE, &buy), EXPIRED);

    desk.limits(ScopeLimits::default());
    assert_eq!(desk.probe(ONE, &buy), EXPIRED);
    desk.now = 9;
    assert_eq!(desk.probe(ONE, &buy), Ok(()));
    desk.now = 10;
    assert_eq!(desk.probe(ONE, &buy), EXPIRED);

    desk.limits(oracle_limits(500));
    desk.gate
        .hierarchy_mut()
        .set_market_rules_expiry(I_MAIN, None);
    assert_eq!(desk.probe(ONE, &buy), BAND);
    desk.limits(ScopeLimits::default());
    assert_eq!(desk.probe(ONE, &buy), Ok(()));
}

/// Every limit fails at once; each step repairs the one that was reported and nothing else.
#[test]
fn simultaneous_failures_are_reported_in_a_fixed_order() {
    use RejectReason as R;

    let tier = |floor_notional, im_bps| LinearMarginTier {
        floor_notional,
        im_bps,
        mm_bps: 500,
    };
    let tiers = LinearTierTable::new(vec![tier(0, 1_000), tier(5_000, 2_000)], 1).unwrap();
    let mut desk = Desk::new(AdmissionGateConfig::default(), tiers);
    desk.host = Host::new(500);
    desk.now = 1_000;
    desk.place(ONE, 1, &order(I_MAIN, Side::Buy, 1));
    desk.set_leverage(lev(10)).unwrap();
    desk.cap(I_MAIN, OpenInterestUnit::Lots, 50, 2_000);
    for cause in [
        ReduceOnlyCause::SessionClosed,
        ReduceOnlyCause::VenueNotice,
        ReduceOnlyCause::HostDefined,
    ] {
        desk.cause(I_MAIN, cause, true);
    }
    desk.gate
        .hierarchy_mut()
        .set_market_rules_expiry(I_MAIN, Some(TimestampNs(1_000)));

    let mut limits = ScopeLimits {
        kill_switch: KillSwitchMode::Halted,
        max_order_qty: Some(10),
        max_order_notional: Some(1_000),
        price_band_bps: Some(500),
        restricted: true,
        reference_prices: ReferencePriceLimits {
            oracle_band: PriceBand::two_sided(500),
            mark_band: PriceBand::two_sided(500),
            mark_oracle_band_bps: Some(500),
            max_oracle_age_ns: Some(10),
            max_mark_age_ns: Some(10),
        },
        aggregates: ScopeAggregateThresholds {
            max_open_orders: Some(1),
            max_position_abs: Some(5),
            max_gross_notional: Some(5_000),
            max_net_notional: Some(5_000),
            max_leverage_bps: Some(10_000),
            open_order_limit: Some(OpenOrderLimit {
                limit: 1,
                ..OpenOrderLimit::default()
            }),
        },
        ..ScopeLimits::default()
    };
    let big = order(I_MAIN, Side::Buy, 100);
    let price = |price_ticks, timestamp| {
        Some(TimedPrice {
            price_ticks,
            timestamp: TimestampNs(timestamp),
        })
    };
    let mut quote = ReferenceQuote {
        index_ticks: 90,
        timestamp: TimestampNs(1_000),
        ..ReferenceQuote::default()
    };

    macro_rules! reports {
        ($reason:expr) => {
            desk.limits(limits);
            assert_eq!(desk.probe(ONE, &big), Err($reason));
        };
    }

    reports!(R::InstrumentRestricted);
    limits.restricted = false;
    reports!(R::KillSwitchHalted);
    limits.kill_switch = KillSwitchMode::ReduceOnly;
    reports!(R::ReduceOnlyRequired);
    limits.kill_switch = KillSwitchMode::Active;
    reports!(R::ReduceOnlySessionClosed);
    desk.cause(I_MAIN, ReduceOnlyCause::SessionClosed, false);
    reports!(R::ReduceOnlyVenueNotice);
    desk.cause(I_MAIN, ReduceOnlyCause::VenueNotice, false);
    reports!(R::ReduceOnlyRulesExpired);
    desk.gate
        .hierarchy_mut()
        .set_market_rules_expiry(I_MAIN, None);
    reports!(R::ReduceOnlyHostDefined);
    desk.cause(I_MAIN, ReduceOnlyCause::HostDefined, false);
    reports!(R::OrderQtyExceeded);
    limits.max_order_qty = None;
    reports!(R::OrderNotionalExceeded);
    limits.max_order_notional = None;

    reports!(R::StaleMarketData);
    desk.quote = Some(quote);
    reports!(R::PriceBandExceeded);
    limits.price_band_bps = None;
    reports!(R::OraclePriceMissing);
    quote.oracle_price = price(90, 1_001);
    desk.quote = Some(quote);
    reports!(R::MarkPriceMissing);
    quote.mark_price = price(80, 1_001);
    desk.quote = Some(quote);
    reports!(R::LookAheadOraclePrice);
    quote.oracle_price = price(90, 900);
    desk.quote = Some(quote);
    reports!(R::LookAheadMarkPrice);
    quote.mark_price = price(80, 900);
    desk.quote = Some(quote);
    reports!(R::StaleOraclePrice);
    quote.oracle_price = price(90, 1_000);
    desk.quote = Some(quote);
    reports!(R::StaleMarkPrice);
    quote.mark_price = price(80, 1_000);
    desk.quote = Some(quote);
    reports!(R::MarkOracleBandExceeded);
    limits.reference_prices.mark_oracle_band_bps = None;
    reports!(R::OracleBandExceeded);
    quote.oracle_price = price(100, 1_000);
    desk.quote = Some(quote);
    reports!(R::MarkBandExceeded);
    quote.mark_price = price(100, 1_000);
    desk.quote = Some(quote);

    reports!(R::MaxOpenOrdersExceeded);
    limits.aggregates.max_open_orders = None;
    reports!(R::OpenOrderLimitExceeded);
    limits.aggregates.open_order_limit = None;
    reports!(R::PositionLimitExceeded);
    limits.aggregates.max_position_abs = None;
    reports!(R::GrossNotionalExceeded);
    limits.aggregates.max_gross_notional = None;
    reports!(R::LeverageExceeded);
    limits.aggregates.max_leverage_bps = None;
    reports!(R::NetNotionalExceeded);
    limits.aggregates.max_net_notional = None;

    reports!(R::LeverageAboveMaximum);
    desk.set_leverage(None).unwrap();
    reports!(R::InsufficientCollateral);
    desk.host = Host::new(1_000_000_000);
    reports!(R::OpenInterestDataFromFuture);
    desk.gate.clear_open_interest_data(I_MAIN).unwrap();
    reports!(R::OpenInterestDataUnavailable);
    desk.cap(I_MAIN, OpenInterestUnit::Lots, 100, 1_000);
    reports!(R::OpenInterestCapExceeded);
    desk.cap(I_MAIN, OpenInterestUnit::Lots, 101, 1_000);
    desk.limits(limits);
    assert_eq!(desk.probe(ONE, &big), Ok(()));
}

/// A replacement that changes class meets the causes first, then the open order limit, and the
/// open interest data only if it opens something.
#[test]
fn a_class_change_meets_causes_order_slots_and_open_interest_in_that_order() {
    let mut desk = Desk::plain();
    desk.host.set(ONE, MAIN, I_MAIN, 10);
    let sell = order(I_MAIN, Side::Sell, 5);
    desk.place(ONE, 1, &sell);
    desk.place(ONE, 2, &order(I_MAIN, Side::Sell, 1));
    // The limit has no data, so it refuses whatever opens.
    desk.cap(I_MAIN, OpenInterestUnit::Lots, 0, 0);
    desk.gate.clear_open_interest_data(I_MAIN).unwrap();
    desk.cause(I_MAIN, ReduceOnlyCause::SessionClosed, true);
    let slots = |protective_threshold| ScopeLimits {
        aggregates: ScopeAggregateThresholds {
            open_order_limit: Some(OpenOrderLimit {
                limit: 10,
                protective_threshold: Some(protective_threshold),
                reserved_slots: 0,
            }),
            ..ScopeAggregateThresholds::default()
        },
        ..ScopeLimits::default()
    };
    let trigger = |qty_lots| NewOrderInput {
        trigger: true,
        qty_lots,
        ..sell
    };

    desk.limits(slots(1));
    assert_eq!(
        desk.resize(1, &sell, &trigger(10)).unwrap_err(),
        RejectReason::ReduceOnlySessionClosed
    );
    assert_eq!(
        desk.resize(1, &sell, &trigger(5)).unwrap_err(),
        RejectReason::ProtectiveOrderLimitExceeded
    );
    desk.cause(I_MAIN, ReduceOnlyCause::SessionClosed, false);
    assert_eq!(
        desk.resize(1, &sell, &trigger(10)).unwrap_err(),
        RejectReason::ProtectiveOrderLimitExceeded
    );
    desk.limits(slots(2));
    assert_eq!(
        desk.resize(1, &sell, &trigger(10)).unwrap_err(),
        RejectReason::OpenInterestDataUnavailable
    );

    // The same size opens nothing: it passes without data and with the market closed.
    desk.cause(I_MAIN, ReduceOnlyCause::SessionClosed, true);
    let hold = desk.resize(1, &sell, &trigger(5)).unwrap();
    desk.gate.try_commit(hold, OrderId(1)).unwrap();
    assert_eq!(desk.usage(I_MAIN, None), (0, 0));
}

/// A change of leverage is not an order: a cause does not stop it, and it keeps the capacity that
/// the orders and the fills of the line use.
#[test]
fn a_change_of_leverage_keeps_the_open_interest_in_use_and_ignores_causes() {
    let mut desk = Desk::plain();
    desk.cap(I_MAIN, OpenInterestUnit::Lots, 12, 0);
    desk.place(ONE, 1, &order(I_MAIN, Side::Buy, 10));
    desk.cause(I_MAIN, ReduceOnlyCause::VenueNotice, true);

    desk.set_leverage(lev(2)).unwrap();
    assert_eq!(desk.usage(I_MAIN, None), (10, 0));
    desk.gate.on_fill_at(OrderId(1), 4, 0, 0, TimestampNs(5));
    desk.host.set(ONE, MAIN, I_MAIN, 4);
    desk.set_leverage(lev(3)).unwrap();
    assert_eq!(desk.usage(I_MAIN, None), (6, 4));
    desk.set_leverage(None).unwrap();
    assert_eq!(desk.usage(I_MAIN, None), (6, 4));

    let buy = |qty| order(I_MAIN, Side::Buy, qty);
    assert_eq!(
        desk.probe(ONE, &buy(2)),
        Err(RejectReason::ReduceOnlyVenueNotice)
    );
    desk.cause(I_MAIN, ReduceOnlyCause::VenueNotice, false);
    assert_eq!(
        desk.probe(ONE, &buy(3)),
        Err(RejectReason::OpenInterestCapExceeded)
    );
    assert_eq!(desk.probe(ONE, &buy(2)), Ok(()));
}

/// The limit belongs to the instrument. It adds the accounts of its pool, leaves the other pools
/// out, and keeps the position when a replacement recycles the line of the order.
#[test]
fn open_interest_is_kept_per_instrument_with_several_pools() {
    let mut desk = Desk::pooled(AdmissionGateConfig::default());
    desk.cap(I_ALT, OpenInterestUnit::Lots, 10, 0);
    desk.host.set(ONE, ALT, I_ALT, -4);
    desk.host.set(ONE, MAIN, I_MAIN, 9);

    desk.place(ONE, 1, &order(I_MAIN, Side::Buy, 50));
    desk.place(ONE, 2, &order(I_ALT, Side::Buy, 4));
    desk.place(TWO, 3, &order(I_ALT, Side::Buy, 7));
    assert_eq!(desk.usage(I_ALT, Some(ONE)), (0, 0));
    assert_eq!(desk.usage(I_ALT, Some(TWO)), (7, 0));
    assert_eq!(
        desk.probe(ONE, &order(I_ALT, Side::Buy, 4)),
        Err(RejectReason::OpenInterestCapExceeded)
    );
    assert_eq!(desk.probe(ONE, &order(I_ALT, Side::Buy, 3)), Ok(()));

    // The only order of the line is replaced under a new ID.
    let old = order(I_ALT, Side::Buy, 4);
    let hold = desk
        .resize(
            2,
            &old,
            &NewOrderInput {
                limit_price_ticks: 99,
                ..old
            },
        )
        .unwrap();
    desk.gate.try_commit(hold, OrderId(20)).unwrap();
    assert_eq!(desk.usage(I_ALT, None), (7, 0));
    desk.gate.on_fill_at(OrderId(20), 4, 0, 0, TimestampNs(5));
    assert_eq!(desk.usage(I_ALT, None), (7, 0));
}

/// Fills that the data does not include yet still count after the instrument changes pool.
#[test]
fn unconfirmed_fills_follow_the_instrument_to_another_pool() {
    let mut desk = Desk::pooled(AdmissionGateConfig::default());
    desk.cap(I_MAIN, OpenInterestUnit::Lots, 15, 0);
    desk.place(ONE, 1, &order(I_MAIN, Side::Buy, 10));
    desk.gate.on_fill_at(OrderId(1), 10, 0, 0, TimestampNs(5));
    desk.gate.release(OrderId(1));
    desk.host.set(ONE, MAIN, I_MAIN, 10);
    desk.place(ONE, 2, &order(I_MAIN, Side::Sell, 10));
    desk.gate.on_fill_at(OrderId(2), 10, 0, 0, TimestampNs(6));
    desk.gate.release(OrderId(2));
    desk.host.set(ONE, MAIN, I_MAIN, 0);

    desk.gate
        .change_instrument_pool(I_MAIN, ALT, &[ONE], &desk.host)
        .unwrap();
    assert_eq!(desk.usage(I_MAIN, None), (0, 10));
    desk.now = 7;
    assert_eq!(
        desk.probe(ONE, &order(I_MAIN, Side::Buy, 6)),
        Err(RejectReason::OpenInterestCapExceeded)
    );
    desk.place(ONE, 3, &order(I_MAIN, Side::Buy, 5));
    assert_eq!(desk.usage(I_MAIN, Some(ONE)), (5, 10));
    desk.cap(I_MAIN, OpenInterestUnit::Lots, 15, 7);
    assert_eq!(desk.usage(I_MAIN, None), (5, 0));
}

/// The query asks for the position of the instrument itself, once per account with orders, also
/// when the account has the opposite position in another pool or the instrument changed pool.
#[test]
fn the_exposure_query_uses_the_position_of_the_pool_of_the_instrument() {
    let mut desk = Desk::pooled(AdmissionGateConfig::default());
    desk.host.set(ONE, MAIN, I_MAIN, -5);
    desk.host.set(ONE, ALT, I_ALT, 5);
    desk.host.set(TWO, ALT, I_ALT, -5);
    desk.place(ONE, 1, &order(I_MAIN, Side::Sell, 5));
    desk.place(ONE, 2, &order(I_ALT, Side::Sell, 5));
    desk.place(TWO, 3, &order(I_ALT, Side::Sell, 5));

    assert_eq!(desk.adding(I_MAIN), [(1, 1)]);
    assert_eq!(*desk.host.asked.borrow(), [(ONE, I_MAIN)]);
    assert_eq!(desk.adding(I_ALT), [(2, 3)]);
    let mut asked = desk.host.asked.borrow().clone();
    asked.sort_unstable();
    assert_eq!(asked, [(ONE, I_ALT), (TWO, I_ALT)]);

    desk.gate.release(OrderId(1));
    desk.host.set(ONE, MAIN, I_MAIN, 0);
    desk.gate
        .change_instrument_pool(I_MAIN, ALT, &[ONE], &desk.host)
        .unwrap();
    desk.host.set(ONE, ALT, I_MAIN, 5);
    desk.place(ONE, 4, &order(I_MAIN, Side::Sell, 5));
    assert!(desk.adding(I_MAIN).is_empty());
    assert_eq!(*desk.host.asked.borrow(), [(ONE, I_MAIN)]);
}

/// The exemption of `AllowInReduceOnly` follows the cause of the instrument and the cash of its
/// own pool.
#[test]
fn a_cause_exempts_buybacks_only_on_its_instrument_and_pool() {
    let mut desk = Desk::pooled(AdmissionGateConfig {
        option_buyback_policy: OptionBuybackPolicy::StrictCash(
            StrictCashDefaultPolicy::AllowInReduceOnly,
        ),
        ..AdmissionGateConfig::default()
    });
    for (pool, instrument) in [(MAIN, I_MAIN), (ALT, I_ALT)] {
        desk.host.set(ONE, pool, instrument, -10);
        desk.host.positions.get_mut(&(ONE, pool)).unwrap()[0].kind = InstrumentKind::Option;
    }
    let buyback = |instrument| NewOrderInput {
        kind: InstrumentKind::Option,
        ..order(instrument, Side::Buy, 2)
    };
    const NO_CASH: Result<(), RejectReason> = Err(RejectReason::InsufficientCash);

    desk.host.funds.insert((ONE, ALT), 0);
    assert_eq!(desk.probe(ONE, &buyback(I_MAIN)), Ok(()));
    assert_eq!(desk.probe(ONE, &buyback(I_ALT)), NO_CASH);
    desk.cause(I_MAIN, ReduceOnlyCause::SessionClosed, true);
    assert_eq!(desk.probe(ONE, &buyback(I_ALT)), NO_CASH);
    desk.gate
        .hierarchy_mut()
        .set_market_rules_expiry(I_ALT, Some(TimestampNs(3)));
    assert_eq!(desk.probe(ONE, &buyback(I_ALT)), NO_CASH);
    desk.now = 3;
    assert_eq!(desk.probe(ONE, &buyback(I_ALT)), Ok(()));
}

/// The valuation of a pool converts amounts for the scope limits. It changes neither the price
/// bands nor the notional of the open interest limit, which is in the quote unit.
#[test]
fn a_pool_valuation_changes_neither_price_bands_nor_open_interest() {
    let mut desk = Desk::pooled(AdmissionGateConfig::default());
    desk.cap(I_ALT, OpenInterestUnit::Notional, 1_000, 0);
    desk.limits(oracle_limits(500));
    for valuation in [
        None,
        Some(PoolValuation {
            numerator: 7,
            denominator: 2,
        }),
    ] {
        desk.gate.set_pool_valuation(ALT, valuation).unwrap();
        desk.quote = Some(oracle_quote(95));
        assert_eq!(
            desk.probe(ONE, &order(I_ALT, Side::Buy, 10)),
            Err(RejectReason::OracleBandExceeded)
        );
        desk.quote = Some(oracle_quote(96));
        assert_eq!(desk.probe(ONE, &order(I_ALT, Side::Buy, 10)), Ok(()));
        assert_eq!(
            desk.probe(ONE, &order(I_ALT, Side::Buy, 11)),
            Err(RejectReason::OpenInterestCapExceeded)
        );
    }
}

/// Both new parts of the saved gate are read back together, and data without either is accepted.
#[cfg(feature = "serde")]
#[test]
fn a_saved_gate_keeps_bands_and_causes_together() {
    let mut gate = HierarchicalGate::new();
    gate.set_scope_limits(ScopeKey::Instrument(I_MAIN), oracle_limits(500))
        .unwrap();
    gate.set_reduce_only_cause(I_ALT, ReduceOnlyCause::VenueNotice)
        .unwrap();
    gate.set_market_rules_expiry(I_MAIN, Some(TimestampNs(10)));
    let saved = serde_json::to_value(&gate).unwrap();
    let restored: HierarchicalGate = serde_json::from_value(saved.clone()).unwrap();
    assert_eq!(restored, gate);
    assert_eq!(serde_json::to_value(&restored).unwrap(), saved);

    fn strip(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(map) => {
                map.remove("reference_prices");
                map.remove("market_states");
                map.values_mut().for_each(strip);
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    let mut old = serde_json::to_value(HierarchicalGate::new()).unwrap();
    strip(&mut old);
    let old: HierarchicalGate = serde_json::from_value(old).unwrap();
    assert_eq!(old, HierarchicalGate::new());
}
