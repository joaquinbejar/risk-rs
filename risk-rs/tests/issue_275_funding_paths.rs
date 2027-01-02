//! Issue #275: the incremental gate, the gate with an oracle, the incremental cache and a plain
//! recalculation charge the same funding reserve.

#![cfg(feature = "margin")]

use std::collections::BTreeMap;

use proptest::prelude::*;
use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    FeeTreatment, FillSubsetSemantics, FundingConfig, FundingData, FundingPayment, FundingRate,
    FundingTerms, IncrementalAccountCache, InstrumentId, InstrumentKind, IsolatedMargin,
    LinearTierTable, MarginMode, MarginOracle, MarginRsOracle, NewOrderInput, OrderId,
    PositionEntry, RejectReason, RestingOrderExposure, RiskContext, RiskError, ScopeExposureView,
    ScopeKey, Side, StrategyId, TimedPrice, TimestampNs, UnderlyingId, VenueId, ZeroFeeModel,
    is_per_instrument_reducing,
};

const ACCT: AccountId = AccountId(1);
const MARK: u128 = 1_000;
const HOUR: u64 = 3_600_000_000_000;
const NOW: TimestampNs = TimestampNs(1_000 * HOUR);
const RICH: i128 = 1_000_000_000_000;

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

/// Funding of one instrument, kept apart from the gate.
#[derive(Debug, Clone, Copy)]
struct Funding {
    num: i64,
    den: u64,
    payments: u32,
    next_hour: u64,
    index: u128,
    settled_hour: u64,
}

impl Funding {
    /// Scheduled payments of the horizon that were not reported, counted one by one.
    fn left(&self) -> u32 {
        (0..u64::from(self.payments))
            .filter(|i| self.next_hour + i > self.settled_hour)
            .count() as u32
    }

    fn reserve(&self, lots: i128) -> i128 {
        if lots * i128::from(self.num) <= 0 {
            return 0;
        }
        let num = lots * self.index as i128 * i128::from(self.num) * i128::from(self.left());
        (num + i128::from(self.den) - 1) / i128::from(self.den)
    }

    fn terms(&self) -> FundingTerms {
        FundingTerms {
            rate: FundingRate::new(self.num, self.den).unwrap(),
            payments: self.left(),
            index_price_ticks: self.index,
        }
    }

    fn apply(&self, gate: &mut AdmissionGate, instrument: u64) {
        let config = FundingConfig {
            reserve_payments: self.payments,
            payment_interval_ns: HOUR,
            max_rate_age_ns: u64::MAX,
            max_index_age_ns: u64::MAX,
            ..FundingConfig::default()
        };
        let data = FundingData {
            rate: FundingRate::new(self.num, self.den).unwrap(),
            timestamp: NOW,
            next_payment: TimestampNs(self.next_hour * HOUR),
            index_price: TimedPrice {
                price_ticks: self.index,
                timestamp: NOW,
            },
        };
        gate.set_funding(InstrumentId(instrument), config, data)
            .unwrap();
    }
}

#[derive(Debug, Clone)]
enum Op {
    Submit(u64, bool, u64),
    Fill(usize, u64),
    Cancel(usize),
    Terms(u64, i64, u64, u32, u64, u128),
    Pay(u64),
}

fn ops() -> impl Strategy<Value = Vec<Op>> {
    let op = prop_oneof![
        4 => (0_u64..3, any::<bool>(), 1_u64..50).prop_map(|(i, b, q)| Op::Submit(i, b, q)),
        3 => (0_usize..16, 1_u64..50).prop_map(|(i, q)| Op::Fill(i, q)),
        1 => (0_usize..16).prop_map(Op::Cancel),
        3 => (0_u64..3, -40_i64..40, 1_u64..90_000, 0_u32..9, 0_u64..8, 1_u128..5_000)
            .prop_map(|(i, n, d, p, h, x)| Op::Terms(i, n, d, p, h, x)),
        2 => (0_u64..3).prop_map(Op::Pay),
    ];
    prop::collection::vec(op, 1..40)
}

struct Model {
    host: Host,
    lots: [i64; 3],
    live: Vec<(u64, NewOrderInput, u64)>,
    funding: [Option<Funding>; 3],
    version: u64,
}

impl Model {
    fn publish(&mut self) {
        self.version += 1;
        self.host.cross = (0..3_u64)
            .filter(|&i| self.lots[i as usize] != 0)
            .map(|i| position(i, self.lots[i as usize]))
            .collect();
    }

    fn orders(&self, instrument: u64, side: Side) -> i128 {
        self.live
            .iter()
            .filter(|(_, o, _)| o.instrument_id.0 == instrument && o.side == side)
            .map(|(_, _, left)| i128::from(*left))
            .sum()
    }

    fn resting(&self) -> Vec<RestingOrderExposure> {
        self.live
            .iter()
            .map(|(_, o, left)| RestingOrderExposure {
                instrument_id: o.instrument_id,
                kind: o.kind,
                side: o.side,
                qty_lots: *left,
                limit_price_ticks: o.limit_price_ticks,
                mark_price_ticks: o.mark_price_ticks,
                index_price_ticks: o.index_price_ticks,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                tick_size: 1,
                frag_loss_quanta: 0,
                raw_loss_quanta: 0,
                res_excluded: false,
                res_quanta: 0,
            })
            .collect()
    }

    /// Ten per cent of the mark plus the reserve. Orders are at the mark, so they lose nothing.
    fn required(&self, sem: FillSubsetSemantics, cand: &NewOrderInput) -> i128 {
        (0..3_u64)
            .map(|i| {
                let q = i128::from(self.lots[i as usize]);
                let extra = |side| {
                    let same = cand.instrument_id.0 == i && cand.side == side;
                    self.orders(i, side) + if same { i128::from(cand.qty_lots) } else { 0 }
                };
                let (buys, sells) = (extra(Side::Buy), extra(Side::Sell));
                let ends = match sem {
                    FillSubsetSemantics::WorstCaseFillSubset => vec![q, q + buys, q - sells],
                    FillSubsetSemantics::AllOrdersFilled => vec![q + buys - sells],
                };
                let worst = |f: &dyn Fn(i128) -> i128| ends.iter().map(|&l| f(l)).max().unwrap();
                let margin = worst(&|l| l.abs() * MARK as i128 / 10);
                let funding = self.funding[i as usize].map_or(0, |f| worst(&|l| f.reserve(l)));
                margin + funding
            })
            .sum()
    }
}

fn run(ops: &[Op], sem: FillSubsetSemantics, fees: FeeTreatment) -> Result<(), TestCaseError> {
    let table = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let oracle = MarginRsOracle::from_tier_table(&table, 0, sem).unwrap();
    let config = AdmissionGateConfig {
        fill_subset_semantics: sem,
        fee_treatment: fees,
        ..AdmissionGateConfig::default()
    };
    let mut gate = AdmissionGate::new(config, table.clone()).unwrap().0;
    let mut m = Model {
        host: Host {
            collateral: RICH,
            ..Host::default()
        },
        lots: [0; 3],
        live: Vec::new(),
        funding: [None; 3],
        version: 1,
    };
    for (id, op) in ops.iter().enumerate() {
        let id = id as u64 + 1;
        match *op {
            Op::Submit(inst, buy, qty) => {
                let o = order(inst, if buy { Side::Buy } else { Side::Sell }, qty);
                m.host.collateral = RICH;
                let hold = gate
                    .reserve_with_positions_version(
                        &ctx(inst),
                        &o,
                        &m.host,
                        &m.host,
                        &ZeroFeeModel,
                        None,
                        None,
                        NOW,
                        m.version,
                    )
                    .unwrap();
                gate.commit(hold, OrderId(id));
                m.live.push((id, o, qty));
            }
            Op::Fill(pick, qty) if !m.live.is_empty() => {
                let idx = pick % m.live.len();
                let (oid, o, left) = m.live[idx];
                let qty = qty.min(left);
                m.lots[o.instrument_id.0 as usize] += match o.side {
                    Side::Buy => qty as i64,
                    Side::Sell => -(qty as i64),
                };
                m.publish();
                gate.on_fill(OrderId(oid), qty, 0, 0);
                if qty == left {
                    gate.release(OrderId(oid));
                    m.live.remove(idx);
                } else {
                    m.live[idx].2 -= qty;
                }
            }
            Op::Cancel(pick) if !m.live.is_empty() => {
                let (oid, _, _) = m.live.remove(pick % m.live.len());
                gate.release(OrderId(oid));
            }
            Op::Fill(..) | Op::Cancel(_) => {}
            Op::Terms(inst, num, den, payments, hours, index) => {
                let settled_hour = m.funding[inst as usize].map_or(0, |f| f.settled_hour);
                let f = Funding {
                    num,
                    den,
                    payments,
                    next_hour: (settled_hour + hours).saturating_sub(3).max(1),
                    index,
                    settled_hour,
                };
                f.apply(&mut gate, inst);
                m.funding[inst as usize] = Some(f);
            }
            Op::Pay(inst) => {
                let lots = m.lots[inst as usize];
                if lots == 0 {
                    continue;
                }
                let Some(f) = &mut m.funding[inst as usize] else {
                    continue;
                };
                f.settled_hour = f.settled_hour.max(f.next_hour.saturating_sub(1)) + 1;
                let payment = FundingPayment {
                    id,
                    timestamp: TimestampNs(f.settled_hour * HOUR),
                    position_lots: lots,
                    amount_quanta: 1,
                };
                let recorded = gate.record_funding_payment(ACCT, InstrumentId(inst), payment);
                prop_assert_eq!(recorded, Ok(true));
            }
        }

        let resting = m.resting();
        let mut cache = IncrementalAccountCache::new(ACCT, sem, fees, table.clone()).unwrap();
        for (i, f) in m.funding.iter().enumerate() {
            cache.set_funding_terms(InstrumentId(i as u64), f.map(|f| f.terms()));
        }
        for inst in 0..3_u64 {
            for side in [Side::Buy, Side::Sell] {
                let cand = order(inst, side, 7);
                let required = m.required(sem, &cand);
                let (_, _, cached) = cache
                    .evaluate_candidate(0, &m.host.cross, &resting, &cand, &ZeroFeeModel, None)
                    .unwrap();
                prop_assert_eq!(cached, required);
                let q = m.lots[inst as usize];
                let closing = m.orders(inst, side) as u64;
                let reducing =
                    is_per_instrument_reducing(cand.kind, side, 7, i128::from(q), closing);
                for (collateral, enough) in [(required, true), (required - 1, false)] {
                    m.host.collateral = collateral;
                    for full in [None, Some(&oracle as &dyn MarginOracle)] {
                        let hold = gate.reserve_with_positions_version(
                            &ctx(inst),
                            &cand,
                            &m.host,
                            &m.host,
                            &ZeroFeeModel,
                            full,
                            None,
                            NOW,
                            m.version,
                        );
                        let expected = if enough || reducing {
                            Ok(())
                        } else {
                            Err(RejectReason::InsufficientCollateral)
                        };
                        let got = hold.map(|h| gate.rollback(h));
                        prop_assert_eq!(got, expected, "{:?} {:?}", cand, full.is_some());
                    }
                }
            }
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn every_path_charges_the_same_reserve(ops in ops()) {
        run(
            &ops,
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
        )?;
        run(&ops, FillSubsetSemantics::AllOrdersFilled, FeeTreatment::Adr0014)?;
    }
}

#[test]
fn the_fallback_oracle_of_the_cache_adds_the_reserve() {
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let table = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let oracle = MarginRsOracle::from_tier_table(&table, 0, sem).unwrap();
    let fees = FeeTreatment::RestingFeesIncluded;
    let mut cache = IncrementalAccountCache::new(ACCT, sem, fees, table).unwrap();
    let terms = FundingTerms {
        rate: FundingRate::new(1, 100).unwrap(),
        payments: 3,
        index_price_ticks: 2_000,
    };
    cache.set_funding_terms(InstrumentId(1), Some(terms));
    let positions = [position(1, 10)];
    let cand = order(1, Side::Buy, 5);
    for (collateral, fallbacks) in [(2_400, 0), (1_i128 << 126, 1)] {
        let (approved, _, required) = cache
            .evaluate_candidate(
                collateral,
                &positions,
                &[],
                &cand,
                &ZeroFeeModel,
                Some(&oracle),
            )
            .unwrap();
        assert!(approved);
        assert_eq!(required, 15 * 160);
        assert_eq!(cache.stats().fallbacks, fallbacks);
    }
    let (approved, _, _) = cache
        .evaluate_candidate(2_399, &positions, &[], &cand, &ZeroFeeModel, Some(&oracle))
        .unwrap();
    assert!(!approved);
    assert_eq!(cache.funding_terms().len(), 1);
    cache.set_funding_terms(InstrumentId(1), None);
    assert!(cache.funding_terms().is_empty());
}

#[test]
fn an_isolated_position_with_an_oracle_charges_its_own_margin() {
    let table = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::default();
    let oracle = MarginRsOracle::from_tier_table(&table, 0, sem).unwrap();
    let mut gate = AdmissionGate::new(AdmissionGateConfig::default(), table)
        .unwrap()
        .0;
    let funding = Funding {
        num: 1,
        den: 100,
        payments: 3,
        next_hour: 1,
        index: 2_000,
        settled_hour: 0,
    };
    funding.apply(&mut gate, 1);
    let mut host = Host::default();
    host.isolated.insert(1, IsolatedMargin::default());
    gate.set_margin_mode(ACCT, InstrumentId(1), MarginMode::Isolated, &host)
        .unwrap();
    for (balance, pool, expected) in [
        (1_600, 160, Ok(())),
        (1_599, 10_000, Err(RejectReason::IsolatedMarginInsufficient)),
        (10_000, 159, Err(RejectReason::InsufficientCollateral)),
    ] {
        host.collateral = pool;
        host.isolated.insert(
            1,
            IsolatedMargin {
                collateral_quanta: balance,
                position: Some(position(1, 10)),
            },
        );
        for full in [None, Some(&oracle as &dyn MarginOracle)] {
            let got = gate
                .reserve(
                    &ctx(1),
                    &order(1, Side::Buy, 1),
                    &host,
                    &host,
                    &ZeroFeeModel,
                    full,
                    None,
                    NOW,
                )
                .map(|hold| gate.rollback(hold));
            assert_eq!(got, expected);
        }
    }
}
