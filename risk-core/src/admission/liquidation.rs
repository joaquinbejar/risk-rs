//! Minimum distance to liquidation, checked by [`AdmissionGate`] with prices from the host.
//!
//! # What is checked
//!
//! Every position that shares collateral with the order: the whole cross bucket, or the isolated
//! position and, when its orders take margin from the pool, also the cross bucket of that pool.
//! A position that only exists after a fill counts too.
//!
//! # Worst fills
//!
//! The price of each position `T` is asked for one state that is at least as bad as any subset of
//! partial fills of the order, the resting orders and the holds. Write, at a price `p` of `T` that
//! is `r` away from the mark on the losing side, with notional per lot `k`:
//!
//! `G(p) = equity - |T| k r - maintenance(all positions) - closing fee`
//!
//! `T` is at least `r` away from liquidation when `G(p) >= 0`. Under the conditions of
//! [`LiquidationPriceSource`], for every `r >= 0`:
//!
//! 1. `G` does not rise with the size of `T` or of any other position, nor with the cost of a fill
//!    (its adverse distance to the mark plus its fee; gains are not credited).
//! 2. Maintenance is convex in size, so `G` is concave in the filled lots of any order.
//!
//! **Cross.** By 1, the worst state has every other position at its largest size, `T` with all the
//! orders that enlarge it, and the cost of every order. An order that shrinks `T` by `q` lots gives
//! back at least `q k r`, so at the limit only the part of its cost above that is charged. If the
//! orders can take `T` to both sides, both are asked.
//!
//! **Isolated.** Opened lots bring their initial margin, with their funding reserve, and closed
//! lots release margin in proportion, as in [`AdmissionGate::settle_isolated_fill`]. With `x` lots
//! left of the position and `b` opened, `G` is concave over the rectangle of reachable `(x, b)`, except where `x + b` crosses a
//! tier of the initial margin of the pool. Its minimum is then at a corner or where an edge
//! crosses a tier, and those points are asked. The margin released by closed lots pays for their
//! cost; what is left of it at the limit is charged to every point, and then the smallest
//! positions are asked too. A small fill counts: an order does not repair a position that is
//! already too close.
//!
//! **Reductions.** They pass below the limit when no position ends closer than before. Both states
//! have the same resting orders, now with their whole cost. By 2, a partial fill of the order is
//! never worse than the worse of both states. So the order never makes the worst case shorter; with
//! only some of the resting orders filled, the distance can still change in either direction, always
//! within that worst case. If the state before the order is already beyond a liquidation price, the
//! resting orders could do that by themselves, and the comparison uses the positions as they are
//! now. A position that is beyond it already does not pass, even if the order would bring it back.
//!
//! The bounds are exact up to one cash quantum of rounding.
//!
//! # Cost
//!
//! One call per position and state: one state for orders that add risk, and two, before and after
//! the order, for reductions. Positions with orders that can flip them count twice. An isolated
//! position has a few points instead of one, plus those of the crossed tiers. Building the states
//! visits every order of the bucket. Nothing is allocated once the buffers are warm.

use super::config::ceil_scale_i128;
use super::gate::AdmissionGate;
use crate::incremental::{FundingTerms, InstrumentLeverage, RationalMarginTier};
use crate::traits::{
    AccountExposureView, FeeModel, LiquidationPrice, LiquidationPriceSource, LiquidationQuery,
    RestingOrderExposure, quantize_fee_quanta,
};
use crate::types::{
    AccountId, CollateralPool, FeeTreatment, InstrumentId, InstrumentKind, MarginBucket,
    NewOrderInput, OrderId, PositionEntry, RejectReason, Side,
};

const OVERFLOW: RejectReason = RejectReason::ArithmeticOverflow;

/// Position of a bucket with the totals of its orders.
#[derive(Debug, Clone, Copy)]
struct Line {
    entry: PositionEntry,
    buys: u64,
    sells: u64,
    buy_cost: i128,
    sell_cost: i128,
    /// Cost that remains at the limit when the order shrinks the position.
    buy_excess: i128,
    sell_excess: i128,
}

impl Line {
    const fn new(entry: PositionEntry) -> Self {
        Self {
            entry,
            buys: 0,
            sells: 0,
            buy_cost: 0,
            sell_cost: 0,
            buy_excess: 0,
            sell_excess: 0,
        }
    }

    const fn without_orders(&self) -> Self {
        Self::new(self.entry)
    }

    fn cost(&self) -> Result<i128, RejectReason> {
        add(self.buy_cost, self.sell_cost)
    }

    /// Lots after every buy and after every sell.
    fn ends(&self) -> Result<(i64, i64), RejectReason> {
        let held = i128::from(self.entry.position_lots);
        let long = i64::try_from(held + i128::from(self.buys)).map_err(|_| OVERFLOW)?;
        let short = i64::try_from(held - i128::from(self.sells)).map_err(|_| OVERFLOW)?;
        Ok((long, short))
    }

    /// The end with the largest size.
    fn worst(&self) -> Result<i64, RejectReason> {
        let (long, short) = self.ends()?;
        Ok(if long.unsigned_abs() >= short.unsigned_abs() {
            long
        } else {
            short
        })
    }

    fn with_lots(&self, lots: i64) -> PositionEntry {
        PositionEntry {
            position_lots: lots,
            ..self.entry
        }
    }
}

/// Reusable buffers of the check.
#[derive(Debug, Default)]
pub(super) struct LiquidationScratch {
    lines: Vec<Line>,
    before: Vec<PositionEntry>,
    after: Vec<PositionEntry>,
}

impl LiquidationScratch {
    pub(super) fn with_capacity(lines: usize) -> Self {
        Self {
            lines: Vec::with_capacity(lines),
            before: Vec::with_capacity(lines),
            // One more: a closed position is asked for with its last lot.
            after: Vec::with_capacity(lines.saturating_add(1)),
        }
    }

    pub(super) const fn capacity(&self) -> usize {
        self.lines.capacity()
    }
}

/// Candidate order and figures already read by the gate.
pub(super) struct DistanceCheck<'a> {
    pub(super) account: AccountId,
    pub(super) acct_slot: usize,
    pub(super) order: &'a NewOrderInput,
    pub(super) exposure: RestingOrderExposure,
    pub(super) mark_seq: u64,
    pub(super) position_lots: i64,
    /// Equity of the bucket of the order.
    pub(super) equity: i128,
    /// Equity left in the pool after the order of an isolated instrument takes its margin.
    pub(super) pool_after: Option<i128>,
    pub(super) is_isolated: bool,
    pub(super) is_reducing: bool,
    pub(super) replaces: Option<OrderId>,
    pub(super) min_bps: u32,
    pub(super) positions: Option<&'a [PositionEntry]>,
    pub(super) view: &'a dyn AccountExposureView,
    pub(super) fee_model: &'a dyn FeeModel,
}

fn add(a: i128, b: i128) -> Result<i128, RejectReason> {
    a.checked_add(b).ok_or(OVERFLOW)
}

fn sub(a: i128, b: i128) -> Result<i128, RejectReason> {
    a.checked_sub(b).ok_or(OVERFLOW)
}

/// Result of comparing the states before and after a reduction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Comparison {
    NotShorter,
    /// The position was beyond its liquidation price before the order.
    AlreadyBeyond,
}

/// Source and constant part of the queries of one bucket.
struct Bucket<'a> {
    source: Option<&'a dyn LiquidationPriceSource>,
    account: AccountId,
    bucket: MarginBucket,
    pool: CollateralPool,
    fee_treatment: FeeTreatment,
    leverages: &'a [InstrumentLeverage],
    min_bps: u32,
}

impl Bucket<'_> {
    fn ask(
        &self,
        positions: &[PositionEntry],
        target: usize,
        collateral_quanta: i128,
        order_cost_quanta: i128,
        resting_orders: &[RestingOrderExposure],
    ) -> LiquidationPrice {
        let Some(source) = self.source else {
            return LiquidationPrice::Unknown;
        };
        // Without a mark there is no distance.
        if positions[target].mark_price_ticks == 0 {
            return LiquidationPrice::Unknown;
        }
        source
            .liquidation_price(&LiquidationQuery {
                account: self.account,
                bucket: self.bucket,
                pool: self.pool,
                collateral_quanta,
                order_cost_quanta,
                fee_treatment: self.fee_treatment,
                positions,
                target,
                resting_orders,
                leverages: self.leverages,
            })
            .unwrap_or(LiquidationPrice::Unknown)
    }

    const fn is_beyond(position: &PositionEntry, price: u128) -> bool {
        if position.position_lots > 0 {
            price > position.mark_price_ticks
        } else {
            price < position.mark_price_ticks
        }
    }

    /// The position has to be at least at the minimum distance.
    fn require(
        &self,
        position: &PositionEntry,
        answer: LiquidationPrice,
    ) -> Result<(), RejectReason> {
        let price = match answer {
            LiquidationPrice::NotLiquidatable => return Ok(()),
            LiquidationPrice::Unknown => return Err(RejectReason::LiquidationPriceUnknown),
            LiquidationPrice::At(price) => price,
        };
        if Self::is_beyond(position, price) {
            return Err(RejectReason::BeyondLiquidationPrice);
        }
        let scaled = price.checked_mul(10_000).ok_or(OVERFLOW)?;
        let mark = position.mark_price_ticks;
        let far = if position.position_lots > 0 {
            10_000_u128
                .checked_sub(u128::from(self.min_bps))
                .map_or(Ok(false), |bps| {
                    mark.checked_mul(bps).ok_or(OVERFLOW).map(|v| scaled <= v)
                })?
        } else {
            scaled
                >= mark
                    .checked_mul(10_000 + u128::from(self.min_bps))
                    .ok_or(OVERFLOW)?
        };
        if far {
            Ok(())
        } else {
            Err(RejectReason::LiquidationTooClose)
        }
    }

    /// A reduction passes at the minimum distance, or if the distance is not shorter than
    /// before, and never from beyond the liquidation price. It also passes when the host does
    /// not know the price. `position` is the one after the order.
    fn compare(
        &self,
        position: &PositionEntry,
        before: LiquidationPrice,
        after: LiquidationPrice,
    ) -> Result<Comparison, RejectReason> {
        if let LiquidationPrice::At(price) = before
            && Self::is_beyond(position, price)
        {
            return Ok(Comparison::AlreadyBeyond);
        }
        let reason = match self.require(position, after) {
            Ok(()) | Err(RejectReason::LiquidationPriceUnknown) => {
                return Ok(Comparison::NotShorter);
            }
            Err(reason) => reason,
        };
        let not_shorter = match (before, after) {
            (LiquidationPrice::At(before), LiquidationPrice::At(after)) => {
                if position.position_lots > 0 {
                    after <= before
                } else {
                    after >= before
                }
            }
            (LiquidationPrice::Unknown, _) => reason == RejectReason::LiquidationTooClose,
            _ => false,
        };
        if not_shorter {
            Ok(Comparison::NotShorter)
        } else {
            Err(reason)
        }
    }

    /// Every position of a cross bucket after the worst fills of all the orders.
    fn require_cross(
        &self,
        lines: &[Line],
        states: &mut Vec<PositionEntry>,
        equity: i128,
        spot_cost: i128,
        resting: &[RestingOrderExposure],
    ) -> Result<(), RejectReason> {
        let mut total = spot_cost;
        states.clear();
        for line in lines {
            total = add(total, line.cost()?)?;
            let lots = line.worst()?;
            if lots != 0 {
                states.push(line.with_lots(lots));
            }
        }
        let mut target = 0;
        for line in lines {
            let worst = line.worst()?;
            if worst == 0 {
                continue;
            }
            let (long, short) = line.ends()?;
            let sides = [
                (long.max(0), line.sell_cost, line.sell_excess),
                (short.min(0), line.buy_cost, line.buy_excess),
            ];
            for (lots, closing_cost, closing_excess) in sides {
                if lots == 0 || line.entry.kind == InstrumentKind::Spot {
                    continue;
                }
                let cost = add(sub(total, closing_cost)?, closing_excess)?;
                states[target].position_lots = lots;
                let answer = self.ask(states, target, sub(equity, cost)?, cost, resting);
                self.require(&states[target], answer)?;
            }
            states[target].position_lots = worst;
            target += 1;
        }
        Ok(())
    }

    /// Every position of a cross bucket before and after an order that reduces or, for a spot
    /// sale, that only costs. `resting` ends with the candidate.
    #[allow(clippy::too_many_arguments)]
    fn compare_cross(
        &self,
        lines: &[Line],
        before: &mut Vec<PositionEntry>,
        after: &mut Vec<PositionEntry>,
        equity: i128,
        spot_cost: i128,
        candidate: &RestingOrderExposure,
        candidate_cost: i128,
        resting: &[RestingOrderExposure],
        fill_orders: bool,
    ) -> Result<Comparison, RejectReason> {
        let prepared = |line: &Line| {
            if fill_orders {
                *line
            } else {
                line.without_orders()
            }
        };
        let reduced = |line: &Line, lots: i64| -> Result<i64, RejectReason> {
            if candidate.kind == InstrumentKind::Spot
                || line.entry.instrument_id != candidate.instrument_id
            {
                return Ok(lots);
            }
            let left = lots
                .unsigned_abs()
                .checked_sub(candidate.qty_lots)
                .ok_or(RejectReason::InvalidState)?;
            i64::try_from(left)
                .map(|v| v * lots.signum())
                .map_err(|_| OVERFLOW)
        };
        let mut total = if fill_orders { spot_cost } else { 0 };
        before.clear();
        after.clear();
        for line in lines {
            let line = prepared(line);
            total = add(total, line.cost()?)?;
            let lots = line.worst()?;
            if lots != 0 {
                before.push(line.with_lots(lots));
                let left = reduced(&line, lots)?;
                if left != 0 {
                    after.push(line.with_lots(left));
                }
            }
        }
        let resting_before = &resting[..resting.len() - 1];
        let equity_before = sub(equity, total)?;
        let (mut at_before, mut at_after) = (0, 0);
        for line in lines {
            let line = prepared(line);
            let worst = line.worst()?;
            if worst == 0 {
                continue;
            }
            let worst_left = reduced(&line, worst)?;
            let (long, short) = line.ends()?;
            for lots in [long.max(0), short.min(0)] {
                if lots == 0 || line.entry.kind == InstrumentKind::Spot {
                    continue;
                }
                let left = if worst_left == worst {
                    lots
                } else {
                    reduced(&line, lots)?
                };
                let (answer, position) = if left != 0 {
                    after[at_after].position_lots = left;
                    let cost = add(total, candidate_cost)?;
                    let answer = self.ask(after, at_after, sub(equity, cost)?, cost, resting);
                    (answer, after[at_after])
                } else if candidate.qty_lots > 1 {
                    // The order closes it: the last state with a position has one lot.
                    let most = ceil_scale_i128(
                        candidate_cost,
                        candidate.qty_lots - 1,
                        candidate.qty_lots,
                    )?;
                    let cost = add(total, most)?;
                    after.push(line.with_lots(lots.signum()));
                    let last = after.len() - 1;
                    let answer = self.ask(after, last, sub(equity, cost)?, cost, resting);
                    let position = after[last];
                    after.pop();
                    (answer, position)
                } else {
                    continue;
                };
                before[at_before].position_lots = lots;
                let held = self.ask(before, at_before, equity_before, total, resting_before);
                if self.compare(&position, held, answer)? == Comparison::AlreadyBeyond {
                    return Ok(Comparison::AlreadyBeyond);
                }
            }
            before[at_before].position_lots = worst;
            at_before += 1;
            if worst_left != 0 {
                after[at_after].position_lots = worst_left;
                at_after += 1;
            }
        }
        Ok(Comparison::NotShorter)
    }
}

/// Isolated position on one side: how its orders and its equity can combine.
struct IsolatedSide<'a> {
    /// Entry of the instrument, with its mark.
    entry: PositionEntry,
    sign: i64,
    held: u64,
    equity: i128,
    /// Initial margin and funding reserve of a number of lots.
    margin: &'a dyn Fn(u64) -> Result<i128, RejectReason>,
    /// Tiers of that margin, empty when it is proportional to the lots.
    tiers: &'a [RationalMarginTier],
}

impl IsolatedSide<'_> {
    /// Equity that stays with `left` lots, rounded up or down.
    fn share(&self, left: u64, up: bool) -> Result<i128, RejectReason> {
        if left >= self.held || self.equity <= 0 {
            Ok(self.equity)
        } else if up {
            ceil_scale_i128(self.equity, left, self.held)
        } else {
            sub(
                self.equity,
                ceil_scale_i128(self.equity, self.held - left, self.held)?,
            )
        }
    }

    /// Equity with `left` lots of the position and `opened` lots more.
    fn equity_at(&self, left: u64, opened: u64, up: bool) -> Result<i128, RejectReason> {
        add(self.share(left, up)?, self.opened_margin(left, opened)?)
    }

    /// Margin that `opened` lots bring on top of `left`.
    fn opened_margin(&self, left: u64, opened: u64) -> Result<i128, RejectReason> {
        if opened == 0 {
            return Ok(0);
        }
        let size = left.checked_add(opened).ok_or(OVERFLOW)?;
        sub((self.margin)(size)?, (self.margin)(left)?)
    }

    fn position(&self, lots: u64) -> Result<[PositionEntry; 1], RejectReason> {
        let lots = i64::try_from(lots).map_err(|_| OVERFLOW)?;
        Ok([PositionEntry {
            position_lots: self.sign * lots,
            ..self.entry
        }])
    }

    /// Visits the points `(left, opened)` where the equity can be worst, for `low <= left <= top`.
    /// `high` is the edge where the candidate is filled, or `top` if it does not reduce.
    /// `costs` tells whether a fill that closes lots can cost more than it releases: the
    /// smallest positions count then, because they have the least equity to pay it.
    fn visit(
        &self,
        (low, high, top): (u64, u64, u64),
        opened: u64,
        costs: bool,
        visit: &mut dyn FnMut(u64, u64) -> Result<(), RejectReason>,
    ) -> Result<(), RejectReason> {
        if high > 0 {
            visit(high, 0)?;
        }
        // Without lots there is nothing to liquidate: the last state has one.
        let last = low.max(1);
        if costs && (last < high || (high == 0 && top > 1)) {
            visit(last, 0)?;
        }
        if opened == 0 {
            return Ok(());
        }
        if costs && low == 0 && opened > 1 {
            visit(0, 1)?;
        }
        visit(high, opened)?;
        if low != high {
            visit(low, opened)?;
        }
        let e = &self.entry;
        let per_lot = e
            .mark_price_ticks
            .checked_mul(e.lot_size)
            .and_then(|v| v.checked_mul(e.contract_num))
            .ok_or(OVERFLOW)?;
        for tier in self.tiers {
            // A floor that does not fit is out of reach.
            let Some(size) = tier
                .floor_notional
                .checked_mul(e.contract_den)
                .and_then(|v| v.checked_div(per_lot))
                .and_then(|v| u64::try_from(v).ok())
                .filter(|_| tier.floor_notional > 0)
            else {
                continue;
            };
            for size in [size, size.saturating_add(1)] {
                for left in [Some(high), (low != high).then_some(low)]
                    .into_iter()
                    .flatten()
                {
                    if size > left && size - left < opened {
                        visit(left, size - left)?;
                    }
                }
                if size > opened && size - opened > low && size - opened < top {
                    visit(size - opened, opened)?;
                }
            }
        }
        Ok(())
    }
}

impl AdmissionGate {
    /// Checks `min_liquidation_distance_bps` for a candidate that passed every other check. It
    /// changes no reserve and no counter.
    pub(super) fn check_liquidation_distance(
        &mut self,
        check: &DistanceCheck<'_>,
    ) -> Result<(), RejectReason> {
        let mut scratch = core::mem::take(&mut self.liquidation);
        let result = self.check_distance(check, &mut scratch);
        self.liquidation = scratch;
        result
    }

    fn check_distance(
        &mut self,
        check: &DistanceCheck<'_>,
        scratch: &mut LiquidationScratch,
    ) -> Result<(), RejectReason> {
        let order = check.order;
        let pool_idx = self.accounts[check.acct_slot].pool_idx;
        let pool = self.pools.entries[pool_idx].pool;
        let is_spot = order.kind == InstrumentKind::Spot;
        // A spot sale adds no derivative risk, but its cost comes from the same collateral.
        let compares = check.is_reducing || (is_spot && order.side == Side::Sell);
        let positions = match check.positions {
            Some(positions) => positions,
            None => check
                .view
                .pool_open_positions(check.account, pool.id)
                .map_err(|_| RejectReason::InvalidState)?,
        };
        self.collect_resting_with_oracle(
            check.acct_slot,
            positions,
            order.instrument_id,
            order.mark_price_ticks,
            order.index_price_ticks,
            check.mark_seq,
            check.replaces,
            check.fee_model,
        )?;
        let relief_bps = if compares { 0 } else { check.min_bps };
        let candidate = &check.exposure;
        let mut spot_cost = self.load_lines(
            &mut scratch.lines,
            positions,
            Some(order),
            relief_bps,
            pool.cash_quantum,
            check.fee_model,
        )?;
        let reported = scratch
            .lines
            .iter()
            .find(|l| l.entry.instrument_id == order.instrument_id)
            .map_or(0, |l| l.entry.position_lots);
        if !is_spot && reported != check.position_lots {
            return Err(RejectReason::InvalidState);
        }
        let candidate_cost = self.order_cost(candidate, check.fee_model)?;
        if !compares {
            if is_spot {
                spot_cost = add(spot_cost, candidate_cost)?;
            } else {
                add_order(
                    &mut scratch.lines,
                    candidate,
                    candidate_cost,
                    relief_bps,
                    pool.cash_quantum,
                )?;
            }
        }
        self.resting_scratch.push(*candidate);

        let bucket = Bucket {
            source: check.view.liquidation_prices(),
            account: check.account,
            bucket: if check.is_isolated {
                MarginBucket::Isolated(order.instrument_id)
            } else {
                MarginBucket::Pool(pool.id)
            },
            pool,
            fee_treatment: self.config.fee_treatment,
            leverages: self.leverages.of_account(check.acct_slot),
            min_bps: check.min_bps,
        };
        let resting = &self.resting_scratch[..];
        match (check.is_isolated, compares) {
            (true, false) => {
                self.require_isolated(&bucket, check, &scratch.lines, resting)?;
            }
            (false, false) => bucket.require_cross(
                &scratch.lines,
                &mut scratch.before,
                check.equity,
                spot_cost,
                resting,
            )?,
            (is_isolated, true) => {
                let mut run = |fill_orders| {
                    if is_isolated {
                        self.compare_isolated(
                            &bucket,
                            check,
                            &scratch.lines,
                            candidate_cost,
                            resting,
                            fill_orders,
                        )
                    } else {
                        bucket.compare_cross(
                            &scratch.lines,
                            &mut scratch.before,
                            &mut scratch.after,
                            check.equity,
                            spot_cost,
                            candidate,
                            candidate_cost,
                            resting,
                            fill_orders,
                        )
                    }
                };
                if run(true)? == Comparison::AlreadyBeyond
                    && (resting.len() == 1 || run(false)? == Comparison::AlreadyBeyond)
                {
                    return Err(RejectReason::BeyondLiquidationPrice);
                }
            }
        }

        let Some(pool_after) = check.pool_after else {
            return Ok(());
        };
        let positions = check
            .view
            .pool_open_positions(check.account, pool.id)
            .map_err(|_| RejectReason::InvalidState)?;
        let slot = self.get_or_create_account_slot(check.account, pool_idx);
        self.accounts[slot].last_positions_version = None;
        self.collect_resting_with_oracle(slot, positions, None, 0, 0, 0, None, check.fee_model)?;
        let spot_cost = self.load_lines(
            &mut scratch.lines,
            positions,
            None,
            check.min_bps,
            pool.cash_quantum,
            check.fee_model,
        )?;
        Bucket {
            source: check.view.liquidation_prices(),
            account: check.account,
            bucket: MarginBucket::Pool(pool.id),
            pool,
            fee_treatment: self.config.fee_treatment,
            leverages: self.leverages.of_account(slot),
            min_bps: check.min_bps,
        }
        .require_cross(
            &scratch.lines,
            &mut scratch.before,
            pool_after,
            spot_cost,
            &self.resting_scratch,
        )
    }

    /// Cost of filling an order in full at its limit: adverse distance to the mark plus fees,
    /// and the whole payment of a spot buy.
    fn order_cost(
        &self,
        order: &RestingOrderExposure,
        fee_model: &dyn FeeModel,
    ) -> Result<i128, RejectReason> {
        if order.res_excluded {
            return Ok(order.res_quanta.max(0));
        }
        let fee = match self.config.fee_treatment {
            // The loss already has the fee.
            FeeTreatment::RestingFeesIncluded => 0,
            FeeTreatment::Adr0014 => fee_model
                .max_fee_per_lot_at_index(
                    order.instrument_id,
                    order.side,
                    order.limit_price_ticks,
                    order.index_price_ticks,
                )
                .map_err(|_| RejectReason::InvalidState)?
                .max(0)
                .checked_mul(i128::from(order.qty_lots))
                .ok_or(OVERFLOW)?,
        };
        add(order.frag_loss_quanta.max(0), fee)
    }

    /// Groups the positions and `resting_scratch` by instrument, at the marks of the gate.
    /// Returns the cost of the spot orders.
    #[allow(clippy::too_many_arguments)]
    fn load_lines(
        &self,
        lines: &mut Vec<Line>,
        positions: &[PositionEntry],
        candidate: Option<&NewOrderInput>,
        relief_bps: u32,
        cash_quantum: u128,
        fee_model: &dyn FeeModel,
    ) -> Result<i128, RejectReason> {
        lines.clear();
        for position in positions {
            let mut entry = PositionEntry {
                basis_quanta: 0,
                ..*position
            };
            if let Some(order) = candidate.filter(|o| o.instrument_id == entry.instrument_id) {
                entry.mark_price_ticks = order.mark_price_ticks;
                entry.index_price_ticks = order.index_price_ticks;
            } else if let Some(mark) = self.get_mark_copy(entry.instrument_id) {
                entry.mark_price_ticks = mark.mark_price_ticks;
                entry.index_price_ticks = mark.index_price_ticks;
            }
            lines.push(Line::new(entry));
        }
        let mut spot_cost = 0;
        for order in &self.resting_scratch {
            let cost = self.order_cost(order, fee_model)?;
            if order.kind == InstrumentKind::Spot {
                spot_cost = add(spot_cost, cost)?;
            } else {
                add_order(lines, order, cost, relief_bps, cash_quantum)?;
            }
        }
        Ok(spot_cost)
    }

    /// Funding reserve that the fills of an isolated instrument bring to a side: that of `lots`
    /// signed lots.
    fn isolated_reserve_of(
        &self,
        acct_slot: usize,
        entry: &PositionEntry,
        terms: &FundingTerms,
        lots: i128,
    ) -> Result<i128, RejectReason> {
        terms
            .reserve(
                lots,
                entry.lot_size,
                entry.contract_num,
                entry.contract_den,
                self.pools.cash_quantum(self.accounts[acct_slot].pool_idx),
            )
            .map_err(|_| OVERFLOW)
    }

    /// Initial margin and funding reserve that a fill of an isolated instrument brings to the
    /// side `sign`, by number of lots.
    fn isolated_margin_of(
        &self,
        acct_slot: usize,
        entry: &PositionEntry,
        terms: Option<&FundingTerms>,
        sign: i64,
        lots: u64,
    ) -> Result<i128, RejectReason> {
        let reserve = match terms {
            Some(terms) => {
                let signed = i128::from(sign) * i128::from(lots);
                self.isolated_reserve_of(acct_slot, entry, terms, signed)?
            }
            None => 0,
        };
        let margin = self
            .pools
            .tiers(self.accounts[acct_slot].pool_idx)
            .im_for_lots_at(
                self.leverages.get(acct_slot, entry.instrument_id),
                i128::from(lots),
                entry.mark_price_ticks,
                entry.lot_size,
                entry.contract_num,
                entry.contract_den,
            )
            .map_err(|_| OVERFLOW)?;
        add(margin, reserve)
    }

    fn isolated_tiers(&self, acct_slot: usize, instrument: InstrumentId) -> &[RationalMarginTier] {
        if self.leverages.get(acct_slot, instrument).is_some() {
            return &[];
        }
        self.pools
            .tiers(self.accounts[acct_slot].pool_idx)
            .rational_tiers()
    }

    /// An isolated position after every combination of fills, on both sides.
    fn require_isolated(
        &self,
        bucket: &Bucket<'_>,
        check: &DistanceCheck<'_>,
        lines: &[Line],
        resting: &[RestingOrderExposure],
    ) -> Result<(), RejectReason> {
        let [line] = lines else {
            return Err(RejectReason::InvalidState);
        };
        let terms = self.funding.terms(check.account, line.entry.instrument_id);
        let tiers = self.isolated_tiers(check.acct_slot, line.entry.instrument_id);
        let position = line.entry.position_lots;
        for (sign, orders, closing, closing_excess) in [
            (1, line.buys, line.sells, line.sell_excess),
            (-1, line.sells, line.buys, line.buy_excess),
        ] {
            let (held, opposite) = if position.signum() == sign {
                (position.unsigned_abs(), 0)
            } else {
                (0, position.unsigned_abs())
            };
            let opened = orders.saturating_sub(opposite);
            if held == 0 && opened == 0 {
                continue;
            }
            let margin = |lots| {
                self.isolated_margin_of(check.acct_slot, &line.entry, terms.as_ref(), sign, lots)
            };
            let side = IsolatedSide {
                entry: line.entry,
                sign,
                held,
                // Closing the other side releases its whole balance.
                equity: if opposite > 0 { 0 } else { check.equity },
                margin: &margin,
                tiers,
            };
            let low = held.saturating_sub(closing);
            side.visit(
                (low, held, held),
                opened,
                closing_excess > 0,
                &mut |left, opened| {
                    let state = side.position(left.checked_add(opened).ok_or(OVERFLOW)?)?;
                    let equity = sub(side.equity_at(left, opened, false)?, closing_excess)?;
                    let answer = bucket.ask(&state, 0, equity, closing_excess, resting);
                    bucket.require(&state[0], answer)
                },
            )?;
        }
        Ok(())
    }

    /// An isolated position before and after an order that reduces it.
    fn compare_isolated(
        &self,
        bucket: &Bucket<'_>,
        check: &DistanceCheck<'_>,
        lines: &[Line],
        candidate_cost: i128,
        resting: &[RestingOrderExposure],
        fill_orders: bool,
    ) -> Result<Comparison, RejectReason> {
        let [line] = lines else {
            return Err(RejectReason::InvalidState);
        };
        let line = if fill_orders {
            *line
        } else {
            line.without_orders()
        };
        let position = line.entry.position_lots;
        let (opened, closing, closing_cost) = if position > 0 {
            (line.buys, line.sells, line.sell_cost)
        } else {
            (line.sells, line.buys, line.buy_cost)
        };
        let held = position.unsigned_abs();
        let quantity = check.order.qty_lots;
        let high = held
            .checked_sub(quantity)
            .ok_or(RejectReason::InvalidState)?;
        // A reserve that does not fit must not stop a reduction: without it there is less equity.
        let most = i128::from(position.signum()) * (i128::from(held) + i128::from(opened));
        let terms = self
            .funding
            .terms(check.account, line.entry.instrument_id)
            .filter(|t| {
                self.isolated_reserve_of(check.acct_slot, &line.entry, t, most)
                    .is_ok()
            });
        let margin = |lots| {
            let sign = position.signum();
            self.isolated_margin_of(check.acct_slot, &line.entry, terms.as_ref(), sign, lots)
        };
        let side = IsolatedSide {
            entry: line.entry,
            sign: position.signum(),
            held,
            equity: check.equity,
            margin: &margin,
            tiers: self.isolated_tiers(check.acct_slot, line.entry.instrument_id),
        };
        let resting_before = &resting[..resting.len() - 1];
        let mut outcome = Comparison::NotShorter;
        side.visit(
            (high.saturating_sub(closing), high, held),
            opened,
            true,
            &mut |left, opened| {
                if outcome == Comparison::AlreadyBeyond {
                    return Ok(());
                }
                let left_before = left.saturating_add(quantity).min(held);
                let fill_cost = ceil_scale_i128(candidate_cost, left_before - left, quantity)?;
                let equity_before = sub(side.equity_at(left_before, opened, true)?, closing_cost)?;
                // A loss above the released margin is taken from the margin that stays. The worst
                // moment for it is before the other orders bring theirs.
                let stays = side
                    .share(left, true)?
                    .min(sub(side.share(left_before, true)?, fill_cost)?);
                let equity = sub(add(stays, side.opened_margin(left, opened)?)?, closing_cost)?;
                let after = side.position(left.checked_add(opened).ok_or(OVERFLOW)?)?;
                let before = side.position(left_before.checked_add(opened).ok_or(OVERFLOW)?)?;
                let cost = add(closing_cost, fill_cost)?;
                let answer = bucket.ask(&after, 0, equity, cost, resting);
                let held = bucket.ask(&before, 0, equity_before, closing_cost, resting_before);
                outcome = bucket.compare(&after[0], held, answer)?;
                Ok(())
            },
        )?;
        Ok(outcome)
    }
}

/// Adds an order to the totals of its instrument.
fn add_order(
    lines: &mut Vec<Line>,
    order: &RestingOrderExposure,
    cost: i128,
    relief_bps: u32,
    cash_quantum: u128,
) -> Result<(), RejectReason> {
    // Orders come grouped by instrument, so the last line is the usual one.
    let found = match lines.last() {
        Some(line) if line.entry.instrument_id == order.instrument_id => Some(lines.len() - 1),
        _ => lines
            .iter()
            .position(|l| l.entry.instrument_id == order.instrument_id),
    };
    let index = found.unwrap_or_else(|| {
        lines.push(Line::new(PositionEntry {
            instrument_id: order.instrument_id,
            kind: order.kind,
            position_lots: 0,
            basis_quanta: 0,
            mark_price_ticks: order.mark_price_ticks,
            index_price_ticks: order.index_price_ticks,
            lot_size: order.lot_size,
            contract_num: order.contract_num,
            contract_den: order.contract_den,
            tick_size: order.tick_size,
        }));
        lines.len() - 1
    });
    let line = &mut lines[index];
    let relief = if relief_bps == 0 || cost == 0 {
        0
    } else {
        let raw = u128::from(order.qty_lots)
            .checked_mul(line.entry.mark_price_ticks)
            .and_then(|v| v.checked_mul(order.lot_size))
            .and_then(|v| v.checked_mul(order.contract_num))
            .and_then(|v| v.checked_mul(u128::from(relief_bps)))
            .ok_or(OVERFLOW)?;
        let den = order.contract_den.checked_mul(10_000).ok_or(OVERFLOW)?;
        quantize_fee_quanta(raw, den, cash_quantum, false).map_err(|_| OVERFLOW)?
    };
    let excess = sub(cost, relief)?.max(0);
    let (lots, costs, excesses) = match order.side {
        Side::Buy => (&mut line.buys, &mut line.buy_cost, &mut line.buy_excess),
        Side::Sell => (&mut line.sells, &mut line.sell_cost, &mut line.sell_excess),
    };
    *lots = lots.checked_add(order.qty_lots).ok_or(OVERFLOW)?;
    *costs = add(*costs, cost)?;
    *excesses = add(*excesses, excess)?;
    Ok(())
}
