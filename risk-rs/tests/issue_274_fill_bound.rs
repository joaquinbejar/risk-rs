//! Issue #274: the bound over partial fills against the enumeration of every fill.

mod issue_274_support;

use std::cell::Cell;

use issue_274_support::*;
use proptest::prelude::*;
use risk_rs::{
    AdmissionGate, InstrumentId, IsolatedFill, LinearMarginTier, LinearTierTable, LiquidationPrice,
    LiquidationPriceSource, LiquidationQuery, NewOrderInput, RejectReason, RiskError, ScopeKey,
    Side,
};

/// `(instrument, side, lots, price)`.
type Order = (u64, Side, u64, u128);

fn side() -> impl Strategy<Value = Side> {
    prop_oneof![Just(Side::Buy), Just(Side::Sell)]
}

fn orders(instruments: u64, count: usize) -> impl Strategy<Value = Vec<Order>> {
    let price = prop_oneof![Just(MARK), 700_u128..1_300];
    prop::collection::vec((1..=instruments, side(), 1_u64..5, price), 1..=count)
}

fn input(o: &Order) -> NewOrderInput {
    order(o.0, o.1, o.2, o.3)
}

/// Adverse distance to the mark of one lot.
fn lot_cost(o: &Order) -> i128 {
    let (price, mark) = (i128::try_from(o.3).unwrap(), i128::try_from(MARK).unwrap());
    match o.1 {
        Side::Buy => price - mark,
        Side::Sell => mark - price,
    }
    .max(0)
}

fn signed(o: &Order, lots: u64) -> i64 {
    let lots = i64::try_from(lots).unwrap();
    if o.1 == Side::Buy { lots } else { -lots }
}

/// Distance from the mark in basis points times the mark, negative beyond the price.
fn distance(answer: LiquidationPrice, lots: i64) -> i128 {
    match answer {
        LiquidationPrice::At(price) => {
            let gap = i128::try_from(MARK).unwrap() - i128::try_from(price).unwrap();
            gap * i128::from(lots.signum()) * 10_000
        }
        _ => i128::MAX,
    }
}

fn limit(bps: u32) -> i128 {
    i128::from(bps) * i128::try_from(MARK).unwrap()
}

/// Every combination of fills: lots of each order.
fn fills(orders: &[Order]) -> Vec<Vec<u64>> {
    orders.iter().fold(vec![vec![]], |all, o| {
        all.iter()
            .flat_map(|done| {
                (0..=o.2).map(move |lots| {
                    let mut next = done.clone();
                    next.push(lots);
                    next
                })
            })
            .collect()
    })
}

/// Shortest distance of any position in a cross bucket after these fills.
fn cross_distance(
    source: &Additive,
    equity: i128,
    held: &[i64],
    orders: &[Order],
    filled: &[u64],
) -> i128 {
    let mut lots = held.to_vec();
    let mut equity = equity;
    for (o, &n) in orders.iter().zip(filled) {
        lots[usize::try_from(o.0).unwrap() - 1] += signed(o, n);
        equity -= lot_cost(o) * i128::from(n);
    }
    let positions: Vec<_> = (1..).zip(lots).filter(|p| p.1 != 0).collect();
    (0..positions.len())
        .map(|i| distance(source.price(equity, &positions, i), positions[i].1))
        .min()
        .unwrap_or(i128::MAX)
}

fn is_reducing(held: i64, resting: &[Order], candidate: &Order) -> bool {
    let closing: u64 = resting
        .iter()
        .chain([candidate])
        .filter(|o| o.0 == candidate.0 && o.1 == candidate.1)
        .map(|o| o.2)
        .sum();
    signed(candidate, 1) * held.signum() < 0 && closing <= held.unsigned_abs()
}

/// Gate with these resting orders and then the limit, or `None` if their margin is not covered.
fn gate_with_orders(
    table: LinearTierTable,
    isolated: &[u64],
    host: &Host<'_>,
    resting: &[Order],
    bps: u32,
) -> Option<AdmissionGate> {
    let mut gate = gate_with(table, isolated, None);
    for (id, o) in (1..).zip(resting) {
        let hold = reserve(&mut gate, host, &input(o)).ok()?;
        gate.try_commit(hold, risk_rs::OrderId(id)).unwrap();
    }
    set_limit(&mut gate, ScopeKey::Global, Some(bps));
    Some(gate)
}

fn is_distance(reason: RejectReason) -> bool {
    matches!(
        reason,
        RejectReason::LiquidationTooClose | RejectReason::BeyondLiquidationPrice
    )
}

/// Notes what the gate was told.
struct Watched<'a> {
    source: &'a Additive,
    /// Number of resting orders: a state with the candidate lists one more.
    orders: usize,
    /// Shortest distance before the candidate, in the worst state of the resting orders.
    before: Cell<i128>,
}

impl<'a> Watched<'a> {
    fn new(source: &'a Additive, orders: usize) -> Self {
        Self {
            source,
            orders,
            before: Cell::new(i128::MAX),
        }
    }
}

impl LiquidationPriceSource for Watched<'_> {
    fn liquidation_price(
        &self,
        query: &LiquidationQuery<'_>,
    ) -> Result<LiquidationPrice, RiskError> {
        let answer = self.source.liquidation_price(query)?;
        if query.resting_orders.len() <= self.orders {
            let seen = distance(answer, query.positions[query.target].position_lots);
            self.before.set(self.before.get().min(seen));
        }
        Ok(answer)
    }
}

/// Checks a decision against the distances of every state, split by whether the candidate has
/// fills in it. `seen` is the distance before the candidate in the worst state of the resting
/// orders: a reduction may end below the limit only if it is not below `seen`. `alone` is the same
/// without the resting orders, which is the comparison that the gate uses when `seen` is already
/// beyond a liquidation price.
#[allow(clippy::too_many_arguments)]
fn check_decision(
    decision: Result<(), RejectReason>,
    reduces: bool,
    bps: u32,
    seen: i128,
    before: i128,
    after: i128,
    alone: impl FnOnce() -> (i128, i128),
) -> Result<(), TestCaseError> {
    if decision.is_err() {
        return Ok(());
    }
    if !reduces {
        prop_assert!(before.min(after) >= limit(bps), "{before} {after}");
    } else if seen >= 0 {
        prop_assert!(after >= limit(bps).min(seen), "{seen} {after}");
    } else {
        let (before, after) = alone();
        prop_assert!(
            before >= 0 && after >= limit(bps).min(before),
            "{before} {after}"
        );
    }
    Ok(())
}

fn tiers() -> impl Strategy<Value = Additive> {
    (0_i128..600, 0_i128..1_500, 1_i128..8)
        .prop_map(|(low, more, floor)| Additive(vec![(0, low), (floor * 1_000, low + more)]))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1_000))]

    #[test]
    fn a_cross_order_that_passes_is_far_enough_after_any_fills(
        source in tiers(),
        held in prop::collection::vec(-6_i64..=6, 2),
        resting in orders(2, 2),
        candidate in orders(2, 1),
        equity in 200_i128..12_000,
        bps in 0_u32..3_000,
    ) {
        let candidate = candidate[0];
        let watched = Watched::new(&source, resting.len());
        let mut host = Host::new(equity, Some(&watched));
        for (id, lots) in (1..).zip(&held).filter(|p| *p.1 != 0) {
            host = host.cross(id, *lots);
        }
        let table = LinearTierTable::flat(100, 50, 1).unwrap();
        let Some(mut gate) = gate_with_orders(table, &[], &host, &resting, bps) else {
            return Ok(());
        };
        let decision = decide(&mut gate, &host, &input(&candidate));
        let worst = |resting: &[Order]| {
            let mut all = resting.to_vec();
            all.push(candidate);
            let (mut before, mut after) = (i128::MAX, i128::MAX);
            for filled in fills(&all) {
                let d = cross_distance(&source, equity, &held, &all, &filled);
                let side = if *filled.last().unwrap() == 0 { &mut before } else { &mut after };
                *side = d.min(*side);
            }
            (before, after)
        };
        let (before, after) = worst(&resting);
        let position = held[usize::try_from(candidate.0).unwrap() - 1];
        let reduces = is_reducing(position, &resting, &candidate);
        check_decision(decision, reduces, bps, watched.before.get(), before, after, || worst(&[]))?;
    }

    // Without resting orders and with fills at the mark, the bound is the exact worst state.
    #[test]
    fn a_cross_order_is_not_rejected_without_a_bad_state(
        source in tiers(),
        held in prop::collection::vec(-6_i64..=6, 2),
        instrument in 1_u64..=2,
        side in side(),
        lots in 1_u64..9,
        equity in 200_i128..12_000,
        bps in 0_u32..3_000,
    ) {
        let candidate = (instrument, side, lots, MARK);
        let mut host = Host::new(equity, Some(&source));
        for (id, lots) in (1..).zip(&held).filter(|p| *p.1 != 0) {
            host = host.cross(id, *lots);
        }
        let mut gate = gate_with(LinearTierTable::flat(100, 50, 1).unwrap(), &[], Some(bps));
        let decision = decide(&mut gate, &host, &input(&candidate));
        if decision.is_err_and(is_distance) {
            let worst = fills(&[candidate])
                .iter()
                .map(|f| cross_distance(&source, equity, &held, &[candidate], f))
                .min()
                .unwrap();
            prop_assert!(worst < limit(bps));
        }
    }

    #[test]
    fn an_isolated_order_that_passes_is_far_enough_after_any_fills(
        source in tiers(),
        held in -6_i64..=6,
        balance_per_lot in 20_i128..600,
        resting in orders(1, 2),
        candidate in orders(1, 1),
        floor in 1_u128..9,
        leverage in any::<bool>(),
        // Hundredths of a percent that longs pay to shorts in each of three payments.
        rate in prop_oneof![Just(0_i64), -300_i64..300],
        bps in 0_u32..3_000,
    ) {
        let candidate = candidate[0];
        let balance = balance_per_lot * i128::from(held.unsigned_abs());
        let watched = Watched::new(&source, resting.len());
        let host = Host::new(1_000_000, Some(&watched)).isolate(1, held, balance);
        let tier = |floor_notional, im_bps| LinearMarginTier { floor_notional, im_bps, mm_bps: 10 };
        let table = LinearTierTable::new(vec![tier(0, 1_000), tier(floor * 1_000, 3_000)], 1).unwrap();
        let Some(mut gate) = gate_with_orders(table, &[1], &host, &resting, bps) else {
            return Ok(());
        };
        if leverage {
            let chosen = risk_rs::Leverage::from_integer(10).unwrap();
            gate.restore_leverage(ACCT, InstrumentId(1), Some(chosen));
        }
        // The reserve moves with the margin of each fill.
        set_funding(&mut gate, 1, rate, 1);
        let decision = decide(&mut gate, &host, &input(&candidate));
        let worst = |resting: &[Order]| {
            let mut all = resting.to_vec();
            all.push(candidate);
            let (before, after) = (Cell::new(i128::MAX), Cell::new(i128::MAX));
            let left: Vec<_> = all.iter().map(|o| o.2).collect();
            walk(&gate, &all, left, held, balance, false, &mut |lots, equity, filled| {
                // Each fill can round one quantum.
                let d = distance(source.price(equity + 5, &[(1, lots)], 0), lots);
                let side = if filled { &after } else { &before };
                side.set(side.get().min(d));
            });
            (before.get(), after.get())
        };
        let (before, after) = worst(&resting);
        let reduces = is_reducing(held, &resting, &candidate);
        check_decision(decision, reduces, bps, watched.before.get(), before, after, || worst(&[]))?;
    }
}

/// Visits every state that fills of one lot, in any order, can reach. The last order is the
/// candidate.
fn walk(
    gate: &AdmissionGate,
    orders: &[Order],
    left: Vec<u64>,
    lots: i64,
    equity: i128,
    filled: bool,
    visit: &mut dyn FnMut(i64, i128, bool),
) {
    if lots != 0 {
        visit(lots, equity, filled);
    }
    for (i, o) in orders.iter().enumerate().filter(|(i, _)| left[*i] > 0) {
        let closes = signed(o, 1) * lots < 0;
        let out = gate
            .settle_isolated_fill(
                ACCT,
                &IsolatedFill {
                    instrument_id: InstrumentId(1),
                    side: o.1,
                    qty_lots: 1,
                    price_ticks: o.3,
                    mark_price_ticks: MARK,
                    lot_size: 1,
                    contract_num: 1,
                    contract_den: 1,
                    position_lots: lots,
                    margin_quanta: equity,
                    realized_pnl_quanta: if closes { -lot_cost(o) } else { 0 },
                    fee_quanta: 0,
                },
            )
            .unwrap();
        // The unrealized loss of an opening fill is paid by the pool with its margin.
        let paid = if closes { 0 } else { lot_cost(o) };
        let mut left = left.clone();
        left[i] -= 1;
        walk(
            gate,
            orders,
            left,
            lots + signed(o, 1),
            out.margin_quanta - paid,
            filled || i == orders.len() - 1,
            visit,
        );
    }
}
