//! Issue #271: isolated margin, with and without withdrawal.

use std::collections::BTreeMap;

use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    AdmissionHold, AssetId, BucketMargin, CollateralPool, FeeTreatment, FillSubsetSemantics,
    InstrumentId, InstrumentKind, IsolatedFill, IsolatedMargin, Leverage, LinearTierTable,
    MarginBucket, MarginMode, NewOrderInput, OrderId, OrderShape, PoolId, PositionEntry,
    PrivilegedOrigin, ProportionalFeeModel, RejectReason, RiskContext, RiskError,
    ScopeExposureView, ScopeKey, Side, StrategyId, TimestampNs, UnderlyingId, VenueId,
    ZeroFeeModel,
};

const ACCT: AccountId = AccountId(1);
const POOL: PoolId = PoolId::DEFAULT;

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

fn position(instrument: u64, lots: i64, mark: u128) -> PositionEntry {
    PositionEntry {
        instrument_id: InstrumentId(instrument),
        kind: InstrumentKind::LinearFutureOrPerp,
        position_lots: lots,
        basis_quanta: 0,
        mark_price_ticks: mark,
        index_price_ticks: mark,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
    }
}

/// Instrument in cross mode, and two that the tests isolate.
const X: u64 = 1;
const A: u64 = 2;
const B: u64 = 3;

#[derive(Default)]
struct Host {
    collateral: i128,
    cross: Vec<PositionEntry>,
    isolated: BTreeMap<u64, IsolatedMargin>,
}

impl Host {
    fn new(collateral: i128) -> Self {
        Self {
            collateral,
            isolated: BTreeMap::from([
                (A, IsolatedMargin::default()),
                (B, IsolatedMargin::default()),
            ]),
            ..Self::default()
        }
    }

    fn isolate(&mut self, instrument: u64, lots: i64, balance: i128) {
        self.isolated.insert(
            instrument,
            IsolatedMargin {
                collateral_quanta: balance,
                position: (lots != 0).then(|| position(instrument, lots, 1_000)),
            },
        );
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
    fn position_lots(&self, _: AccountId, instrument: InstrumentId) -> Result<i64, RiskError> {
        let isolated = self.isolated.get(&instrument.0).map(|m| m.position_lots());
        Ok(isolated.filter(|&lots| lots != 0).unwrap_or_else(|| {
            self.cross
                .iter()
                .filter(|p| p.instrument_id == instrument)
                .map(|p| p.position_lots)
                .sum()
        }))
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

/// Gate with an initial margin of 10 % and a maintenance margin of 5 %: one lot needs 100.
fn plain_gate() -> AdmissionGate {
    AdmissionGate::new(
        AdmissionGateConfig::default(),
        LinearTierTable::flat(1_000, 500, 1).unwrap(),
    )
    .unwrap()
    .0
}

/// `A` and `B` are isolated.
fn isolated_gate() -> AdmissionGate {
    let mut gate = plain_gate();
    for (instrument, mode) in [
        (A, MarginMode::Isolated),
        (B, MarginMode::IsolatedNoWithdrawal),
    ] {
        gate.set_margin_mode(ACCT, InstrumentId(instrument), mode, &Host::new(0))
            .unwrap();
    }
    gate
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

fn place(gate: &mut AdmissionGate, host: &Host, id: u64, ord: &NewOrderInput) {
    let hold = reserve(gate, host, ord).unwrap();
    gate.try_commit(hold, OrderId(id)).unwrap();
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

fn figures(gate: &mut AdmissionGate, host: &Host, bucket: MarginBucket) -> BucketMargin {
    gate.bucket_margin(ACCT, bucket, host, &ZeroFeeModel, None)
        .unwrap()
}

fn pool_free(gate: &mut AdmissionGate, host: &Host) -> i128 {
    figures(gate, host, MarginBucket::Pool(POOL)).free_quanta
}

fn isolated(gate: &mut AdmissionGate, host: &Host, instrument: u64) -> BucketMargin {
    figures(gate, host, MarginBucket::Isolated(InstrumentId(instrument)))
}

fn rejects(result: Result<AdmissionHold, RejectReason>, reason: RejectReason) {
    assert_eq!(result.unwrap_err(), reason);
}

fn fill(side: Side, qty: u64, price: u128, lots: i64, margin: i128) -> IsolatedFill {
    IsolatedFill {
        instrument_id: InstrumentId(A),
        side,
        qty_lots: qty,
        price_ticks: price,
        mark_price_ticks: 1_000,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        position_lots: lots,
        margin_quanta: margin,
        realized_pnl_quanta: 0,
        fee_quanta: 0,
    }
}

// The reservation covers the transfer from admission until the last lot is gone.
#[test]
fn an_opening_order_reserves_its_margin_in_the_pool() {
    let mut gate = isolated_gate();
    let mut host = Host::new(1_000);
    rejects(
        reserve(&mut gate, &host, &order(A, Side::Buy, 11, 1_000)),
        RejectReason::InsufficientCollateral,
    );
    assert_eq!(pool_free(&mut gate, &host), 1_000);

    let hold = reserve(&mut gate, &host, &order(A, Side::Buy, 10, 1_000)).unwrap();
    assert_eq!(pool_free(&mut gate, &host), 0);
    for instrument in [X, B] {
        rejects(
            reserve(&mut gate, &host, &order(instrument, Side::Buy, 1, 1_000)),
            RejectReason::InsufficientCollateral,
        );
    }
    gate.rollback(hold);
    assert_eq!(pool_free(&mut gate, &host), 1_000);

    place(&mut gate, &host, 1, &order(A, Side::Buy, 10, 1_000));
    // Partial fill: the host moves the margin of 4 lots and the rest stays reserved.
    let moved = gate
        .settle_isolated_fill(ACCT, &fill(Side::Buy, 4, 1_000, 0, 0))
        .unwrap();
    assert_eq!((moved.from_pool_quanta, moved.margin_quanta), (400, 400));
    gate.on_fill(OrderId(1), 4, 0, 0);
    host.collateral -= moved.from_pool_quanta;
    host.isolate(A, 4, moved.margin_quanta);
    assert_eq!(isolated(&mut gate, &host, A).reserved_quanta, 600);
    assert_eq!(pool_free(&mut gate, &host), 0);

    // The cancel keeps the reserve until the venue confirms it.
    gate.mark_pending_cancel(OrderId(1)).unwrap();
    assert_eq!(pool_free(&mut gate, &host), 0);
    gate.release(OrderId(1));
    assert_eq!(pool_free(&mut gate, &host), 600);
    assert_eq!(gate.isolated_reserved(ACCT, InstrumentId(A)), (0, 0));
}

// Acceptance 2.
#[test]
fn a_loss_stays_in_its_isolated_position() {
    let mut gate = isolated_gate();
    let mut host = Host::new(2_000);
    host.cross = vec![position(X, 5, 1_000)];
    host.isolate(A, 10, 1_000);
    host.isolate(B, -10, 1_500);
    place(&mut gate, &host, 1, &order(A, Side::Buy, 2, 1_000));
    let pool = figures(&mut gate, &host, MarginBucket::Pool(POOL));
    let other = isolated(&mut gate, &host, B);
    assert_eq!((pool.reserved_quanta, pool.free_quanta), (200, 1_300));

    for balance in [5_000, 500, 0, -3_000] {
        host.isolated.get_mut(&A).unwrap().collateral_quanta = balance;
        assert_eq!(figures(&mut gate, &host, MarginBucket::Pool(POOL)), pool);
        assert_eq!(isolated(&mut gate, &host, B), other);
        let own = isolated(&mut gate, &host, A);
        assert_eq!(own.free_quanta, balance - 1_000);
        assert_eq!(own.margin.maintenance_margin, 500);
        // The same orders pass and fail in the pool and in the other position.
        for instrument in [X, B] {
            let side = if instrument == X {
                Side::Buy
            } else {
                Side::Sell
            };
            let hold = reserve(&mut gate, &host, &order(instrument, side, 13, 1_000)).unwrap();
            gate.rollback(hold);
            rejects(
                reserve(&mut gate, &host, &order(instrument, side, 14, 1_000)),
                RejectReason::InsufficientCollateral,
            );
        }
    }
}

#[test]
fn profit_of_an_isolated_position_is_not_free_collateral_of_the_pool() {
    let mut gate = isolated_gate();
    let mut host = Host::new(100);
    host.isolate(A, 10, 1_000_000);
    assert_eq!(pool_free(&mut gate, &host), 100);
    // Neither another instrument nor an increase of the same position can use it.
    for instrument in [X, A] {
        rejects(
            reserve(&mut gate, &host, &order(instrument, Side::Buy, 2, 1_000)),
            RejectReason::InsufficientCollateral,
        );
        let hold = reserve(&mut gate, &host, &order(instrument, Side::Buy, 1, 1_000)).unwrap();
        gate.rollback(hold);
    }
}

#[test]
fn an_increase_needs_the_position_to_hold_its_own_margin() {
    let mut gate = isolated_gate();
    let mut host = Host::new(10_000);
    host.isolate(A, 10, 999);
    rejects(
        reserve(&mut gate, &host, &order(A, Side::Buy, 1, 1_000)),
        RejectReason::IsolatedMarginInsufficient,
    );
    // Reductions pass, whatever the balance of the position or of the pool.
    host.collateral = -1;
    host.isolate(A, 10, -50);
    let hold = reserve(&mut gate, &host, &order(A, Side::Sell, 10, 1_000)).unwrap();
    assert_eq!(pool_free(&mut gate, &host), -1);
    gate.rollback(hold);
}

// Acceptance 3: a flip reserves margin of the whole new side, the loss to the mark and fees.
#[test]
fn a_flip_reserves_the_whole_new_side() {
    let fees = ProportionalFeeModel {
        max_rate_bps: 100,
        flat_per_fill_quanta: 0,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    };
    let mut gate = isolated_gate();
    let ord = order(A, Side::Sell, 25, 990);
    let attempt = |gate: &mut AdmissionGate, host: &Host| {
        gate.reserve(
            &ctx(ACCT, A),
            &ord,
            host,
            host,
            &fees,
            None,
            None,
            TimestampNs(1),
        )
    };
    let mut host = Host::new(0);
    host.isolate(A, 10, 1_000);
    // 15 new lots need 1_500; 25 lots lose 10 each to the mark; fees are about 10 per lot.
    host.collateral = 1_999;
    rejects(
        attempt(&mut gate, &host),
        RejectReason::InsufficientCollateral,
    );
    host.collateral = 2_100;
    let hold = attempt(&mut gate, &host).unwrap();
    gate.commit(hold, OrderId(1));
    let reserved = isolated(&mut gate, &host, A).reserved_quanta;
    assert!((1_990..=2_100).contains(&reserved), "{reserved}");

    // The old side lost everything and more: the new side is still funded, and the loss is not
    // charged to the pool.
    let settled = gate
        .settle_isolated_fill(
            ACCT,
            &IsolatedFill {
                realized_pnl_quanta: -1_200,
                fee_quanta: 248,
                ..fill(Side::Sell, 25, 990, 10, 1_000)
            },
        )
        .unwrap();
    assert_eq!((settled.closed_lots, settled.opened_lots), (10, 15));
    assert_eq!(settled.shortfall_quanta, 200);
    assert_eq!(settled.to_pool_quanta, 0);
    assert_eq!(settled.margin_quanta, 1_500 + 150);
    assert_eq!(settled.from_pool_quanta, 1_650 + 248);
    assert!(settled.from_pool_quanta <= reserved);
}

// A hold that only reduces becomes a flip when the position shrinks at the host.
#[test]
fn resting_reductions_reserve_margin_once_they_can_flip() {
    let mut gate = isolated_gate();
    let mut host = Host::new(1_000);
    host.isolate(A, 10, 1_000);
    place(&mut gate, &host, 1, &order(A, Side::Sell, 10, 1_000));
    assert_eq!(pool_free(&mut gate, &host), 1_000);
    host.isolate(A, 4, 400);
    // Ten sells on a long of 4 may open a short of 6.
    assert_eq!(pool_free(&mut gate, &host), 400);
    rejects(
        reserve(&mut gate, &host, &order(X, Side::Buy, 5, 1_000)),
        RejectReason::InsufficientCollateral,
    );
}

// Acceptance 3: resize, and its rejection without partial changes.
#[test]
fn resize_follows_the_isolated_bucket() {
    let mut gate = isolated_gate();
    let host = Host::new(1_000);
    let ord = order(A, Side::Buy, 4, 1_000);
    place(&mut gate, &host, 1, &ord);
    rejects(
        resize(&mut gate, &host, 1, &ord, 4, 11),
        RejectReason::InsufficientCollateral,
    );
    assert_eq!(pool_free(&mut gate, &host), 600);

    let hold = resize(&mut gate, &host, 1, &ord, 4, 10).unwrap();
    assert_eq!(pool_free(&mut gate, &host), 0);
    gate.rollback(hold);
    assert_eq!(pool_free(&mut gate, &host), 600);

    let hold = resize(&mut gate, &host, 1, &ord, 4, 2).unwrap();
    assert_eq!(pool_free(&mut gate, &host), 600);
    gate.commit(hold, OrderId(1));
    assert_eq!(pool_free(&mut gate, &host), 800);
}

// Acceptance 7.
#[test]
fn the_mode_cannot_change_while_the_instrument_is_in_use() {
    let inst = InstrumentId(A);
    for start in [MarginMode::Cross, MarginMode::Isolated] {
        for target in [MarginMode::IsolatedNoWithdrawal, MarginMode::Cross] {
            if start == target {
                continue;
            }
            let mut gate = plain_gate();
            let mut host = Host::new(10_000);
            gate.set_margin_mode(ACCT, inst, start, &host).unwrap();
            let in_use = |gate: &mut AdmissionGate, host: &Host| {
                let before = (
                    pool_free(gate, host),
                    gate.margin_modes().collect::<Vec<_>>(),
                );
                assert_eq!(
                    gate.set_margin_mode(ACCT, inst, target, host),
                    Err(RejectReason::MarginModeInUse)
                );
                let after = (
                    pool_free(gate, host),
                    gate.margin_modes().collect::<Vec<_>>(),
                );
                assert_eq!(before, after);
            };
            let ord = order(A, Side::Buy, 2, 1_000);

            let hold = reserve(&mut gate, &host, &ord).unwrap();
            in_use(&mut gate, &host);
            gate.commit(hold, OrderId(1));
            in_use(&mut gate, &host);
            let replacement = resize(&mut gate, &host, 1, &ord, 2, 3).unwrap();
            in_use(&mut gate, &host);
            gate.rollback(replacement);
            gate.mark_pending_cancel(OrderId(1)).unwrap();
            in_use(&mut gate, &host);
            // A filled order is live until the host releases it.
            gate.on_fill(OrderId(1), 2, 0, 0);
            in_use(&mut gate, &host);
            gate.release(OrderId(1));

            if start == MarginMode::Cross {
                host.cross = vec![position(A, 1, 1_000)];
            } else {
                host.isolate(A, 1, 100);
            }
            in_use(&mut gate, &host);
            host.cross.clear();
            host.isolate(A, 0, 0);
            if start.is_isolated() {
                // Margin left behind would belong to no bucket.
                host.isolate(A, 0, 1);
                in_use(&mut gate, &host);
                host.isolate(A, 0, 0);
            }
            gate.set_margin_mode(ACCT, inst, target, &host).unwrap();
            assert_eq!(gate.margin_mode(ACCT, inst), target);
        }
    }
}

#[test]
fn deposits_and_withdrawals() {
    let mut gate = isolated_gate();
    let mut host = Host::new(1_000);
    host.isolate(A, 10, 1_600);
    host.isolate(B, 10, 1_600);
    place(&mut gate, &host, 1, &order(X, Side::Buy, 4, 1_000));
    let deposit = |gate: &mut AdmissionGate, host: &Host, inst, amount| {
        gate.check_isolated_deposit(ACCT, InstrumentId(inst), amount, host, &ZeroFeeModel, None)
    };
    for inst in [A, B] {
        assert_eq!(deposit(&mut gate, &host, inst, 600), Ok(()));
        assert_eq!(
            deposit(&mut gate, &host, inst, 601),
            Err(RejectReason::InsufficientCollateral)
        );
        assert_eq!(
            deposit(&mut gate, &host, inst, 0),
            Err(RejectReason::InvalidState)
        );
    }
    assert_eq!(
        deposit(&mut gate, &host, X, 1),
        Err(RejectReason::MarginModeUnsupported)
    );

    let withdraw = |gate: &mut AdmissionGate, host: &Host, inst, amount, requirement| {
        gate.check_isolated_withdrawal(
            ACCT,
            InstrumentId(inst),
            amount,
            requirement,
            host,
            &ZeroFeeModel,
            None,
        )
    };
    assert_eq!(withdraw(&mut gate, &host, A, 400, 1_200), Ok(()));
    assert_eq!(
        withdraw(&mut gate, &host, A, 401, 1_200),
        Err(RejectReason::IsolatedMarginInsufficient)
    );
    // A requirement below the initial margin does not let the position go under it.
    assert_eq!(withdraw(&mut gate, &host, A, 600, 0), Ok(()));
    assert_eq!(
        withdraw(&mut gate, &host, A, 601, 0),
        Err(RejectReason::IsolatedMarginInsufficient)
    );
    assert_eq!(
        withdraw(&mut gate, &host, B, 1, 0),
        Err(RejectReason::IsolatedWithdrawalNotAllowed)
    );
    assert_eq!(
        withdraw(&mut gate, &host, X, 1, 0),
        Err(RejectReason::MarginModeUnsupported)
    );
}

// Acceptance 6, and the direction of the rounding.
#[test]
fn partial_reductions_leave_no_residue() {
    let gate = isolated_gate();
    for (lots, margin) in [(7_i64, 1_000_i128), (-7, 1_000), (3, 1), (10, 7)] {
        let side = if lots > 0 { Side::Sell } else { Side::Buy };
        let (mut left, mut balance, mut returned) = (lots, margin, 0);
        while left != 0 {
            let out = gate
                .settle_isolated_fill(ACCT, &fill(side, 1, 1_000, left, balance))
                .unwrap();
            let before = (i128::from(left.unsigned_abs()), balance);
            left -= left.signum();
            balance = out.margin_quanta;
            returned += out.to_pool_quanta;
            assert!(balance * before.0 >= before.1 * i128::from(left.unsigned_abs()));
        }
        assert_eq!((balance, returned), (0, margin));
    }
}

#[test]
fn a_mode_without_withdrawal_still_releases_margin_on_a_reduction() {
    let gate = isolated_gate();
    let out = gate
        .settle_isolated_fill(
            ACCT,
            &IsolatedFill {
                instrument_id: InstrumentId(B),
                realized_pnl_quanta: 30,
                fee_quanta: 5,
                ..fill(Side::Sell, 4, 1_000, 10, 1_000)
            },
        )
        .unwrap();
    assert_eq!((out.to_pool_quanta, out.margin_quanta), (425, 600));
    // A loss beyond the released part is taken from what stays, not from the pool.
    let out = gate
        .settle_isolated_fill(
            ACCT,
            &IsolatedFill {
                realized_pnl_quanta: -500,
                ..fill(Side::Sell, 4, 1_000, 10, 1_000)
            },
        )
        .unwrap();
    assert_eq!((out.to_pool_quanta, out.margin_quanta), (0, 500));
    assert_eq!(out.shortfall_quanta, 0);
}

#[test]
fn leverage_of_an_isolated_position_is_checked_against_its_balance() {
    let inst = InstrumentId(A);
    let mut gate = isolated_gate();
    let mut host = Host::new(300);
    host.isolate(A, 10, 1_500);
    place(&mut gate, &host, 1, &order(A, Side::Buy, 2, 1_000));
    let mut set = |host: &Host, whole| {
        gate.set_leverage(
            ACCT,
            inst,
            Some(Leverage::new(whole, 1).unwrap()),
            host,
            &ZeroFeeModel,
            None,
        )
        .map(|()| gate.margin_bucket(ACCT, inst))
    };
    // Five times: the position needs 2_000 and holds 1_500, whatever the pool has.
    let rich = Host {
        collateral: 1_000_000,
        isolated: host.isolated.clone(),
        ..Host::default()
    };
    assert_eq!(set(&rich, 5), Err(RejectReason::IsolatedMarginInsufficient));
    // With the balance, the orders need 400 of the pool, which has 300.
    host.isolate(A, 10, 2_000);
    assert_eq!(set(&host, 5), Err(RejectReason::InsufficientCollateral));
    host.collateral = 400;
    assert_eq!(set(&host, 5), Ok(Some(MarginBucket::Isolated(inst))));
    assert_eq!(isolated(&mut gate, &host, A).reserved_quanta, 400);

    // The pool counts what isolated orders reserve.
    host.cross = vec![position(X, 1, 1_000)];
    host.collateral = 599;
    let change = |gate: &mut AdmissionGate, host: &Host| {
        gate.set_leverage(
            ACCT,
            InstrumentId(X),
            Some(Leverage::new(5, 1).unwrap()),
            host,
            &ZeroFeeModel,
            None,
        )
    };
    assert_eq!(
        change(&mut gate, &host),
        Err(RejectReason::InsufficientCollateral)
    );
    host.collateral = 600;
    assert_eq!(change(&mut gate, &host), Ok(()));
}

#[test]
fn leverage_follows_the_instrument_between_modes() {
    let inst = InstrumentId(A);
    let mut gate = plain_gate();
    let host = Host::new(0);
    let chosen = Some(Leverage::new(4, 1).unwrap());
    gate.restore_leverage(ACCT, inst, chosen);
    gate.pre_register_account_line(ACCT, inst);
    for mode in [
        MarginMode::Isolated,
        MarginMode::IsolatedNoWithdrawal,
        MarginMode::Cross,
        MarginMode::Isolated,
    ] {
        gate.set_margin_mode(ACCT, inst, mode, &host).unwrap();
        assert_eq!(gate.leverage(ACCT, inst), chosen);
        assert_eq!(gate.leverages().count(), 1);
    }
}

#[test]
fn host_views_that_do_not_separate_the_positions_fail_closed() {
    let mut gate = isolated_gate();
    let mut host = Host::new(10_000);
    // An isolated position inside the slice of the pool.
    host.cross = vec![position(A, 1, 1_000)];
    rejects(
        reserve(&mut gate, &host, &order(X, Side::Buy, 1, 1_000)),
        RejectReason::CollateralPoolMismatch,
    );
    host.cross.clear();
    // No figures, or figures of another instrument.
    host.isolated.remove(&A);
    rejects(
        reserve(&mut gate, &host, &order(A, Side::Buy, 1, 1_000)),
        RejectReason::InvalidState,
    );
    host.isolated.insert(
        A,
        IsolatedMargin {
            collateral_quanta: 0,
            position: Some(position(B, 1, 1_000)),
        },
    );
    rejects(
        reserve(&mut gate, &host, &order(A, Side::Buy, 1, 1_000)),
        RejectReason::InvalidState,
    );
    let spot = NewOrderInput {
        kind: InstrumentKind::Spot,
        ..order(A, Side::Buy, 1, 1_000)
    };
    rejects(
        reserve(&mut gate, &host, &spot),
        RejectReason::MarginModeUnsupported,
    );
}

#[test]
fn privileged_orders_skip_the_checks_and_keep_the_reserves() {
    let (mut gate, cap) = AdmissionGate::new(
        AdmissionGateConfig::default(),
        LinearTierTable::flat(1_000, 500, 1).unwrap(),
    )
    .unwrap();
    let host = Host::new(100);
    gate.set_margin_mode(ACCT, InstrumentId(A), MarginMode::Isolated, &host)
        .unwrap();
    let hold = gate
        .evaluate_privileged(
            &cap.unwrap(),
            PrivilegedOrigin::AdminIntervention,
            &ctx(ACCT, A),
            &order(A, Side::Buy, 5, 1_000),
            &host,
            &ZeroFeeModel,
        )
        .unwrap();
    assert_eq!(pool_free(&mut gate, &host), -400);
    gate.rollback(hold);
    assert_eq!(pool_free(&mut gate, &host), 100);
}

#[test]
fn pools_and_modes_work_together() {
    let mut gate = plain_gate();
    let alt = PoolId(7);
    gate.register_collateral_pool(
        CollateralPool {
            id: alt,
            asset: AssetId(9),
            cash_quantum: 1,
        },
        LinearTierTable::flat(2_000, 500, 1).unwrap(),
    )
    .unwrap();
    let host = Host::new(0);
    assert_eq!(
        gate.set_margin_mode(ACCT, InstrumentId(A), MarginMode::Isolated, &host),
        Err(RejectReason::InstrumentPoolUnassigned)
    );
    gate.assign_instrument_pool(InstrumentId(A), POOL).unwrap();
    gate.set_margin_mode(ACCT, InstrumentId(A), MarginMode::Isolated, &host)
        .unwrap();

    let mut funded = Host::new(0);
    funded.isolate(A, 0, 1);
    assert!(
        gate.change_instrument_pool(InstrumentId(A), alt, &[], &funded)
            .is_err()
    );
    gate.change_instrument_pool(InstrumentId(A), alt, &[], &host)
        .unwrap();
    // The bucket uses the tiers of its new pool.
    let out = gate
        .settle_isolated_fill(ACCT, &fill(Side::Buy, 1, 1_000, 0, 0))
        .unwrap();
    assert_eq!(out.from_pool_quanta, 200);
    assert_eq!(isolated(&mut gate, &host, A).pool, alt);
}

// The state is rebuilt from the saved modes and a replay of the orders.
#[test]
fn saved_modes_and_replay_rebuild_the_state() {
    let mut host = Host::new(5_000);
    host.isolate(A, 3, 700);
    let run = |gate: &mut AdmissionGate| {
        place(gate, &host, 1, &order(A, Side::Buy, 4, 1_010));
        place(gate, &host, 2, &order(B, Side::Sell, 6, 1_000));
        place(gate, &host, 3, &order(X, Side::Sell, 5, 1_000));
        gate.on_fill(OrderId(2), 2, 0, 0);
    };
    let mut gate = isolated_gate();
    gate.restore_leverage(ACCT, InstrumentId(A), Some(Leverage::new(5, 1).unwrap()));
    let modes: Vec<_> = gate.margin_modes().collect();
    let leverages: Vec<_> = gate.leverages().collect();
    run(&mut gate);

    let mut copy = plain_gate();
    for (account, instrument, mode) in modes {
        copy.restore_margin_mode(account, instrument, mode).unwrap();
    }
    for (account, entry) in leverages {
        copy.restore_leverage(account, entry.instrument_id, Some(entry.leverage));
    }
    run(&mut copy);
    let all = |gate: &mut AdmissionGate| {
        let mut seen = Vec::new();
        let pool = gate
            .account_margins(ACCT, POOL, &host, &ZeroFeeModel, None, &mut |b| {
                seen.push(*b);
            })
            .unwrap();
        seen.push(pool);
        seen
    };
    let expected = all(&mut gate);
    assert_eq!(expected.len(), 3);
    assert_eq!(all(&mut copy), expected);
    assert_eq!(all(&mut gate.clone()), expected);
    assert_eq!(
        copy.restore_margin_mode(ACCT, InstrumentId(A), MarginMode::Cross),
        Err(RejectReason::MarginModeInUse)
    );
}

// Configuration with the other fill semantics and fee treatment.
#[test]
fn all_orders_filled_semantics_reserve_the_net_opening() {
    let config = AdmissionGateConfig {
        fill_subset_semantics: FillSubsetSemantics::AllOrdersFilled,
        fee_treatment: FeeTreatment::Adr0014,
        ..AdmissionGateConfig::default()
    };
    let (mut gate, _) =
        AdmissionGate::new(config, LinearTierTable::flat(1_000, 500, 1).unwrap()).unwrap();
    let mut host = Host::new(300);
    gate.set_margin_mode(ACCT, InstrumentId(A), MarginMode::Isolated, &host)
        .unwrap();
    host.isolate(A, 10, 1_000);
    rejects(
        reserve(&mut gate, &host, &order(A, Side::Buy, 4, 1_000)),
        RejectReason::InsufficientCollateral,
    );
    place(&mut gate, &host, 1, &order(A, Side::Buy, 3, 1_000));
    assert_eq!(pool_free(&mut gate, &host), 0);
}
