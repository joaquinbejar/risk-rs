//! Chosen leverage (#269) and the open order limit (#273) on the same gate.

use risk_rs::prelude::*;

const ACCT: AccountId = AccountId(1);
const SCOPE: ScopeKey = ScopeKey::Account(ACCT);

fn lev(num: u64, den: u64) -> Leverage {
    Leverage::new(num, den).unwrap()
}

/// 25x up to `floor`, 15x above it, maintenance at half the initial rate.
fn table(floor: u128) -> LinearTierTable {
    let half = MarginRate::new(1, 2).unwrap();
    let tiers = [(0, 25), (floor, 15)]
        .into_iter()
        .map(|(floor, max)| {
            RationalMarginTier::from_max_leverage(floor, lev(max, 1), half).unwrap()
        })
        .collect();
    LinearTierTable::from_rational(tiers, 1).unwrap()
}

#[derive(Default)]
struct Host {
    collateral: i128,
    positions: Vec<PositionEntry>,
}

impl Host {
    fn new(collateral: i128) -> Self {
        Self {
            collateral,
            positions: Vec::new(),
        }
    }

    fn set(&mut self, inst: u64, lots: i64, mark: u128) {
        self.positions.retain(|p| p.instrument_id.0 != inst);
        if lots != 0 {
            self.positions.push(PositionEntry {
                instrument_id: InstrumentId(inst),
                kind: InstrumentKind::LinearFutureOrPerp,
                position_lots: lots,
                basis_quanta: 0,
                mark_price_ticks: mark,
                index_price_ticks: mark,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                tick_size: 1,
            });
        }
    }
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
    fn position_lots(&self, _: AccountId, inst: InstrumentId) -> Result<i64, RiskError> {
        Ok(self
            .positions
            .iter()
            .find(|p| p.instrument_id == inst)
            .map_or(0, |p| p.position_lots))
    }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> {
        Ok(&self.positions)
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

/// Leverage tiers together with a limit of 10 orders, 2 when they are protective.
fn gate() -> AdmissionGate {
    let (mut gate, _) = AdmissionGate::new(AdmissionGateConfig::default(), table(1_000)).unwrap();
    gate.hierarchy_mut()
        .set_scope_limits(
            SCOPE,
            ScopeLimits {
                aggregates: ScopeAggregateThresholds {
                    open_order_limit: Some(OpenOrderLimit {
                        limit: 10,
                        protective_threshold: Some(2),
                        reserved_slots: 0,
                    }),
                    ..ScopeAggregateThresholds::default()
                },
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    gate
}

fn ctx(inst: u64) -> RiskContext {
    RiskContext {
        venue: VenueId(1),
        account: ACCT,
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument: InstrumentId(inst),
    }
}

fn order(inst: u64, side: Side, qty: u64, limit: u128, mark: u128) -> NewOrderInput {
    NewOrderInput {
        instrument_id: InstrumentId(inst),
        kind: InstrumentKind::LinearFutureOrPerp,
        side,
        qty_lots: qty,
        limit_price_ticks: limit,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks: mark,
        index_price_ticks: mark,
        tick_size: 1,
        is_cancel: false,
        reduce_only: false,
        trigger: false,
    }
}

fn reserve(
    gate: &mut AdmissionGate,
    host: &Host,
    ord: &NewOrderInput,
) -> Result<AdmissionHold, RejectReason> {
    gate.reserve(
        &ctx(ord.instrument_id.0),
        ord,
        host,
        host,
        &ZeroFeeModel,
        None,
        None,
        TimestampNs(1),
    )
}

/// Decision on `ord` without keeping the hold.
fn probe(gate: &mut AdmissionGate, host: &Host, ord: &NewOrderInput) -> Result<(), RejectReason> {
    reserve(gate, host, ord).map(|hold| gate.rollback(hold))
}

fn rest(gate: &mut AdmissionGate, host: &Host, id: u64, ord: &NewOrderInput) {
    let hold = reserve(gate, host, ord).unwrap();
    gate.commit(hold, OrderId(id));
}

fn set(
    gate: &mut AdmissionGate,
    host: &Host,
    inst: u64,
    leverage: Option<Leverage>,
) -> Result<(), RejectReason> {
    gate.set_leverage(
        ACCT,
        InstrumentId(inst),
        leverage,
        host,
        &ZeroFeeModel,
        None,
    )
}

fn shape(side: Side, qty_lots: u64, trigger: bool) -> OrderShape {
    OrderShape {
        side,
        qty_lots,
        limit_price_ticks: 90,
        reduce_only: false,
        trigger,
    }
}

fn resize(
    gate: &mut AdmissionGate,
    host: &Host,
    id: u64,
    old: OrderShape,
    new: OrderShape,
) -> Result<AdmissionHold, RejectReason> {
    gate.resize(
        &ctx(1),
        OrderId(id),
        &old,
        &new,
        host,
        host,
        &ZeroFeeModel,
        None,
        None,
        TimestampNs(2),
    )
}

/// Long 5 with three resting buys of 2 at 25x. The mark then moves into the 15x tier.
fn above_the_maximum() -> (AdmissionGate, Host) {
    let mut gate = gate();
    let mut host = Host::new(1_000_000);
    host.set(1, 5, 90);
    set(&mut gate, &host, 1, Some(lev(25, 1))).unwrap();
    for id in 1..=3 {
        rest(&mut gate, &host, id, &order(1, Side::Buy, 2, 90, 90));
    }
    host.set(1, 5, 110);
    (gate, host)
}

#[test]
fn replacements_pass_both_checks_and_a_rejection_changes_nothing() {
    let (mut gate, host) = above_the_maximum();
    let ordinary = |qty| shape(Side::Buy, qty, false);
    let trigger = |qty| shape(Side::Buy, qty, true);

    for (new, reason) in [
        (ordinary(3), RejectReason::LeverageAboveMaximum),
        (trigger(1), RejectReason::ProtectiveOrderLimitExceeded),
        // Both checks fail: the order count goes first.
        (trigger(3), RejectReason::ProtectiveOrderLimitExceeded),
    ] {
        assert_eq!(
            resize(&mut gate, &host, 1, ordinary(2), new).unwrap_err(),
            reason
        );
        assert_eq!(gate.scope_orders().open_orders(SCOPE), 3);
        assert_eq!(gate.leverage(ACCT, InstrumentId(1)), Some(lev(25, 1)));
    }

    // A replacement that only shrinks the order does not add exposure.
    let hold = resize(&mut gate, &host, 1, ordinary(2), ordinary(1)).unwrap();
    gate.commit(hold, OrderId(1));
    gate.release(OrderId(3));
    let hold = resize(&mut gate, &host, 1, ordinary(1), trigger(1)).unwrap();
    gate.commit(hold, OrderId(1));
    assert_eq!(gate.scope_orders().open_orders(SCOPE), 2);

    // A new leverage keeps the slots and the class of the resting orders.
    set(&mut gate, &host, 1, Some(lev(15, 1))).unwrap();
    assert_eq!(gate.scope_orders().open_orders(SCOPE), 2);
    let hold = resize(&mut gate, &host, 1, trigger(1), trigger(3)).unwrap();
    gate.rollback(hold);
    assert_eq!(gate.scope_orders().open_orders(SCOPE), 2);
}

/// The flags of an order do not replace the check of its exposure: a second stop for the whole
/// position could open the other side, so the leverage has to be lowered first.
#[test]
fn a_second_full_size_stop_needs_an_allowed_leverage() {
    let mut gate = gate();
    let mut host = Host::new(1_000_000);
    host.set(1, 10, 90);
    set(&mut gate, &host, 1, Some(lev(25, 1))).unwrap();
    host.set(1, 10, 110);
    let stop = NewOrderInput {
        reduce_only: true,
        trigger: true,
        ..order(1, Side::Sell, 10, 110, 110)
    };
    rest(&mut gate, &host, 1, &stop);
    assert_eq!(
        probe(&mut gate, &host, &stop),
        Err(RejectReason::LeverageAboveMaximum)
    );
    set(&mut gate, &host, 1, Some(lev(15, 1))).unwrap();
    assert_eq!(probe(&mut gate, &host, &stop), Ok(()));
}
