//! Host, orders and liquidation price sources shared by the tests of issue #274.
#![allow(dead_code)]

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    AdmissionHold, FundingConfig, FundingData, FundingRate, InstrumentId, InstrumentKind,
    IsolatedMargin, LinearTierTable, LiquidationPrice, LiquidationPriceSource, LiquidationQuery,
    MarginBucket, MarginMode, NewOrderInput, OrderId, PositionEntry, ProportionalFeeModel,
    RejectReason, RiskContext, RiskError, ScopeExposureView, ScopeKey, ScopeLimits, Side,
    StrategyId, TimedPrice, TimestampNs, UnderlyingId, VenueId, ZeroFeeModel,
};

pub const ACCT: AccountId = AccountId(1);
pub const MARK: u128 = 1_000;

pub fn ctx(instrument: u64) -> RiskContext {
    RiskContext {
        venue: VenueId(1),
        account: ACCT,
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument: InstrumentId(instrument),
    }
}

pub fn order(instrument: u64, side: Side, qty: u64, price: u128) -> NewOrderInput {
    NewOrderInput {
        instrument_id: InstrumentId(instrument),
        kind: InstrumentKind::LinearFutureOrPerp,
        side,
        qty_lots: qty,
        limit_price_ticks: price,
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

pub fn position(instrument: u64, lots: i64) -> PositionEntry {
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

/// One call to the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub bucket: MarginBucket,
    pub target: u64,
    pub lots: i64,
    pub collateral: i128,
    pub order_cost: i128,
    pub positions: Vec<(u64, i64)>,
    pub resting: usize,
}

type Answer = Result<LiquidationPrice, RiskError>;

/// Source that records the calls and answers with a function.
pub struct Scripted<F> {
    pub calls: RefCell<Vec<Call>>,
    answer: F,
}

impl<F: Fn(&LiquidationQuery<'_>) -> Answer> Scripted<F> {
    pub fn new(answer: F) -> Self {
        Self {
            calls: RefCell::default(),
            answer,
        }
    }

    pub fn take(&self) -> Vec<Call> {
        self.calls.take()
    }
}

impl<F: Fn(&LiquidationQuery<'_>) -> Answer> LiquidationPriceSource for Scripted<F> {
    fn liquidation_price(&self, query: &LiquidationQuery<'_>) -> Answer {
        let target = query.target_position().unwrap();
        assert!(
            query
                .positions
                .iter()
                .all(|p| p.position_lots != 0 && p.basis_quanta == 0)
        );
        self.calls.borrow_mut().push(Call {
            bucket: query.bucket,
            target: target.instrument_id.0,
            lots: target.position_lots,
            collateral: query.collateral_quanta,
            order_cost: query.order_cost_quanta,
            positions: query
                .positions
                .iter()
                .map(|p| (p.instrument_id.0, p.position_lots))
                .collect(),
            resting: query.resting_orders.len(),
        });
        (self.answer)(query)
    }
}

/// Maintenance margin that adds the progressive tiers `(floor, basis points)` of each position.
#[derive(Debug)]
pub struct Additive(pub Vec<(i128, i128)>);

impl Additive {
    pub fn flat(bps: i128) -> Self {
        Self(vec![(0, bps)])
    }

    /// Maintenance of a notional, times 10 000.
    fn maintenance(&self, notional: i128) -> i128 {
        self.0
            .iter()
            .enumerate()
            .map(|(i, &(floor, bps))| {
                let top = self
                    .0
                    .get(i + 1)
                    .map_or(notional, |next| next.0.min(notional));
                (top - floor).max(0) * bps
            })
            .sum()
    }

    /// Price of `target` in a bucket of `(instrument, lots)` at `MARK`.
    pub fn price(&self, equity: i128, positions: &[(u64, i64)], target: usize) -> LiquidationPrice {
        let mark = i128::try_from(MARK).unwrap();
        let others: i128 = positions
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != target)
            .map(|(_, p)| self.maintenance(i128::from(p.1.unsigned_abs()) * mark))
            .sum();
        let lots = i128::from(positions[target].1);
        let covers = |p: i128| {
            (equity + lots * (p - mark)) * 10_000 - others - self.maintenance(lots.abs() * p) >= 0
        };
        // The last price that covers, going from a safe end to an unsafe one.
        let (mut safe, mut unsafe_) = if lots > 0 {
            (20 * mark, 0)
        } else {
            (0, 20 * mark)
        };
        if covers(unsafe_) {
            return LiquidationPrice::NotLiquidatable;
        }
        if covers(safe) {
            while (safe - unsafe_).abs() > 1 {
                let middle = i128::midpoint(safe, unsafe_);
                if covers(middle) {
                    safe = middle;
                } else {
                    unsafe_ = middle;
                }
            }
        }
        LiquidationPrice::At(u128::try_from(safe).unwrap())
    }
}

impl LiquidationPriceSource for Additive {
    fn liquidation_price(&self, query: &LiquidationQuery<'_>) -> Answer {
        let positions: Vec<_> = query
            .positions
            .iter()
            .map(|p| (p.instrument_id.0, p.position_lots))
            .collect();
        Ok(self.price(query.collateral_quanta, &positions, query.target))
    }
}

pub struct Host<'a> {
    pub collateral: i128,
    pub base: i128,
    pub cross: Vec<PositionEntry>,
    pub isolated: BTreeMap<u64, IsolatedMargin>,
    pub source: Option<&'a dyn LiquidationPriceSource>,
    pub source_reads: Cell<usize>,
}

impl<'a> Host<'a> {
    pub fn new(collateral: i128, source: Option<&'a dyn LiquidationPriceSource>) -> Self {
        Self {
            collateral,
            base: 0,
            cross: Vec::new(),
            isolated: BTreeMap::new(),
            source,
            source_reads: Cell::new(0),
        }
    }

    pub fn cross(mut self, instrument: u64, lots: i64) -> Self {
        self.cross.push(position(instrument, lots));
        self
    }

    pub fn isolate(mut self, instrument: u64, lots: i64, balance: i128) -> Self {
        self.isolated.insert(
            instrument,
            IsolatedMargin {
                collateral_quanta: balance,
                position: (lots != 0).then(|| position(instrument, lots)),
            },
        );
        self
    }
}

impl AccountExposureView for Host<'_> {
    fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(self.collateral)
    }
    fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(self.collateral)
    }
    fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
        Ok(self.base)
    }
    fn position_lots(&self, _: AccountId, instrument: InstrumentId) -> Result<i64, RiskError> {
        Ok(match self.isolated.get(&instrument.0) {
            Some(isolated) => isolated.position_lots(),
            None => self
                .cross
                .iter()
                .filter(|p| p.instrument_id == instrument)
                .map(|p| p.position_lots)
                .sum(),
        })
    }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> {
        Ok(&self.cross)
    }
    fn isolated_margin(
        &self,
        _: AccountId,
        instrument: InstrumentId,
    ) -> Result<IsolatedMargin, RiskError> {
        self.isolated
            .get(&instrument.0)
            .copied()
            .ok_or(RiskError::InvalidInput("no isolated figures"))
    }
    fn liquidation_prices(&self) -> Option<&dyn LiquidationPriceSource> {
        self.source_reads.set(self.source_reads.get() + 1);
        self.source
    }
}

impl ScopeExposureView for Host<'_> {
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

pub fn set_limit(gate: &mut AdmissionGate, scope: ScopeKey, bps: Option<u32>) {
    gate.hierarchy_mut()
        .set_scope_limits(
            scope,
            ScopeLimits {
                min_liquidation_distance_bps: bps,
                ..ScopeLimits::default()
            },
        )
        .unwrap();
}

/// Gate with this tier table, `isolated` instruments and, as its only limit, the distance.
pub fn gate_with(
    table: LinearTierTable,
    isolated: &[u64],
    min_distance_bps: Option<u32>,
) -> AdmissionGate {
    let mut gate = AdmissionGate::new(AdmissionGateConfig::default(), table)
        .unwrap()
        .0;
    for &instrument in isolated {
        gate.restore_margin_mode(ACCT, InstrumentId(instrument), MarginMode::Isolated)
            .unwrap();
    }
    if min_distance_bps.is_some() {
        set_limit(&mut gate, ScopeKey::Global, min_distance_bps);
    }
    gate
}

/// Initial margin of 10 %: 100 per lot.
pub fn gate(isolated: &[u64], min_distance_bps: Option<u32>) -> AdmissionGate {
    gate_with(
        LinearTierTable::flat(1_000, 500, 1).unwrap(),
        isolated,
        min_distance_bps,
    )
}

/// Reserve of three payments of `rate` basis points on an index price of twice the mark.
pub fn set_funding(gate: &mut AdmissionGate, instrument: u64, rate: i64, now: u64) {
    let config = FundingConfig {
        reserve_payments: 3,
        payment_interval_ns: 1_000,
        max_rate_age_ns: 10,
        max_index_age_ns: 10,
        ..FundingConfig::default()
    };
    let data = FundingData {
        rate: FundingRate::new(rate, 10_000).unwrap(),
        timestamp: TimestampNs(now),
        next_payment: TimestampNs(now + 1_000),
        index_price: TimedPrice {
            price_ticks: 2 * MARK,
            timestamp: TimestampNs(now),
        },
    };
    gate.set_funding(InstrumentId(instrument), config, data)
        .unwrap();
}

pub fn reserve(
    gate: &mut AdmissionGate,
    host: &Host<'_>,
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

/// Same as [`reserve`], with a fee of `bps` of the notional.
pub fn reserve_with_fee(
    gate: &mut AdmissionGate,
    host: &Host<'_>,
    ord: &NewOrderInput,
    bps: u32,
) -> Result<AdmissionHold, RejectReason> {
    let fees = ProportionalFeeModel {
        max_rate_bps: bps,
        flat_per_fill_quanta: 0,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    };
    gate.reserve(
        &ctx(ord.instrument_id.0),
        ord,
        host,
        host,
        &fees,
        None,
        None,
        TimestampNs(1),
    )
}

pub fn place(gate: &mut AdmissionGate, host: &Host<'_>, id: u64, ord: &NewOrderInput) {
    let hold = reserve(gate, host, ord).unwrap();
    gate.try_commit(hold, OrderId(id)).unwrap();
}

/// Decision of a candidate, without leaving a hold.
pub fn decide(
    gate: &mut AdmissionGate,
    host: &Host<'_>,
    ord: &NewOrderInput,
) -> Result<(), RejectReason> {
    reserve(gate, host, ord).map(|hold| gate.rollback(hold))
}
