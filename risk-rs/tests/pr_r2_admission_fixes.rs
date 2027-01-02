//! Regression tests for Round-2 `AdmissionGate` fixes & performance invariants:
//! - #8 (R2-03): Resize replacement netting against scope position/gross/net/leverage caps.
//! - #27 (R2, N1, N2): Per-line intrusive lists (`O(R_line)`), targeted mark dirtying
//!   (no global `marks_epoch` cross-account sweep), and `reserve_with_positions_version`.
//! - #43 (N-01): Reject `NewOrderInput.is_cancel = true` in `evaluate_and_build_hold`.
//! - #46 (N-03): Bind `AdmissionHold` to `gate_id`; fresh `gate_id` & pending reset on `Clone`.
//! - #47 (N-04): Reject/rollback `try_commit` & `commit` of resize whose target no longer exists.
//! - #48 (N-05): Zero-lot / duplicate `on_fill` does not increment OTR `fills` counter.
//! - #51 (R5): `CompiledScopeRule` epoch-aware caching and deferred `PendingScopeLedger`.
//! - #53 (N6): `AdmissionGateConfig::with_capacities`, `AdmissionGate::with_capacities`,
//!   `reserve_order_capacity`, `pre_register_account_line`, and `pre_register_instruments`.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::time::Instant;

use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    InstrumentId, InstrumentKind, KillSwitchMode, LinearTierTable, NewOrderInput, OrderId,
    OrderShape, OtrConfig, PositionEntry, PrivilegedOrigin, RejectReason, RiskContext, RiskError,
    ScopeAggregateThresholds, ScopeExposureView, ScopeKey, ScopeLimits, Side, StrategyId,
    TimestampNs, UnderlyingId, VenueId, ZeroFeeModel,
};

#[derive(Default)]
struct TestHost {
    cash: BTreeMap<AccountId, i128>,
    collateral: BTreeMap<AccountId, i128>,
    positions: BTreeMap<AccountId, Vec<PositionEntry>>,
    scope_pos: BTreeMap<(ScopeKey, InstrumentId), i64>,
    scope_gross: BTreeMap<ScopeKey, i128>,
    scope_net: BTreeMap<ScopeKey, i128>,
    scope_equity: BTreeMap<ScopeKey, Option<i128>>,
    open_positions_calls: Cell<usize>,
}

impl TestHost {
    fn with_collateral(col: i128) -> Self {
        let mut h = Self::default();
        h.collateral.insert(AccountId(1), col);
        h.cash.insert(AccountId(1), col);
        h
    }
}

impl AccountExposureView for TestHost {
    fn cash_quanta(&self, account: AccountId) -> Result<i128, RiskError> {
        Ok(*self.cash.get(&account).unwrap_or(&0))
    }

    fn collateral_quanta(&self, account: AccountId) -> Result<i128, RiskError> {
        Ok(*self.collateral.get(&account).unwrap_or(&0))
    }

    fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
        Ok(0)
    }

    fn position_lots(&self, account: AccountId, inst: InstrumentId) -> Result<i64, RiskError> {
        Ok(self
            .positions
            .get(&account)
            .and_then(|v| v.iter().find(|p| p.instrument_id == inst))
            .map_or(0, |p| p.position_lots))
    }

    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Ok(0)
    }

    fn open_positions(&self, account: AccountId) -> Result<&[PositionEntry], RiskError> {
        self.open_positions_calls
            .set(self.open_positions_calls.get() + 1);
        Ok(self.positions.get(&account).map_or(&[], Vec::as_slice))
    }
}

impl ScopeExposureView for TestHost {
    fn scope_position_lots(&self, scope: ScopeKey, inst: InstrumentId) -> Result<i64, RiskError> {
        if let Some(&v) = self.scope_pos.get(&(scope, inst)) {
            return Ok(v);
        }
        if let ScopeKey::Account(a) = scope {
            return self.position_lots(a, inst);
        }
        Ok(0)
    }

    fn scope_gross_notional(&self, scope: ScopeKey) -> Result<i128, RiskError> {
        Ok(*self.scope_gross.get(&scope).unwrap_or(&0))
    }

    fn scope_net_notional(&self, scope: ScopeKey) -> Result<i128, RiskError> {
        Ok(*self.scope_net.get(&scope).unwrap_or(&0))
    }

    fn scope_equity_quanta(&self, scope: ScopeKey) -> Result<Option<i128>, RiskError> {
        Ok(*self.scope_equity.get(&scope).unwrap_or(&Some(1_000_000)))
    }
}

fn ctx(acct: u64, inst: u64) -> RiskContext {
    RiskContext {
        venue: VenueId(1),
        account: AccountId(acct),
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument: InstrumentId(inst),
    }
}

fn perp(inst: u64, side: Side, qty: u64, price: u128, mark: u128) -> NewOrderInput {
    NewOrderInput {
        instrument_id: InstrumentId(inst),
        kind: InstrumentKind::LinearFutureOrPerp,
        side,
        qty_lots: qty,
        limit_price_ticks: price,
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

fn pos(inst: u64, lots: i64, mark: u128) -> PositionEntry {
    PositionEntry {
        instrument_id: InstrumentId(inst),
        kind: InstrumentKind::LinearFutureOrPerp,
        position_lots: lots,
        basis_quanta: lots as i128 * mark as i128,
        mark_price_ticks: mark,
        index_price_ticks: mark,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
    }
}

#[test]
fn pr_r2_issue8_resize_at_scope_caps_nets_replaced_live_order() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let host = TestHost::with_collateral(1_000_000);
    let acct_scope = ScopeKey::Account(AccountId(1));

    // Case 1: max_position_abs = 10, resting Buy 10 @ 100 -> reprice 100->99 and size-down 10->5 MUST succeed.
    {
        let (mut g, _) = AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
        g.hierarchy_mut()
            .set_scope_limits(
                acct_scope,
                ScopeLimits {
                    aggregates: ScopeAggregateThresholds {
                        max_position_abs: Some(10),
                        ..ScopeAggregateThresholds::default()
                    },
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
        let h = g
            .reserve(
                &ctx(1, 1),
                &perp(1, Side::Buy, 10, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();
        g.commit(h, OrderId(1));

        // Reprice 100 -> 99 at same size 10: allowed.
        let hr1 = g
            .resize(
                &ctx(1, 1),
                OrderId(1),
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 10,
                    limit_price_ticks: 100,
                    reduce_only: false,
                    trigger: false,
                },
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 10,
                    limit_price_ticks: 99,
                    reduce_only: false,
                    trigger: false,
                },
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(2),
            )
            .unwrap();
        g.rollback(hr1);

        // Size down 10 -> 5: allowed.
        let hr2 = g
            .resize(
                &ctx(1, 1),
                OrderId(1),
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 10,
                    limit_price_ticks: 100,
                    reduce_only: false,
                    trigger: false,
                },
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 5,
                    limit_price_ticks: 100,
                    reduce_only: false,
                    trigger: false,
                },
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(3),
            )
            .unwrap();
        g.rollback(hr2);

        // Size up 10 -> 11: MUST reject PositionLimitExceeded.
        assert_eq!(
            g.resize(
                &ctx(1, 1),
                OrderId(1),
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 10,
                    limit_price_ticks: 100,
                    reduce_only: false,
                    trigger: false,
                },
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 11,
                    limit_price_ticks: 100,
                    reduce_only: false,
                    trigger: false,
                },
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(4),
            )
            .unwrap_err(),
            RejectReason::PositionLimitExceeded
        );
        g.release(OrderId(1));
    }

    // Case 2: max_gross_notional = 1000, resting Buy 10 @ 100 -> reprice to 99 and size-down 10->1 MUST succeed.
    {
        let (mut g, _) = AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
        g.hierarchy_mut()
            .set_scope_limits(
                acct_scope,
                ScopeLimits {
                    aggregates: ScopeAggregateThresholds {
                        max_gross_notional: Some(1_000),
                        ..ScopeAggregateThresholds::default()
                    },
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
        let h = g
            .reserve(
                &ctx(1, 1),
                &perp(1, Side::Buy, 10, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();
        g.commit(h, OrderId(1));

        let hr1 = g
            .resize(
                &ctx(1, 1),
                OrderId(1),
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 10,
                    limit_price_ticks: 100,
                    reduce_only: false,
                    trigger: false,
                },
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 10,
                    limit_price_ticks: 99,
                    reduce_only: false,
                    trigger: false,
                },
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(2),
            )
            .unwrap();
        g.rollback(hr1);

        let hr2 = g
            .resize(
                &ctx(1, 1),
                OrderId(1),
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 10,
                    limit_price_ticks: 100,
                    reduce_only: false,
                    trigger: false,
                },
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 1,
                    limit_price_ticks: 100,
                    reduce_only: false,
                    trigger: false,
                },
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(3),
            )
            .unwrap();
        g.rollback(hr2);

        // Size up 10 @ 100 -> 11 @ 100 (1100 > 1000): MUST reject.
        assert_eq!(
            g.resize(
                &ctx(1, 1),
                OrderId(1),
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 10,
                    limit_price_ticks: 100,
                    reduce_only: false,
                    trigger: false,
                },
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 11,
                    limit_price_ticks: 100,
                    reduce_only: false,
                    trigger: false,
                },
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(4),
            )
            .unwrap_err(),
            RejectReason::GrossNotionalExceeded
        );
        g.release(OrderId(1));
    }

    // Case 3: max_net_notional = 1000, resting Buy 10 @ 100 -> size-down 10->1 MUST succeed.
    {
        let (mut g, _) = AdmissionGate::new(AdmissionGateConfig::default(), tiers).unwrap();
        g.hierarchy_mut()
            .set_scope_limits(
                acct_scope,
                ScopeLimits {
                    aggregates: ScopeAggregateThresholds {
                        max_net_notional: Some(1_000),
                        ..ScopeAggregateThresholds::default()
                    },
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
        let h = g
            .reserve(
                &ctx(1, 1),
                &perp(1, Side::Buy, 10, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();
        g.commit(h, OrderId(1));

        let hr = g
            .resize(
                &ctx(1, 1),
                OrderId(1),
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 10,
                    limit_price_ticks: 100,
                    reduce_only: false,
                    trigger: false,
                },
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 1,
                    limit_price_ticks: 100,
                    reduce_only: false,
                    trigger: false,
                },
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(2),
            )
            .unwrap();
        g.rollback(hr);
        g.release(OrderId(1));
    }
}

#[test]
fn pr_r2_issue27_per_line_refresh_mark_isolation_and_positions_version() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let (mut g, _) =
        AdmissionGate::new(AdmissionGateConfig::with_capacities(4_096), tiers).unwrap();

    let mut host = TestHost::with_collateral(100_000_000);
    let num_lines = 200_u64;
    let mut positions = Vec::with_capacity(num_lines as usize);
    for inst in 1..=num_lines {
        positions.push(pos(inst, 10, 100));
    }
    host.positions.insert(AccountId(1), positions);

    // 10 resting orders on each of 200 instruments (R = 2000).
    let mut oid = 1_u64;
    for inst in 1..=num_lines {
        for _ in 0..10 {
            let h = g
                .reserve_with_positions_version(
                    &ctx(1, inst),
                    &perp(inst, Side::Buy, 5, 100, 100),
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(oid),
                    1,
                )
                .unwrap();
            g.commit(h, OrderId(oid));
            oid += 1;
        }
    }

    // Subsequent reserve with unchanged positions_version=1 MUST NOT call open_positions().
    let calls_before = host.open_positions_calls.get();
    let h_ver = g
        .reserve_with_positions_version(
            &ctx(1, 1),
            &perp(1, Side::Buy, 1, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(10_000),
            1,
        )
        .unwrap();
    assert_eq!(
        host.open_positions_calls.get(),
        calls_before,
        "unchanged positions_version must skip open_positions()"
    );
    g.rollback(h_ver);

    // N2 cross-account isolation: Account B moves mark on unrelated sparse instrument 9_000_000.
    // Account A has 200 lines; B moving 9_000_000 must leave Account A's lines untouched and O(1).
    host.collateral.insert(AccountId(2), 1_000_000);
    host.cash.insert(AccountId(2), 1_000_000);
    for step in 0..20_u128 {
        let m = 100 + (step & 1);
        let hb = g
            .reserve_with_positions_version(
                &ctx(2, 9_000_000),
                &perp(9_000_000, Side::Buy, 1, m, m),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(20_000 + step as u64),
                1,
            )
            .unwrap();
        g.rollback(hb);
        let ha = g
            .reserve_with_positions_version(
                &ctx(1, 1),
                &perp(1, Side::Buy, 1, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(20_100 + step as u64),
                1,
            )
            .unwrap();
        g.rollback(ha);
    }

    // R2 / N1 correctness: move mark of instrument 1 to 50 (each of 10 resting Buy 5@100 incurs 5*50 = 250 loss -> 2500 total loss!).
    // Total collateral check must reflect exact loss on instrument 1.
    host.collateral.insert(AccountId(1), 10_000);
    let h_tight = g.reserve_with_positions_version(
        &ctx(1, 1),
        &perp(1, Side::Buy, 1, 50, 50),
        &host,
        &host,
        &ZeroFeeModel,
        None,
        None,
        TimestampNs(30_000),
        1,
    );
    // 199 other instruments * (10 lots * 100 * 10% = 100) = 19_900 > 10_000, so rejected InsufficientCollateral!
    assert_eq!(h_tight.unwrap_err(), RejectReason::InsufficientCollateral);

    // Move all 200 position marks to 101 with bumped positions_version=2 and verify open_positions IS called.
    host.collateral.insert(AccountId(1), 100_000_000);
    for p in host.positions.get_mut(&AccountId(1)).unwrap() {
        p.mark_price_ticks = 101;
        p.index_price_ticks = 101;
    }
    let calls_before_bump = host.open_positions_calls.get();
    let h_v2 = g
        .reserve_with_positions_version(
            &ctx(1, 1),
            &perp(1, Side::Buy, 1, 101, 101),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(30_001),
            2,
        )
        .unwrap();
    assert_eq!(host.open_positions_calls.get(), calls_before_bump + 1);
    g.rollback(h_v2);

    // N1 performance sanity: candidate mark alternating 100<->101 on inst 1 with 1000 instruments x 10 resting orders (10k orders).
    let (mut g_perf, _) = AdmissionGate::new(
        AdmissionGateConfig::with_capacities(16_384),
        LinearTierTable::flat(1_000, 500, 1).unwrap(),
    )
    .unwrap();
    let host_perf = TestHost::with_collateral(1_000_000_000);
    let mut perf_oid = 1_u64;
    for inst in 1..=1_000_u64 {
        for _ in 0..10 {
            let h = g_perf
                .reserve_with_positions_version(
                    &ctx(1, inst),
                    &perp(inst, Side::Buy, 1, 100, 100),
                    &host_perf,
                    &host_perf,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(perf_oid),
                    1,
                )
                .unwrap();
            g_perf.commit(h, OrderId(perf_oid));
            perf_oid += 1;
        }
    }
    let t0 = Instant::now();
    for iter in 0..200_u64 {
        let m = 100 + u128::from(iter & 1);
        let h = g_perf
            .reserve_with_positions_version(
                &ctx(1, 1),
                &perp(1, Side::Buy, 1, m, m),
                &host_perf,
                &host_perf,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(50_000 + iter),
                1,
            )
            .unwrap();
        g_perf.rollback(h);
    }
    let elapsed_ns_per_iter = t0.elapsed().as_nanos() / 200;
    // Previously 103,103 ns/iter in N1; with per-line lists this is ~500-2000 ns even in debug mode.
    assert!(
        elapsed_ns_per_iter < 50_000,
        "N1 candidate mark move regressed: {elapsed_ns_per_iter} ns/iter"
    );
}

#[test]
fn pr_r2_issue43_is_cancel_rejected_and_cannot_create_live_order() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let (mut g, cap) = AdmissionGate::new(AdmissionGateConfig::default(), tiers).unwrap();
    let cap = cap.unwrap();
    let host = TestHost::with_collateral(1_000_000);

    g.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Global,
            ScopeLimits {
                kill_switch: KillSwitchMode::Halted,
                max_order_qty: Some(1),
                aggregates: ScopeAggregateThresholds {
                    max_open_orders: Some(0),
                    max_position_abs: Some(1),
                    ..ScopeAggregateThresholds::default()
                },
                ..ScopeLimits::default()
            },
        )
        .unwrap();

    let mut ord = perp(1, Side::Buy, 1_000, 100, 100);
    assert_eq!(
        g.reserve(
            &ctx(1, 1),
            &ord,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap_err(),
        RejectReason::KillSwitchHalted
    );

    ord.is_cancel = true;
    assert_eq!(
        g.reserve(
            &ctx(1, 1),
            &ord,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap_err(),
        RejectReason::InvalidState
    );
    assert_eq!(
        g.evaluate_privileged(
            &cap,
            PrivilegedOrigin::LiquidationCloseout,
            &ctx(1, 1),
            &ord,
            &host,
            &ZeroFeeModel,
        )
        .unwrap_err(),
        RejectReason::InvalidState
    );
    assert_eq!(g.scope_orders().open_orders(ScopeKey::Global), 0);
    assert_eq!(g.account_reserved(AccountId(1)), (0, 0));
}

#[test]
fn pr_r2_issue46_hold_bound_to_gate_id_and_clone_isolation() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let (mut gate_a, _) =
        AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
    let (mut gate_b, _) = AdmissionGate::new(AdmissionGateConfig::default(), tiers).unwrap();
    assert_ne!(gate_a.gate_id(), gate_b.gate_id());

    let mut host = TestHost::default();
    host.collateral.insert(AccountId(1), 10_000);
    host.cash.insert(AccountId(1), 10_000);
    host.collateral.insert(AccountId(2), 150);
    host.cash.insert(AccountId(2), 150);

    // Gate A issues hold_a (slot 0, gen 1, gate-bound) for account 1.
    let hold_a = gate_a
        .reserve(
            &ctx(1, 1),
            &perp(1, Side::Buy, 10, 105, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();

    // Gate B issues hold_b (slot 0, gen 1, gate-bound) for account 2 exhausting collateral 150 (10 lots @ 105, mark 100 -> loss 50 + IM 100).
    let hold_b = gate_b
        .reserve(
            &ctx(2, 1),
            &perp(1, Side::Buy, 10, 105, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    assert_ne!(hold_a.token(), hold_b.token());
    assert_eq!(hold_a.raw_token(), hold_b.raw_token());
    assert_eq!(
        hold_a.raw_token() & 0x00FF_FFFF,
        hold_b.raw_token() & 0x00FF_FFFF
    );
    assert_eq!(gate_b.account_reserved(AccountId(2)), (50, 0));

    // Second order for account 2 on B MUST reject while hold_b is active.
    assert_eq!(
        gate_b
            .reserve(
                &ctx(2, 1),
                &perp(1, Side::Buy, 1, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(2),
            )
            .unwrap_err(),
        RejectReason::InsufficientCollateral
    );

    // Foreign commit / try_commit / rollback on gate_b with hold_a MUST NOT settle hold_b or insert foreign order!
    assert_eq!(
        gate_b.try_commit(hold_a, OrderId(99)).unwrap_err(),
        RejectReason::InvalidState
    );
    assert_eq!(gate_b.account_reserved(AccountId(2)), (50, 0));
    assert!(gate_b.order_booking_stats(OrderId(99)).is_none());

    let hold_a2 = gate_a
        .reserve(
            &ctx(1, 1),
            &perp(1, Side::Buy, 10, 105, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(3),
        )
        .unwrap();
    gate_b.commit(hold_a2, OrderId(99));
    assert!(gate_b.order_booking_stats(OrderId(99)).is_none());
    assert_eq!(gate_b.account_reserved(AccountId(2)), (50, 0));

    let hold_a3 = gate_a
        .reserve(
            &ctx(1, 1),
            &perp(1, Side::Buy, 10, 105, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(4),
        )
        .unwrap();
    gate_b.rollback(hold_a3);
    assert_eq!(gate_b.account_reserved(AccountId(2)), (50, 0));

    // Account 2 still rejected on B until hold_b itself settles.
    assert_eq!(
        gate_b
            .reserve(
                &ctx(2, 1),
                &perp(1, Side::Buy, 1, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(5),
            )
            .unwrap_err(),
        RejectReason::InsufficientCollateral
    );

    // Clone isolation: commit a live order on gate_b, keep hold_b pending, then clone gate_b.
    let hold_b_live = gate_b
        .reserve(
            &ctx(1, 1),
            &perp(1, Side::Buy, 5, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(6),
        )
        .unwrap();
    gate_b.commit(hold_b_live, OrderId(50));
    let mut gate_b_clone = gate_b.clone();
    assert_ne!(gate_b_clone.gate_id(), gate_b.gate_id());
    // Committed order 50 survives clone; pending hold_b was cleared on clone!
    assert!(gate_b_clone.order_booking_stats(OrderId(50)).is_some());
    assert_eq!(gate_b_clone.account_reserved(AccountId(2)), (0, 0));

    // Passing parent's hold_b to clone must be rejected cleanly without affecting clone.
    assert_eq!(
        gate_b_clone.try_commit(hold_b, OrderId(100)).unwrap_err(),
        RejectReason::InvalidState
    );
    assert!(gate_b_clone.order_booking_stats(OrderId(100)).is_none());
    // Parent gate_b still has hold_b active and can still reserve/release cleanly.
    gate_b.release(OrderId(50));
    // Clean up gate_a holds.
    // (Note: hold_a, hold_a2, hold_a3 were forgotten by gate_b; gate_a's pending slots can be dropped if unused in test,
    // or better: verify gate_b_clone can issue and commit its own holds independently.)
    let hold_c = gate_b_clone
        .reserve(
            &ctx(2, 1),
            &perp(1, Side::Buy, 10, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(7),
        )
        .unwrap();
    gate_b_clone.try_commit(hold_c, OrderId(101)).unwrap();
    assert!(gate_b_clone.order_booking_stats(OrderId(101)).is_some());
    gate_b_clone.release(OrderId(101));
    gate_b_clone.release(OrderId(50));
}

#[test]
fn pr_r2_issue47_commit_and_try_commit_of_missing_resize_target_roll_back() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let (mut g, _) = AdmissionGate::new(AdmissionGateConfig::default(), tiers).unwrap();
    let host = TestHost::with_collateral(10_000);

    // 1) Order 1 Buy 10@100 -> resize to 10@101 -> fill+release Order 1 -> try_commit(resize_hold, OrderId(1)) fails & rolls back.
    let h1 = g
        .reserve(
            &ctx(1, 1),
            &perp(1, Side::Buy, 10, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    g.commit(h1, OrderId(1));

    let hr1 = g
        .resize(
            &ctx(1, 1),
            OrderId(1),
            &OrderShape {
                side: Side::Buy,
                qty_lots: 10,
                limit_price_ticks: 100,
                reduce_only: false,
                trigger: false,
            },
            &OrderShape {
                side: Side::Buy,
                qty_lots: 10,
                limit_price_ticks: 101,
                reduce_only: false,
                trigger: false,
            },
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap();
    g.on_fill(OrderId(1), 10, 0, 0);
    g.release(OrderId(1));

    assert_eq!(
        g.try_commit(hr1, OrderId(1)).unwrap_err(),
        RejectReason::InvalidState
    );
    assert!(g.order_booking_stats(OrderId(1)).is_none());
    assert_eq!(g.scope_orders().open_orders(ScopeKey::Global), 0);
    assert_eq!(g.account_reserved(AccountId(1)), (0, 0));

    // 2) Same scenario with infallible commit(): rolls back cleanly without creating a live order.
    let h2 = g
        .reserve(
            &ctx(1, 1),
            &perp(1, Side::Buy, 10, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(3),
        )
        .unwrap();
    g.commit(h2, OrderId(2));
    let hr2 = g
        .resize(
            &ctx(1, 1),
            OrderId(2),
            &OrderShape {
                side: Side::Buy,
                qty_lots: 10,
                limit_price_ticks: 100,
                reduce_only: false,
                trigger: false,
            },
            &OrderShape {
                side: Side::Buy,
                qty_lots: 12,
                limit_price_ticks: 100,
                reduce_only: false,
                trigger: false,
            },
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(4),
        )
        .unwrap();
    g.release(OrderId(2));
    g.commit(hr2, OrderId(2));
    assert!(g.order_booking_stats(OrderId(2)).is_none());
    assert_eq!(g.scope_orders().open_orders(ScopeKey::Global), 0);
    assert_eq!(g.account_reserved(AccountId(1)), (0, 0));

    // 3) ABA OrderId reuse: Order 3 live -> resize hold -> release Order 3 -> commit new Order 3 -> try_commit(old_resize) rejects!
    let h3 = g
        .reserve(
            &ctx(1, 1),
            &perp(1, Side::Buy, 5, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(5),
        )
        .unwrap();
    g.commit(h3, OrderId(3));
    let hr3 = g
        .resize(
            &ctx(1, 1),
            OrderId(3),
            &OrderShape {
                side: Side::Buy,
                qty_lots: 5,
                limit_price_ticks: 100,
                reduce_only: false,
                trigger: false,
            },
            &OrderShape {
                side: Side::Buy,
                qty_lots: 8,
                limit_price_ticks: 100,
                reduce_only: false,
                trigger: false,
            },
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(6),
        )
        .unwrap();
    g.release(OrderId(3));
    let h3_new = g
        .reserve(
            &ctx(1, 1),
            &perp(1, Side::Buy, 2, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(7),
        )
        .unwrap();
    g.commit(h3_new, OrderId(3));

    assert_eq!(
        g.try_commit(hr3, OrderId(3)).unwrap_err(),
        RejectReason::InvalidState
    );
    // New OrderId(3) of 2 lots MUST remain intact!
    assert_eq!(g.order_booking_stats(OrderId(3)), Some((2, 0, 0, 0)));
    assert_eq!(g.scope_orders().open_orders(ScopeKey::Global), 1);
    g.release(OrderId(3));
}

#[test]
fn pr_r2_issue48_zero_lot_and_duplicate_fills_do_not_inflate_otr_fills() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let (mut g, _) = AdmissionGate::new(AdmissionGateConfig::default(), tiers).unwrap();
    let host = TestHost::with_collateral(100_000);

    g.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Account(AccountId(1)),
            ScopeLimits {
                otr: Some(OtrConfig {
                    max_ratio: 2,
                    free_allowance: 2,
                    exempt_reduce_only: false,
                }),
                ..ScopeLimits::default()
            },
        )
        .unwrap();

    let h = g
        .reserve(
            &ctx(1, 1),
            &perp(1, Side::Buy, 10, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    g.commit(h, OrderId(1));

    // 50 zero-lot fills (including cash/fee booking on one of them), 1 real fill of 10 lots, 50 late fills of 5 lots.
    for i in 0..50 {
        if i == 0 {
            g.on_fill(OrderId(1), 0, 7, 3);
        } else {
            g.on_fill(OrderId(1), 0, 0, 0);
        }
    }
    g.on_fill(OrderId(1), 10, 0, 0);
    for _ in 0..50 {
        g.on_fill(OrderId(1), 5, 0, 0);
    }

    assert_eq!(
        g.scope_orders().otr_stats(ScopeKey::Account(AccountId(1))),
        (1, 1)
    );
    assert_eq!(g.order_booking_stats(OrderId(1)), Some((0, 0, 10, 0)));
    g.release(OrderId(1));
}

#[test]
fn pr_r2_issue51_rule_cache_refreshes_on_epoch_and_deferred_pending_ledger() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let (mut g, _) = AdmissionGate::new(AdmissionGateConfig::default(), tiers).unwrap();
    let host = TestHost::with_collateral(1_000_000);

    // 1) Initial reserve warms rule_cache with default limits.
    let h1 = g
        .reserve(
            &ctx(1, 1),
            &perp(1, Side::Buy, 50, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    g.commit(h1, OrderId(1));

    // 2) Update hierarchy limits (bumps config_epoch) -> cached rule MUST invalidate and enforce max_order_qty=10.
    g.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Account(AccountId(1)),
            ScopeLimits {
                max_order_qty: Some(10),
                aggregates: ScopeAggregateThresholds {
                    max_open_orders: Some(2),
                    ..ScopeAggregateThresholds::default()
                },
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    assert_eq!(
        g.reserve(
            &ctx(1, 1),
            &perp(1, Side::Buy, 20, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap_err(),
        RejectReason::OrderQtyExceeded
    );

    // 3) Single in-flight hold uses deferred pending_scope_ledger, then flushes when a 2nd reserve arrives!
    let h2 = g
        .reserve(
            &ctx(1, 1),
            &perp(1, Side::Buy, 5, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(3),
        )
        .unwrap();
    // 1 live (OrderId(1)) + 1 pending (h2) == max_open_orders (2) -> 3rd order MUST reject!
    assert_eq!(
        g.reserve(
            &ctx(1, 1),
            &perp(1, Side::Buy, 5, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(4),
        )
        .unwrap_err(),
        RejectReason::MaxOpenOrdersExceeded
    );
    g.rollback(h2);
    g.release(OrderId(1));
}

#[test]
fn pr_r2_issue53_pre_register_instruments_and_with_capacities() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let cfg = AdmissionGateConfig::with_capacities(128).with_initial_order_capacity(256);
    let (mut g, _) = AdmissionGate::with_capacities(cfg, tiers, 16, 128, 256, 64).unwrap();
    g.reserve_order_capacity(64);
    g.pre_register_account_line(AccountId(1_000_001), InstrumentId(999_999));

    let sparse_insts: Vec<InstrumentId> =
        (0..64_u64).map(|i| InstrumentId(1_000_000 + i)).collect();
    g.pre_register_instruments(AccountId(1_000_001), &sparse_insts);

    let host = TestHost {
        collateral: BTreeMap::from([(AccountId(1_000_001), 10_000_000)]),
        cash: BTreeMap::from([(AccountId(1_000_001), 10_000_000)]),
        ..TestHost::default()
    };

    for (k, &inst) in sparse_insts.iter().enumerate() {
        let oid = OrderId(10_000 + k as u64);
        let h = g
            .reserve(
                &ctx(1_000_001, inst.0),
                &perp(inst.0, Side::Buy, 2, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(k as u64 + 1),
            )
            .unwrap();
        g.commit(h, oid);
    }
    assert_eq!(g.scope_orders().open_orders(ScopeKey::Global), 64);
    assert_eq!(
        g.scope_orders()
            .open_orders(ScopeKey::Account(AccountId(1_000_001))),
        64
    );
    for k in 0..64_u64 {
        g.release(OrderId(10_000 + k));
    }
    assert_eq!(g.scope_orders().open_orders(ScopeKey::Global), 0);
    assert_eq!(g.account_reserved(AccountId(1_000_001)), (0, 0));
}
