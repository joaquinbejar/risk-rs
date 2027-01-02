//! Chosen leverage (#269) together with collateral pools (#270).

use std::collections::BTreeMap;

use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    AdmissionHold, AssetId, CollateralPool, InstrumentId, InstrumentKind, Leverage,
    LinearTierTable, NewOrderInput, PoolId, PositionEntry, RejectReason, RiskContext, RiskError,
    ScopeExposureView, ScopeKey, Side, StrategyId, TimestampNs, UnderlyingId, VenueId,
    ZeroFeeModel,
};

const ACCT: AccountId = AccountId(1);
const MAIN: PoolId = PoolId::DEFAULT;
const ALT: PoolId = PoolId(7);
const I_MAIN: u64 = 1;
const I_ALT: u64 = 2;

fn ctx(account: AccountId, instrument: u64) -> RiskContext {
    RiskContext {
        venue: VenueId(1),
        account,
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument: InstrumentId(instrument),
    }
}

fn order(instrument: u64, side: Side, qty: u64, price: u128) -> NewOrderInput {
    NewOrderInput {
        instrument_id: InstrumentId(instrument),
        kind: InstrumentKind::LinearFutureOrPerp,
        side,
        qty_lots: qty,
        limit_price_ticks: price,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks: 1_000,
        index_price_ticks: 1_000,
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
        mark_price_ticks: 1_000,
        index_price_ticks: 1_000,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
    }
}

/// Host with one figure and one position slice per pool.
#[derive(Default)]
struct Host {
    funds: BTreeMap<PoolId, i128>,
    positions: BTreeMap<PoolId, Vec<PositionEntry>>,
    gross: i128,
}

impl Host {
    fn new(main: i128, alt: i128) -> Self {
        Self {
            funds: BTreeMap::from([(MAIN, main), (ALT, alt)]),
            ..Self::default()
        }
    }
}

impl AccountExposureView for Host {
    fn cash_quanta(&self, account: AccountId) -> Result<i128, RiskError> {
        self.pool_cash_quanta(account, MAIN)
    }
    fn collateral_quanta(&self, account: AccountId) -> Result<i128, RiskError> {
        self.pool_collateral_quanta(account, MAIN)
    }
    fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn position_lots(&self, _: AccountId, instrument: InstrumentId) -> Result<i64, RiskError> {
        Ok(self
            .positions
            .values()
            .flatten()
            .filter(|p| p.instrument_id == instrument)
            .map(|p| p.position_lots)
            .sum())
    }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn open_positions(&self, account: AccountId) -> Result<&[PositionEntry], RiskError> {
        self.pool_open_positions(account, MAIN)
    }
    fn pool_cash_quanta(&self, _: AccountId, pool: PoolId) -> Result<i128, RiskError> {
        self.funds
            .get(&pool)
            .copied()
            .ok_or(RiskError::InvalidInput("unknown pool"))
    }
    fn pool_collateral_quanta(&self, account: AccountId, pool: PoolId) -> Result<i128, RiskError> {
        self.pool_cash_quanta(account, pool)
    }
    fn pool_open_positions(
        &self,
        _: AccountId,
        pool: PoolId,
    ) -> Result<&[PositionEntry], RiskError> {
        Ok(self.positions.get(&pool).map_or(&[], Vec::as_slice))
    }
}

impl ScopeExposureView for Host {
    fn scope_position_lots(&self, _: ScopeKey, i: InstrumentId) -> Result<i64, RiskError> {
        self.position_lots(ACCT, i)
    }
    fn scope_gross_notional(&self, _: ScopeKey) -> Result<i128, RiskError> {
        Ok(self.gross)
    }
    fn scope_net_notional(&self, _: ScopeKey) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn scope_equity_quanta(&self, _: ScopeKey) -> Result<Option<i128>, RiskError> {
        Ok(Some(1_000_000))
    }
}

/// The default pool allows 10x and `ALT` allows 5x; no instrument is assigned yet.
fn bare_gate() -> AdmissionGate {
    let (mut gate, _) = AdmissionGate::new(
        AdmissionGateConfig::default(),
        LinearTierTable::flat(1_000, 500, 1).unwrap(),
    )
    .unwrap();
    let alt = CollateralPool {
        id: ALT,
        asset: AssetId(9),
        cash_quantum: 1,
    };
    gate.register_collateral_pool(alt, LinearTierTable::flat(2_000, 500, 1).unwrap())
        .unwrap();
    gate
}

fn pooled_gate() -> AdmissionGate {
    let mut gate = bare_gate();
    for (instrument, pool) in [(I_MAIN, MAIN), (I_ALT, ALT)] {
        gate.assign_instrument_pool(InstrumentId(instrument), pool)
            .unwrap();
    }
    gate
}

fn times(num: u64, den: u64) -> Option<Leverage> {
    Some(Leverage::new(num, den).unwrap())
}

fn set(
    gate: &mut AdmissionGate,
    host: &Host,
    instrument: u64,
    leverage: Option<Leverage>,
) -> Result<(), RejectReason> {
    gate.set_leverage(
        ACCT,
        InstrumentId(instrument),
        leverage,
        host,
        &ZeroFeeModel,
        None,
    )
}

fn reserve(
    gate: &mut AdmissionGate,
    host: &Host,
    ord: &NewOrderInput,
) -> Result<AdmissionHold, RejectReason> {
    gate.reserve(
        &ctx(ACCT, ord.instrument_id.0),
        ord,
        host,
        host,
        &ZeroFeeModel,
        None,
        None,
        TimestampNs(1),
    )
}

/// Smallest collateral of the pool of `instrument` that admits 10 lots at the mark.
fn requirement(gate: &AdmissionGate, instrument: u64) -> i128 {
    let pool = gate.instrument_pool(InstrumentId(instrument)).unwrap();
    let ord = order(instrument, Side::Buy, 10, 1_000);
    let admits = |funds: i128| {
        let mut host = Host::new(0, 0);
        host.funds.insert(pool, funds);
        let mut probe = gate.clone();
        reserve(&mut probe, &host, &ord).map(|hold| probe.rollback(hold))
    };
    let needed = (0..=20_000)
        .step_by(500)
        .find(|&funds| admits(funds).is_ok())
        .unwrap();
    assert_eq!(
        admits(needed - 1).unwrap_err(),
        RejectReason::InsufficientCollateral
    );
    needed
}

#[test]
fn set_leverage_reads_only_the_pool_of_the_instrument() {
    let mut gate = pooled_gate();
    // The default pool is rich and the position of `ALT` needs 4_000 at 2.5x.
    let mut host = Host::new(1_000_000, 3_999);
    host.positions.insert(ALT, vec![position(I_ALT, 10)]);
    assert_eq!(
        set(&mut gate, &host, I_ALT, times(5, 2)),
        Err(RejectReason::InsufficientCollateral)
    );
    assert_eq!(gate.leverage(ACCT, InstrumentId(I_ALT)), None);

    // The default pool is under its requirement and does not block `ALT`.
    let mut host = Host::new(0, 4_000);
    host.positions.insert(ALT, vec![position(I_ALT, 10)]);
    host.positions.insert(MAIN, vec![position(I_MAIN, 1_000)]);
    assert_eq!(set(&mut gate, &host, I_ALT, times(5, 2)), Ok(()));
    assert_eq!(gate.pool_requirement(ACCT, ALT), Some(4_000));
    assert_eq!(
        set(&mut gate, &host, I_MAIN, times(2, 1)),
        Err(RejectReason::InsufficientCollateral)
    );
}

#[test]
fn the_maximum_comes_from_the_tiers_of_the_pool() {
    let mut gate = pooled_gate();
    let host = Host::new(1_000_000, 1_000_000);
    assert_eq!(set(&mut gate, &host, I_MAIN, times(8, 1)), Ok(()));
    assert_eq!(
        set(&mut gate, &host, I_ALT, times(8, 1)),
        Err(RejectReason::LeverageAboveMaximum)
    );
    assert_eq!(set(&mut gate, &host, I_ALT, times(5, 1)), Ok(()));
}

#[test]
fn leverages_do_not_leak_between_pools_and_survive_a_restore() {
    let mut gate = pooled_gate();
    let host = Host::new(1_000_000, 1_000_000);
    assert_eq!(
        (requirement(&gate, I_MAIN), requirement(&gate, I_ALT)),
        (1_000, 2_000)
    );
    set(&mut gate, &host, I_ALT, times(2, 1)).unwrap();
    assert_eq!(
        (requirement(&gate, I_MAIN), requirement(&gate, I_ALT)),
        (1_000, 5_000)
    );
    set(&mut gate, &host, I_MAIN, times(4, 1)).unwrap();
    assert_eq!(
        (requirement(&gate, I_MAIN), requirement(&gate, I_ALT)),
        (2_500, 5_000)
    );

    let saved: Vec<_> = gate.leverages().collect();
    assert_eq!(saved.len(), 2);
    // The host may restore the leverages before or after the assignments.
    for assign_first in [true, false] {
        let mut restored = if assign_first {
            pooled_gate()
        } else {
            bare_gate()
        };
        for (account, entry) in &saved {
            restored.restore_leverage(*account, entry.instrument_id, Some(entry.leverage));
        }
        if !assign_first {
            for (instrument, pool) in [(I_MAIN, MAIN), (I_ALT, ALT)] {
                restored
                    .assign_instrument_pool(InstrumentId(instrument), pool)
                    .unwrap();
            }
        }
        assert_eq!(restored.leverages().collect::<Vec<_>>().len(), 2);
        assert_eq!(
            (
                requirement(&restored, I_MAIN),
                requirement(&restored, I_ALT)
            ),
            (2_500, 5_000)
        );
    }
}

#[test]
fn a_leverage_follows_its_instrument_to_another_pool() {
    let inst = InstrumentId(I_MAIN);
    let mut gate = pooled_gate();
    let host = Host::new(1_000_000, 1_000_000);
    gate.pre_register_account_line(ACCT, inst);
    set(&mut gate, &host, I_MAIN, times(2, 1)).unwrap();

    gate.change_instrument_pool(inst, ALT, &[], &host).unwrap();
    assert_eq!(gate.leverage(ACCT, inst), times(2, 1));
    assert_eq!(gate.leverages().count(), 1);
    assert_eq!(requirement(&gate, I_MAIN), 5_000);

    // A later choice wins when the instrument returns: no stale copy stays behind.
    set(&mut gate, &host, I_MAIN, None).unwrap();
    assert_eq!(requirement(&gate, I_MAIN), 2_000);
    gate.change_instrument_pool(inst, MAIN, &[], &host).unwrap();
    assert_eq!(gate.leverage(ACCT, inst), None);
    assert_eq!(requirement(&gate, I_MAIN), 1_000);

    // 8x is above the maximum of `ALT`: kept, and new exposure waits for a lower one.
    set(&mut gate, &host, I_MAIN, times(8, 1)).unwrap();
    gate.change_instrument_pool(inst, ALT, &[], &host).unwrap();
    assert_eq!(gate.leverage(ACCT, inst), times(8, 1));
    let ord = order(I_MAIN, Side::Buy, 10, 1_000);
    assert_eq!(
        reserve(&mut gate, &host, &ord).unwrap_err(),
        RejectReason::LeverageAboveMaximum
    );
    set(&mut gate, &host, I_MAIN, times(5, 1)).unwrap();
    assert_eq!(requirement(&gate, I_MAIN), 2_000);
}

#[test]
fn set_leverage_fails_closed_without_a_pool_or_with_a_mixed_view() {
    let mut gate = pooled_gate();
    let mut host = Host::new(1_000_000, 1_000_000);
    assert_eq!(
        set(&mut gate, &host, 3, times(2, 1)),
        Err(RejectReason::InstrumentPoolUnassigned)
    );
    host.positions.insert(ALT, vec![position(I_MAIN, 10)]);
    assert_eq!(
        set(&mut gate, &host, I_ALT, times(2, 1)),
        Err(RejectReason::CollateralPoolMismatch)
    );
    assert_eq!(gate.leverages().count(), 0);
}

#[cfg(feature = "margin")]
mod with_oracle {
    use super::*;
    use risk_rs::{FillSubsetSemantics, MarginRate, MarginRsOracle, RationalMarginTier};

    #[test]
    fn the_exact_oracle_of_a_pool_agrees_with_the_gate() {
        let semantics = FillSubsetSemantics::WorstCaseFillSubset;
        let table = LinearTierTable::from_rational(
            vec![RationalMarginTier {
                floor_notional: 0,
                initial_rate: MarginRate::new(1, 15).unwrap(),
                maintenance_rate: MarginRate::new(1, 30).unwrap(),
            }],
            1,
        )
        .unwrap();
        let alt = CollateralPool {
            id: ALT,
            asset: AssetId(9),
            cash_quantum: 1,
        };
        let oracle =
            MarginRsOracle::from_tier_table_for_pool(&table, 6, alt, "USDT", semantics).unwrap();
        assert_eq!(oracle.pool(), alt);
        let other_quantum = CollateralPool {
            cash_quantum: 10,
            ..alt
        };
        assert!(
            MarginRsOracle::from_tier_table_for_pool(&table, 6, other_quantum, "USDT", semantics)
                .is_err()
        );

        let (mut gate, _) = AdmissionGate::new(
            AdmissionGateConfig::default(),
            LinearTierTable::flat(1_000, 500, 1).unwrap(),
        )
        .unwrap();
        gate.register_collateral_pool(alt, table.clone()).unwrap();
        gate.assign_instrument_pool(InstrumentId(I_ALT), ALT)
            .unwrap();
        // 10_000 at 1/15 is 667 rounded up; at 7x it is 1_429.
        for (leverage, needed) in [(None, 667), (times(7, 1), 1_429)] {
            for funds in [needed - 1, needed] {
                let mut host = Host::new(0, funds);
                host.positions.insert(ALT, vec![position(I_ALT, 10)]);
                let mut verdicts = Vec::new();
                for oracle in [None, Some(&oracle as &dyn risk_rs::MarginOracle)] {
                    let mut probe = gate.clone();
                    verdicts.push(probe.set_leverage(
                        ACCT,
                        InstrumentId(I_ALT),
                        leverage,
                        &host,
                        &ZeroFeeModel,
                        oracle,
                    ));
                }
                assert_eq!(verdicts[0], verdicts[1]);
                if leverage.is_some() {
                    assert_eq!(verdicts[0].is_ok(), funds == needed);
                }
            }
        }

        // The oracle of the default asset refuses the pool.
        let wrong = MarginRsOracle::from_tier_table(&table, 6, semantics).unwrap();
        let mut host = Host::new(0, 10_000);
        host.positions.insert(ALT, vec![position(I_ALT, 10)]);
        assert_eq!(
            gate.set_leverage(
                ACCT,
                InstrumentId(I_ALT),
                times(7, 1),
                &host,
                &ZeroFeeModel,
                Some(&wrong)
            ),
            Err(RejectReason::InvalidState)
        );
    }
}
