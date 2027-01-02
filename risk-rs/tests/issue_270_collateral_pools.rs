//! Issue #270: several independent collateral pools per account.

use std::collections::BTreeMap;

use proptest::prelude::*;
use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    AdmissionHold, AssetId, CollateralPool, InstrumentId, InstrumentKind, LinearTierTable,
    NewOrderInput, OrderId, OrderShape, PoolId, PoolValuation, PositionEntry, PrivilegedCap,
    PrivilegedOrigin, RejectReason, RiskContext, RiskError, ScopeAggregateThresholds,
    ScopeExposureView, ScopeKey, ScopeLimits, Side, StrategyId, TimestampNs, UnderlyingId, VenueId,
    ZeroFeeModel,
};

const ACCT: AccountId = AccountId(1);
const MAIN: PoolId = PoolId::DEFAULT;
const ALT: PoolId = PoolId(7);
/// Instrument of the default pool, and instrument of `ALT`.
const I_MAIN: u64 = 1;
const I_ALT: u64 = 2;

fn pool(id: PoolId, asset: u64, cash_quantum: u128) -> CollateralPool {
    CollateralPool {
        id,
        asset: AssetId(asset),
        cash_quantum,
    }
}

fn tiers(quantum: u128) -> LinearTierTable {
    LinearTierTable::flat(1_000, 500, quantum).unwrap()
}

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

/// Host written before pools existed: it implements only the original methods.
struct LegacyHost(i128);

impl AccountExposureView for LegacyHost {
    fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(self.0)
    }
    fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(self.0)
    }
    fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn position_lots(&self, _: AccountId, _: InstrumentId) -> Result<i64, RiskError> {
        Ok(0)
    }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> {
        Ok(&[])
    }
}

fn plain_gate(quantum: u128) -> (AdmissionGate, PrivilegedCap) {
    let config = AdmissionGateConfig {
        cash_quantum: quantum,
        ..AdmissionGateConfig::default()
    };
    let (gate, cap) = AdmissionGate::new(config, tiers(quantum)).unwrap();
    (gate, cap.unwrap())
}

/// Gate with `I_MAIN` in the default pool and `I_ALT` in `ALT`.
fn pooled_gate(alt: CollateralPool) -> (AdmissionGate, PrivilegedCap) {
    let (mut gate, cap) = plain_gate(1);
    gate.register_collateral_pool(alt, tiers(alt.cash_quantum))
        .unwrap();
    gate.assign_instrument_pool(InstrumentId(I_MAIN), MAIN)
        .unwrap();
    gate.assign_instrument_pool(InstrumentId(I_ALT), ALT)
        .unwrap();
    (gate, cap)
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

fn resize(
    gate: &mut AdmissionGate,
    host: &Host,
    id: u64,
    old: &NewOrderInput,
    remaining: u64,
    qty: u64,
) -> Result<AdmissionHold, RejectReason> {
    let shape = |qty_lots| OrderShape {
        side: old.side,
        qty_lots,
        limit_price_ticks: old.limit_price_ticks,
        reduce_only: false,
        trigger: false,
    };
    gate.resize(
        &ctx(ACCT, old.instrument_id.0),
        OrderId(id),
        &shape(remaining),
        &shape(qty),
        host,
        host,
        &ZeroFeeModel,
        None,
        None,
        TimestampNs(1),
    )
}

fn place(gate: &mut AdmissionGate, host: &Host, id: u64, ord: &NewOrderInput) {
    let hold = reserve(gate, host, ord).unwrap();
    gate.try_commit(hold, OrderId(id)).unwrap();
}

fn reserved(gate: &AdmissionGate) -> [i128; 2] {
    [
        gate.pool_reserved(ACCT, MAIN).0,
        gate.pool_reserved(ACCT, ALT).0,
    ]
}

fn limit_all(gate: &mut AdmissionGate, limits: ScopeLimits) {
    gate.hierarchy_mut()
        .set_scope_limits(ScopeKey::Account(ACCT), limits)
        .unwrap();
}

fn gross_limit(max: u128) -> ScopeLimits {
    ScopeLimits {
        aggregates: ScopeAggregateThresholds {
            max_gross_notional: Some(max),
            ..ScopeAggregateThresholds::default()
        },
        ..ScopeLimits::default()
    }
}

// Acceptance 2: free collateral of one pool never backs an order of another.
#[test]
fn free_collateral_never_backs_another_pool() {
    let (mut gate, _) = pooled_gate(pool(ALT, 0, 1));
    // 10 lots need 1_000 of margin plus 1_000 of loss to the mark.
    let host = Host::new(1_000_000, 1_999);
    let ord = order(I_ALT, Side::Buy, 10, 1_100);
    assert_eq!(
        reserve(&mut gate, &host, &ord).unwrap_err(),
        RejectReason::InsufficientCollateral
    );
    assert_eq!(reserved(&gate), [0, 0]);

    let host = Host::new(0, 2_000);
    place(&mut gate, &host, 1, &ord);
    assert_eq!(reserved(&gate), [0, 1_000]);
    assert_eq!(gate.order_pool(OrderId(1)), Some(ALT));
    // And the other way round: the free default pool is empty.
    assert_eq!(
        reserve(&mut gate, &host, &order(I_MAIN, Side::Buy, 1, 1_000)).unwrap_err(),
        RejectReason::InsufficientCollateral
    );
}

// A position with a loss of margin in one pool does not reduce the other.
#[test]
fn positions_consume_only_their_pool() {
    let (mut gate, _) = pooled_gate(pool(ALT, 0, 1));
    let mut host = Host::new(1_000, 1_000);
    host.positions.insert(MAIN, vec![position(I_MAIN, 10)]);
    assert_eq!(
        reserve(&mut gate, &host, &order(I_MAIN, Side::Buy, 1, 1_000)).unwrap_err(),
        RejectReason::InsufficientCollateral
    );
    place(&mut gate, &host, 1, &order(I_ALT, Side::Buy, 10, 1_000));
}

// Acceptance 3: every step returns the exact amount to the right pool.
#[test]
fn lifecycle_moves_exact_amounts_in_the_right_pool() {
    let (mut gate, _) = pooled_gate(pool(ALT, 9, 1));
    let host = Host::new(10_000, 10_000);
    let main = order(I_MAIN, Side::Buy, 20, 1_100);
    let alt = order(I_ALT, Side::Sell, 10, 900);

    place(&mut gate, &host, 1, &main);
    assert_eq!(reserved(&gate), [2_000, 0]);

    // Reserve and rollback.
    let hold = reserve(&mut gate, &host, &alt).unwrap();
    assert_eq!(hold.pool(), ALT);
    assert_eq!(hold.reserved_cash(), 1_000);
    assert_eq!(reserved(&gate), [2_000, 1_000]);
    gate.rollback(hold);
    assert_eq!(reserved(&gate), [2_000, 0]);

    // Reserve and recovery by token, as after a crash.
    let hold = reserve(&mut gate, &host, &alt).unwrap();
    let token = hold.token();
    core::mem::forget(hold);
    assert!(gate.rollback_token(token));
    assert_eq!(reserved(&gate), [2_000, 0]);

    // Commit, resize up and roll it back, resize and commit.
    place(&mut gate, &host, 2, &alt);
    assert_eq!(reserved(&gate), [2_000, 1_000]);
    let hold = resize(&mut gate, &host, 2, &alt, 10, 30).unwrap();
    assert_eq!(hold.pool(), ALT);
    gate.rollback(hold);
    assert_eq!(reserved(&gate), [2_000, 1_000]);
    let hold = resize(&mut gate, &host, 2, &alt, 10, 30).unwrap();
    gate.commit(hold, OrderId(2));
    assert_eq!(reserved(&gate), [2_000, 3_000]);

    // Partial fill, pending cancel, release.
    gate.on_fill(OrderId(2), 10, 0, 0);
    assert_eq!(reserved(&gate), [2_000, 2_000]);
    gate.mark_pending_cancel(OrderId(2)).unwrap();
    assert_eq!(reserved(&gate), [2_000, 2_000]);
    gate.release(OrderId(2));
    assert_eq!(reserved(&gate), [2_000, 0]);
    assert_eq!(gate.order_pool(OrderId(2)), None);

    // Full fill of the other pool.
    gate.on_fill(OrderId(1), 20, 0, 0);
    assert_eq!(reserved(&gate), [0, 0]);
}

#[test]
fn privileged_orders_reserve_from_their_pool() {
    let (mut gate, cap) = pooled_gate(pool(ALT, 9, 1));
    let mut host = Host::new(0, 0);
    host.positions.insert(ALT, vec![position(I_ALT, -5)]);
    let hold = gate
        .evaluate_privileged(
            &cap,
            PrivilegedOrigin::LiquidationCloseout,
            &ctx(ACCT, I_ALT),
            &order(I_ALT, Side::Buy, 5, 1_000),
            &host,
            &ZeroFeeModel,
        )
        .unwrap();
    assert_eq!(hold.pool(), ALT);
    gate.rollback(hold);
    assert_eq!(reserved(&gate), [0, 0]);
}

// Acceptance 4: an instrument without a pool fails closed.
#[test]
fn instrument_without_pool_is_rejected() {
    let (mut gate, cap) = pooled_gate(pool(ALT, 0, 1));
    let host = Host::new(1_000_000, 1_000_000);
    let ord = order(3, Side::Buy, 1, 1_000);
    assert_eq!(
        reserve(&mut gate, &host, &ord).unwrap_err(),
        RejectReason::InstrumentPoolUnassigned
    );
    assert_eq!(
        gate.evaluate_privileged(
            &cap,
            PrivilegedOrigin::LiquidationCloseout,
            &ctx(ACCT, 3),
            &ord,
            &host,
            &ZeroFeeModel,
        )
        .unwrap_err(),
        RejectReason::InstrumentPoolUnassigned
    );
    assert_eq!(gate.instrument_pool(InstrumentId(3)), None);
    assert_eq!(reserved(&gate), [0, 0]);
}

#[test]
fn host_slices_and_views_that_do_not_know_the_pool_are_rejected() {
    let (mut gate, _) = pooled_gate(pool(ALT, 0, 1));
    let mut host = Host::new(1_000_000, 1_000_000);
    for lots in [1, 0] {
        host.positions.insert(ALT, vec![position(I_MAIN, lots)]);
        assert_eq!(
            reserve(&mut gate, &host, &order(I_ALT, Side::Buy, 1, 1_000)).unwrap_err(),
            RejectReason::CollateralPoolMismatch
        );
    }
    host.positions.insert(ALT, vec![position(3, 1)]);
    assert_eq!(
        reserve(&mut gate, &host, &order(I_ALT, Side::Buy, 1, 1_000)).unwrap_err(),
        RejectReason::InstrumentPoolUnassigned
    );

    let legacy = LegacyHost(1_000_000);
    for (instrument, accepted) in [(I_MAIN, true), (I_ALT, false)] {
        let res = gate.reserve(
            &ctx(ACCT, instrument),
            &order(instrument, Side::Buy, 1, 1_000),
            &legacy,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        );
        match res {
            Ok(hold) => {
                assert!(accepted);
                gate.rollback(hold);
            }
            Err(reason) => {
                assert!(!accepted);
                assert_eq!(reason, RejectReason::InvalidState);
            }
        }
    }
    assert_eq!(reserved(&gate), [0, 0]);
}

// Acceptance 5: different assets or quanta are never added without a valuation.
#[test]
fn different_units_need_a_valuation() {
    for alt in [pool(ALT, 9, 1), pool(ALT, 0, 10)] {
        // Each monetary limit alone: the gate must not treat its rule as empty.
        let only = |aggregates| ScopeLimits {
            aggregates,
            ..ScopeLimits::default()
        };
        for limits in [
            gross_limit(u128::from(u64::MAX)),
            only(ScopeAggregateThresholds {
                max_net_notional: Some(u128::from(u64::MAX)),
                ..ScopeAggregateThresholds::default()
            }),
            only(ScopeAggregateThresholds {
                max_leverage_bps: Some(1_000_000),
                ..ScopeAggregateThresholds::default()
            }),
            ScopeLimits {
                max_order_notional: Some(u128::from(u64::MAX)),
                ..ScopeLimits::default()
            },
        ] {
            let (mut gate, _) = pooled_gate(alt);
            limit_all(&mut gate, limits);
            let host = Host::new(1_000_000, 1_000_000);
            let ord = order(I_ALT, Side::Buy, 10, 1_000);
            assert_eq!(
                reserve(&mut gate, &host, &ord).unwrap_err(),
                RejectReason::PoolValuationMissing
            );
            place(&mut gate, &host, 1, &order(I_MAIN, Side::Buy, 10, 1_000));
            gate.set_pool_valuation(
                ALT,
                Some(PoolValuation {
                    numerator: 1,
                    denominator: 1,
                }),
            )
            .unwrap();
            place(&mut gate, &host, 2, &ord);
            gate.set_pool_valuation(ALT, None).unwrap();
            assert_eq!(
                reserve(&mut gate, &host, &ord).unwrap_err(),
                RejectReason::PoolValuationMissing
            );
        }
    }
}

#[test]
fn valuation_converts_with_one_upward_rounding() {
    let (mut gate, _) = pooled_gate(pool(ALT, 9, 1));
    // 1_001 * 2 / 3 = 667.33, so the notional counts as 668.
    gate.set_pool_valuation(
        ALT,
        Some(PoolValuation {
            numerator: 2,
            denominator: 3,
        }),
    )
    .unwrap();
    let host = Host::new(1_000_000, 1_000_000);
    let ord = order(I_ALT, Side::Buy, 1, 1_001);
    limit_all(&mut gate, gross_limit(667));
    assert_eq!(
        reserve(&mut gate, &host, &ord).unwrap_err(),
        RejectReason::GrossNotionalExceeded
    );
    limit_all(&mut gate, gross_limit(668));
    let hold = reserve(&mut gate, &host, &ord).unwrap();
    // The reserve stays in the unit of its own pool: a loss of 1 to the mark.
    assert_eq!(hold.reserved_cash(), 1);
    // The unsettled hold counts in the common unit for the other pool.
    assert_eq!(
        reserve(&mut gate, &host, &order(I_MAIN, Side::Buy, 1, 1_000)).unwrap_err(),
        RejectReason::GrossNotionalExceeded
    );
    gate.rollback(hold);
}

#[test]
fn same_unit_pools_add_without_valuation() {
    let (mut gate, _) = pooled_gate(pool(ALT, 0, 1));
    limit_all(&mut gate, gross_limit(15_000));
    let host = Host::new(1_000_000, 1_000_000);
    let hold = reserve(&mut gate, &host, &order(I_ALT, Side::Buy, 10, 1_000)).unwrap();
    assert_eq!(
        reserve(&mut gate, &host, &order(I_MAIN, Side::Buy, 10, 1_000)).unwrap_err(),
        RejectReason::GrossNotionalExceeded
    );
    gate.rollback(hold);
    assert!(
        gate.set_pool_valuation(
            ALT,
            Some(PoolValuation {
                numerator: 1,
                denominator: 1
            })
        )
        .is_err()
    );
}

#[test]
fn recorded_orders_without_valuation_block_later_monetary_limits() {
    let (mut gate, _) = pooled_gate(pool(ALT, 9, 1));
    let host = Host::new(1_000_000, 1_000_000);
    let alt = order(I_ALT, Side::Buy, 10, 1_000);
    let main = order(I_MAIN, Side::Buy, 1, 1_000);

    // No monetary limit yet, so the order is accepted without valuation.
    let hold = reserve(&mut gate, &host, &alt).unwrap();
    limit_all(&mut gate, gross_limit(u128::from(u64::MAX)));
    assert_eq!(
        reserve(&mut gate, &host, &main).unwrap_err(),
        RejectReason::PoolValuationMissing
    );
    gate.commit(hold, OrderId(1));
    assert_eq!(
        reserve(&mut gate, &host, &main).unwrap_err(),
        RejectReason::PoolValuationMissing
    );
    gate.release(OrderId(1));
    place(&mut gate, &host, 2, &main);
}

#[test]
fn counts_and_lots_add_across_pools() {
    let (mut gate, _) = pooled_gate(pool(ALT, 9, 10));
    limit_all(
        &mut gate,
        ScopeLimits {
            aggregates: ScopeAggregateThresholds {
                max_open_orders: Some(2),
                ..ScopeAggregateThresholds::default()
            },
            ..ScopeLimits::default()
        },
    );
    let host = Host::new(1_000_000, 1_000_000);
    place(&mut gate, &host, 1, &order(I_MAIN, Side::Buy, 1, 1_000));
    let hold = reserve(&mut gate, &host, &order(I_ALT, Side::Buy, 1, 1_000)).unwrap();
    assert_eq!(
        reserve(&mut gate, &host, &order(I_MAIN, Side::Buy, 1, 1_000)).unwrap_err(),
        RejectReason::MaxOpenOrdersExceeded
    );
    gate.commit(hold, OrderId(2));
    assert_eq!(gate.scope_orders().open_orders(ScopeKey::Account(ACCT)), 2);
}

// Acceptance 6: the pool of an instrument in use cannot change.
#[test]
fn pool_of_an_instrument_in_use_cannot_change() {
    let (mut gate, _) = pooled_gate(pool(ALT, 0, 1));
    let inst = InstrumentId(I_MAIN);
    let mut host = Host::new(1_000_000, 1_000_000);
    let ord = order(I_MAIN, Side::Buy, 10, 1_100);
    let refused = |gate: &mut AdmissionGate, host: &Host, what: &str| {
        let before = reserved(gate);
        assert!(
            gate.change_instrument_pool(inst, ALT, &[ACCT], host)
                .is_err(),
            "{what}"
        );
        assert!(gate.assign_instrument_pool(inst, ALT).is_err(), "{what}");
        assert_eq!(gate.instrument_pool(inst), Some(MAIN), "{what}");
        assert_eq!(reserved(gate), before, "{what}");
    };

    let hold = reserve(&mut gate, &host, &ord).unwrap();
    refused(&mut gate, &host, "reservation");
    gate.commit(hold, OrderId(1));
    refused(&mut gate, &host, "active order");
    let hold = resize(&mut gate, &host, 1, &ord, 10, 20).unwrap();
    refused(&mut gate, &host, "replacement in progress");
    gate.rollback(hold);
    gate.mark_pending_cancel(OrderId(1)).unwrap();
    refused(&mut gate, &host, "cancel not confirmed");
    gate.release(OrderId(1));

    host.positions.insert(MAIN, vec![position(I_MAIN, 3)]);
    refused(&mut gate, &host, "position");
    // An account the gate has never seen is checked when the host names it.
    let (mut fresh, _) = pooled_gate(pool(ALT, 0, 1));
    assert!(
        fresh
            .change_instrument_pool(inst, ALT, &[AccountId(99)], &host)
            .is_err()
    );

    host.positions.clear();
    gate.change_instrument_pool(inst, ALT, &[], &host).unwrap();
    assert_eq!(gate.instrument_pool(inst), Some(ALT));
    place(&mut gate, &host, 2, &ord);
    assert_eq!(reserved(&gate), [0, 1_000]);
}

#[test]
fn moving_an_idle_instrument_leaves_no_margin_behind() {
    let (mut gate, _) = pooled_gate(pool(ALT, 0, 1));
    gate.pre_register_instruments(ACCT, &[InstrumentId(I_MAIN), InstrumentId(I_ALT)]);
    let mut host = Host::new(1_000, 1_000);
    host.positions.insert(MAIN, vec![position(I_MAIN, 5)]);
    let hold = reserve(&mut gate, &host, &order(I_MAIN, Side::Buy, 1, 1_000)).unwrap();
    gate.rollback(hold);
    // The position was closed elsewhere; the gate still remembers it.
    host.positions.clear();
    gate.change_instrument_pool(InstrumentId(I_MAIN), ALT, &[], &host)
        .unwrap();
    // Each pool can use all of its collateral again.
    gate.assign_instrument_pool(InstrumentId(3), MAIN).unwrap();
    place(&mut gate, &host, 1, &order(3, Side::Buy, 5, 1_100));
    place(&mut gate, &host, 2, &order(I_MAIN, Side::Buy, 5, 1_100));
    assert_eq!(reserved(&gate), [500, 500]);
}

#[test]
fn first_assignment_of_an_instrument_in_use_keeps_the_default_pool() {
    let (mut gate, _) = plain_gate(1);
    let host = Host::new(1_000_000, 1_000_000);
    place(&mut gate, &host, 1, &order(I_MAIN, Side::Buy, 1, 1_100));
    gate.register_collateral_pool(pool(ALT, 0, 1), tiers(1))
        .unwrap();
    assert!(
        gate.assign_instrument_pool(InstrumentId(I_MAIN), ALT)
            .is_err()
    );
    gate.assign_instrument_pool(InstrumentId(I_MAIN), MAIN)
        .unwrap();
    place(&mut gate, &host, 2, &order(I_MAIN, Side::Buy, 1, 1_100));
    assert_eq!(reserved(&gate), [200, 0]);
}

#[test]
fn configuration_errors_are_rejected() {
    let (mut gate, _) = plain_gate(1);
    for (bad, table) in [
        (pool(MAIN, 0, 1), tiers(1)),
        (pool(ALT, 0, 0), tiers(1)),
        (pool(ALT, 0, 10), tiers(1)),
    ] {
        assert!(gate.register_collateral_pool(bad, table).is_err());
    }
    assert!(gate.assign_instrument_pool(InstrumentId(1), ALT).is_err());
    // A failed call does not turn pools on.
    assert_eq!(gate.instrument_pool(InstrumentId(1)), Some(MAIN));
    gate.register_collateral_pool(pool(ALT, 9, 1), tiers(1))
        .unwrap();
    assert!(
        gate.register_collateral_pool(pool(ALT, 9, 1), tiers(1))
            .is_err()
    );
    for (numerator, denominator) in [(0, 1), (1, 0)] {
        let bad = PoolValuation {
            numerator,
            denominator,
        };
        assert!(gate.set_pool_valuation(ALT, Some(bad)).is_err());
    }
    gate.set_default_pool_asset(AssetId(4)).unwrap();
    gate.assign_instrument_pool(InstrumentId(1), MAIN).unwrap();
    let host = Host::new(1_000, 0);
    place(&mut gate, &host, 1, &order(1, Side::Buy, 1, 1_000));
    assert!(gate.set_default_pool_asset(AssetId(5)).is_err());
}

// Saved pool configuration plus a replay of the same calls rebuilds the same state.
#[test]
fn saved_configuration_and_replay_rebuild_the_state() {
    let (mut gate, _) = pooled_gate(pool(ALT, 9, 1));
    gate.set_pool_valuation(
        ALT,
        Some(PoolValuation {
            numerator: 3,
            denominator: 2,
        }),
    )
    .unwrap();
    let saved_pools: Vec<_> = gate.collateral_pools().collect();
    let saved_map: Vec<_> = gate.instrument_pools().collect();

    let (mut copy, _) = plain_gate(1);
    for (p, valuation) in saved_pools {
        if p.id.is_default() {
            copy.set_default_pool_asset(p.asset).unwrap();
        } else {
            copy.register_collateral_pool(p, tiers(p.cash_quantum))
                .unwrap();
            copy.set_pool_valuation(p.id, valuation).unwrap();
        }
    }
    for (inst, p) in saved_map {
        copy.assign_instrument_pool(inst, p).unwrap();
    }

    let host = Host::new(10_000, 10_000);
    for g in [&mut gate, &mut copy] {
        place(g, &host, 1, &order(I_MAIN, Side::Buy, 4, 1_000));
        place(g, &host, 2, &order(I_ALT, Side::Sell, 6, 1_000));
        g.on_fill(OrderId(2), 1, 0, 0);
    }
    assert_eq!(reserved(&gate), reserved(&copy));
    let cloned = gate.clone();
    assert_eq!(reserved(&cloned), reserved(&gate));
    assert_eq!(cloned.order_pool(OrderId(2)), Some(ALT));
    assert_eq!(
        cloned.collateral_pools().collect::<Vec<_>>(),
        copy.collateral_pools().collect::<Vec<_>>()
    );
}

#[derive(Debug, Clone)]
enum Op {
    Reserve(bool, bool, u64, u128),
    Resize(usize, u64),
    Fill(usize, u64),
    Release(usize),
    Position(bool, i64),
    Mark(bool, u128),
}

fn ops() -> impl Strategy<Value = Vec<(Op, bool)>> {
    let op = prop_oneof![
        4 => (any::<bool>(), any::<bool>(), 1_u64..30, 900_u128..1_100)
            .prop_map(|(a, b, q, p)| Op::Reserve(a, b, q, p)),
        2 => (any::<usize>(), 1_u64..30).prop_map(|(i, q)| Op::Resize(i, q)),
        2 => (any::<usize>(), 1_u64..30).prop_map(|(i, q)| Op::Fill(i, q)),
        1 => any::<usize>().prop_map(Op::Release),
        1 => (any::<bool>(), -20_i64..20).prop_map(|(a, l)| Op::Position(a, l)),
        1 => (any::<bool>(), 900_u128..1_100).prop_map(|(a, m)| Op::Mark(a, m)),
    ];
    prop::collection::vec((op, any::<bool>()), 1..40)
}

/// Same decision and amount, and the same settlement, on two gates.
fn settle_both(
    a: (&mut AdmissionGate, Result<AdmissionHold, RejectReason>),
    b: (&mut AdmissionGate, Result<AdmissionHold, RejectReason>),
    id: u64,
    commit: bool,
) -> bool {
    match (a.1, b.1) {
        (Ok(ha), Ok(hb)) => {
            assert_eq!(ha.reserved_cash(), hb.reserved_cash());
            if commit {
                a.0.commit(ha, OrderId(id));
                b.0.commit(hb, OrderId(id));
            } else {
                a.0.rollback(ha);
                b.0.rollback(hb);
            }
            commit
        }
        (Err(ra), Err(rb)) => {
            assert_eq!(ra, rb);
            false
        }
        (x, y) => panic!("decisions differ: {x:?} against {y:?}"),
    }
}

fn fresh(gate: &AdmissionGate) -> AdmissionGate {
    // A clone drops cached totals, so its next evaluation is a full one.
    gate.clone()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    // Acceptance 1 (one pool equals a gate that never heard of pools), isolation, and the
    // equality of the incremental path and a full evaluation.
    #[test]
    fn pools_equal_independent_gates(ops in ops(), quantum in prop_oneof![Just(1_u128), Just(7)]) {
        let (mut pooled, _) = plain_gate(1);
        pooled.register_collateral_pool(pool(ALT, 9, quantum), tiers(quantum)).unwrap();
        pooled.assign_instrument_pool(InstrumentId(I_MAIN), MAIN).unwrap();
        pooled.assign_instrument_pool(InstrumentId(I_ALT), ALT).unwrap();
        // One gate without pools for each pool.
        let mut single = [plain_gate(1).0, plain_gate(quantum).0];
        let mut host = Host::new(4_000, 4_000);
        // The host of the gate without pools shows the figures of `ALT` as its only ones.
        let mut alt_host = Host::new(4_000, 0);
        let mut live: Vec<(u64, NewOrderInput, u64)> = Vec::new();
        let mut next = 1_u64;
        let mut marks = [1_000_u128; 2];

        for (op, commit) in ops {
            match op {
                Op::Reserve(alt, buy, qty, price) => {
                    let k = usize::from(alt);
                    let mut ord = order(
                        if alt { I_ALT } else { I_MAIN },
                        if buy { Side::Buy } else { Side::Sell },
                        qty,
                        price,
                    );
                    ord.mark_price_ticks = marks[k];
                    let own = if alt { &alt_host } else { &host };
                    let mut full = fresh(&pooled);
                    let rf = reserve(&mut full, &host, &ord);
                    let ra = reserve(&mut pooled, &host, &ord);
                    match (&ra, &rf) {
                        (Ok(a), Ok(f)) => prop_assert_eq!(a.reserved_cash(), f.reserved_cash()),
                        (Err(a), Err(f)) => prop_assert_eq!(a, f),
                        _ => prop_assert!(false, "incremental and full evaluation differ"),
                    }
                    if let Ok(h) = rf {
                        full.rollback(h);
                    }
                    let rb = reserve(&mut single[k], own, &ord);
                    if settle_both((&mut pooled, ra), (&mut single[k], rb), next, commit) {
                        live.push((next, ord, qty));
                    }
                    next += 1;
                }
                Op::Resize(i, qty) if !live.is_empty() => {
                    let i = i % live.len();
                    let (id, ord, remaining) = live[i];
                    let k = usize::from(ord.instrument_id.0 == I_ALT);
                    let own = if k == 1 { &alt_host } else { &host };
                    let ra = resize(&mut pooled, &host, id, &ord, remaining, qty);
                    let rb = resize(&mut single[k], own, id, &ord, remaining, qty);
                    if settle_both((&mut pooled, ra), (&mut single[k], rb), id, commit) {
                        live[i].2 = qty;
                    }
                }
                Op::Fill(i, qty) if !live.is_empty() => {
                    let i = i % live.len();
                    let (id, ord, remaining) = live[i];
                    let k = usize::from(ord.instrument_id.0 == I_ALT);
                    let qty = qty.min(remaining);
                    pooled.on_fill(OrderId(id), qty, 0, 0);
                    single[k].on_fill(OrderId(id), qty, 0, 0);
                    live[i].2 -= qty;
                    if live[i].2 == 0 {
                        live.remove(i);
                    }
                }
                Op::Release(i) if !live.is_empty() => {
                    let (id, ord, _) = live.remove(i % live.len());
                    pooled.release(OrderId(id));
                    single[usize::from(ord.instrument_id.0 == I_ALT)].release(OrderId(id));
                }
                Op::Position(alt, lots) => {
                    let inst = if alt { I_ALT } else { I_MAIN };
                    let mut p = position(inst, lots);
                    p.mark_price_ticks = marks[usize::from(alt)];
                    host.positions.insert(if alt { ALT } else { MAIN }, vec![p]);
                    if alt {
                        alt_host.positions.insert(MAIN, vec![p]);
                    }
                }
                Op::Mark(alt, mark) => {
                    let k = usize::from(alt);
                    marks[k] = mark;
                    let inst = InstrumentId(if alt { I_ALT } else { I_MAIN });
                    pooled.update_mark(inst, mark, 1_000);
                    single[k].update_mark(inst, mark, 1_000);
                    let key = if alt { ALT } else { MAIN };
                    for p in host.positions.get_mut(&key).into_iter().flatten() {
                        p.mark_price_ticks = mark;
                    }
                    if alt {
                        for p in alt_host.positions.get_mut(&MAIN).into_iter().flatten() {
                            p.mark_price_ticks = mark;
                        }
                    }
                }
                Op::Resize(..) | Op::Fill(..) | Op::Release(_) => {}
            }
            prop_assert_eq!(
                reserved(&pooled),
                [single[0].account_reserved(ACCT).0, single[1].account_reserved(ACCT).0]
            );
        }
        for (id, _, _) in live {
            pooled.release(OrderId(id));
        }
        prop_assert_eq!(reserved(&pooled), [0, 0]);
    }
}

#[cfg(feature = "margin")]
mod oracle {
    use super::*;
    use risk_rs::{
        FeeTreatment, FillSubsetSemantics, IncrementalAccountCache, LinearMarginTier, MarginOracle,
        MarginQuery, MarginRsOracle,
    };

    fn oracle(p: CollateralPool, asset: &str) -> MarginRsOracle {
        let table = [LinearMarginTier {
            floor_notional: 0,
            im_bps: 1_000,
            mm_bps: 500,
        }];
        MarginRsOracle::new_for_pool(table, 0, p, asset, FillSubsetSemantics::WorstCaseFillSubset)
            .unwrap()
    }

    #[test]
    fn oracle_uses_the_asset_of_its_pool() {
        let alt = pool(ALT, 9, 1);
        let positions = [position(I_ALT, 10)];
        let query = MarginQuery {
            account: ACCT,
            collateral_quanta: 10_000,
            fee_treatment: FeeTreatment::RestingFeesIncluded,
            positions: &positions,
            pool: alt,
            ..MarginQuery::default()
        };
        let own = oracle(alt, "USDT");
        assert_eq!(own.pool(), alt);
        assert_eq!(
            own.evaluate_margin(&query)
                .unwrap()
                .initial_margin_positions_only,
            1_000
        );
        for other in [pool(ALT, 8, 1), pool(ALT, 9, 10)] {
            assert!(oracle(other, "USDT").evaluate_margin(&query).is_err());
        }
        let default_query = MarginQuery {
            pool: CollateralPool::default(),
            ..query
        };
        assert!(own.evaluate_margin(&default_query).is_err());
        assert!(
            oracle(CollateralPool::default(), "USDC")
                .evaluate_margin(&default_query)
                .is_ok()
        );
    }

    #[test]
    fn gate_and_cache_agree_with_the_oracle_of_the_pool() {
        let alt = pool(ALT, 9, 1);
        let own = oracle(alt, "USDT");
        let wrong = oracle(CollateralPool::default(), "USDC");
        let mut host = Host::new(0, 2_000);
        host.positions.insert(ALT, vec![position(I_ALT, 5)]);
        let mut cache = IncrementalAccountCache::new(
            ACCT,
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers(1),
        )
        .unwrap()
        .with_pool(alt)
        .unwrap();
        assert_eq!(cache.pool(), alt);
        assert!(cache.clone().with_pool(pool(ALT, 9, 2)).is_err());
        cache.rebuild(&host.positions[&ALT], &[], 1);

        for (qty, accepted) in [(15, true), (16, false)] {
            let ord = order(I_ALT, Side::Buy, qty, 1_000);
            let (mut gate, _) = pooled_gate(alt);
            let mut with = |o: Option<&dyn MarginOracle>| {
                let res = gate.reserve(
                    &ctx(ACCT, I_ALT),
                    &ord,
                    &host,
                    &host,
                    &ZeroFeeModel,
                    o,
                    None,
                    TimestampNs(1),
                );
                res.map(|hold| gate.rollback(hold))
            };
            assert_eq!(with(None).is_ok(), accepted);
            assert_eq!(with(Some(&own)).is_ok(), accepted);
            assert!(with(Some(&wrong)).is_err());
        }
    }
}
