//! Regression tests for Round-3 `AdmissionGate` correctness and performance fixes:
//! - #6  (R3P-01): `commit()` and in-place `resize` commit refresh live order & line state
//!   from `pending_holds[pslot]` without restoring stale reserve-time marks/losses.
//! - #27 (R3P-02): `accounts[..].cached_total_req` stays a valid running sum across mark
//!   dirtying, line refreshes, and position drops (`O(1)` evaluation instead of `O(L_account)`).
//! - #27 (R3P-03): `resize_with_positions_version` (on `AdmissionGate` & `AdmissionEngine`)
//!   skips the `open_positions` sweep when `positions_version` matches, and plain `resize`
//!   calls `open_positions` at most once.
//! - #61 (R3P-07): `MarkEntry` splits subscribers into `clean_head_line` and
//!   `dirty_head_line` (plus unlinking idle lines), making repeated mark moves `O(1)`
//!   amortized without rescanning already-dirty lines.
//! - #64 (R3P-10): `RuleCache` upgraded from 64 direct-mapped slots to a sized 2-way
//!   set-associative LRU cache with `reserve_rule_cache_capacity`.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::time::Instant;

use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    InstrumentId, InstrumentKind, LinearTierTable, NewOrderInput, OrderId, OrderShape,
    PositionEntry, ReferenceQuote, RejectReason, RiskContext, RiskError, ScopeAggregateThresholds,
    ScopeExposureView, ScopeKey, ScopeLimits, Side, StrategyId, TimestampNs, UnderlyingId, VenueId,
    ZeroFeeModel,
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

fn ctx(acct: u64, strat: u64, inst: u64) -> RiskContext {
    RiskContext {
        venue: VenueId(1),
        account: AccountId(acct),
        strategy: StrategyId(strat),
        underlying: UnderlyingId(1),
        instrument: InstrumentId(inst),
    }
}

fn perp(inst: u64, side: Side, qty: u64, limit: u128, mark: u128) -> NewOrderInput {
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

fn pos_entry(inst: u64, lots: i64, mark: u128) -> PositionEntry {
    PositionEntry {
        instrument_id: InstrumentId(inst),
        kind: InstrumentKind::LinearFutureOrPerp,
        position_lots: lots,
        basis_quanta: i128::from(lots) * i128::try_from(mark).unwrap(),
        mark_price_ticks: mark,
        index_price_ticks: mark,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
    }
}

fn min_collateral_for_order(
    gate: &mut AdmissionGate,
    acct: AccountId,
    c: &RiskContext,
    ord: &NewOrderInput,
    positions: &[PositionEntry],
    lo: i128,
    hi: i128,
) -> Option<i128> {
    let mut host = TestHost::default();
    if !positions.is_empty() {
        host.positions.insert(acct, positions.to_vec());
    }
    let mut low = lo;
    let mut high = hi;
    let mut ans = None;
    while low <= high {
        let mid = low + (high - low) / 2;
        host.collateral.insert(acct, mid);
        host.cash.insert(acct, mid);
        match gate.reserve(
            c,
            ord,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(99),
        ) {
            Ok(h) => {
                gate.rollback(h);
                ans = Some(mid);
                high = mid - 1;
            }
            Err(RejectReason::InsufficientCollateral) => {
                low = mid + 1;
            }
            Err(other) => panic!("unexpected rejection: {other:?}"),
        }
    }
    ans
}

#[test]
fn pr_r3_issue6_commit_after_mark_refresh_keeps_refreshed_mark_and_loss() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let mut gate = AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone())
        .unwrap()
        .0;
    let host = TestHost::with_collateral(10_000);

    // (1) reserve A: buy 10 @ limit 100 on inst 1, mark 100 (IM=100, loss=0), keep hold in flight.
    let hold_a = gate
        .reserve(
            &ctx(1, 1, 1),
            &perp(1, Side::Buy, 10, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();

    // (2) Mark drops to 90 -> pending A repriced on next flush: IM=90, loss=10*(100-90)=100 => 190.
    gate.update_mark(InstrumentId(1), 90, 90);

    // (3) Reserve + commit B on inst 2 (buy 1 @ 50, mark 50 => IM=5). Flushes dirty line 1.
    let hold_b = gate
        .reserve(
            &ctx(1, 1, 2),
            &perp(2, Side::Buy, 1, 50, 50),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap();
    gate.commit(hold_b, OrderId(2));

    // (4) Commit A after line 1 was already flushed.
    gate.commit(hold_a, OrderId(1));

    // Reference gate that observed mark 90 from the start.
    let mut ref_gate = AdmissionGate::new(AdmissionGateConfig::default(), tiers)
        .unwrap()
        .0;
    let rh_a = ref_gate
        .reserve(
            &ctx(1, 1, 1),
            &perp(1, Side::Buy, 10, 100, 90),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    ref_gate.commit(rh_a, OrderId(1));
    let rh_b = ref_gate
        .reserve(
            &ctx(1, 1, 2),
            &perp(2, Side::Buy, 1, 50, 50),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap();
    ref_gate.commit(rh_b, OrderId(2));

    // Next order on inst 3 (IM=5): true total = 190 + 5 + 5 = 200.
    let cand_3 = perp(3, Side::Buy, 1, 50, 50);
    let min_under_test = min_collateral_for_order(
        &mut gate,
        AccountId(1),
        &ctx(1, 1, 3),
        &cand_3,
        &[],
        0,
        1_000,
    );
    let min_ref = min_collateral_for_order(
        &mut ref_gate,
        AccountId(1),
        &ctx(1, 1, 3),
        &cand_3,
        &[],
        0,
        1_000,
    );
    assert_eq!(min_ref, Some(200));
    assert_eq!(min_under_test, Some(200));

    // Also verify try_commit when update_mark happens and commit runs BEFORE any flush.
    let mut gate_unflushed = AdmissionGate::new(
        AdmissionGateConfig::default(),
        LinearTierTable::flat(1_000, 500, 1).unwrap(),
    )
    .unwrap()
    .0;
    let h_a2 = gate_unflushed
        .reserve(
            &ctx(1, 1, 1),
            &perp(1, Side::Buy, 10, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    gate_unflushed.update_mark(InstrumentId(1), 90, 90);
    gate_unflushed.try_commit(h_a2, OrderId(1)).unwrap();
    let h_b2 = gate_unflushed
        .reserve(
            &ctx(1, 1, 2),
            &perp(2, Side::Buy, 1, 50, 50),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap();
    gate_unflushed.commit(h_b2, OrderId(2));
    assert_eq!(
        min_collateral_for_order(
            &mut gate_unflushed,
            AccountId(1),
            &ctx(1, 1, 3),
            &cand_3,
            &[],
            0,
            1_000
        ),
        Some(200)
    );
}

#[test]
fn pr_r3_issue6_resize_commit_after_mark_refresh_keeps_refreshed_mark_and_loss() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    for same_id in [true, false] {
        let mut gate = AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone())
            .unwrap()
            .0;
        let host = TestHost::with_collateral(10_000);

        let h1 = gate
            .reserve(
                &ctx(1, 1, 1),
                &perp(1, Side::Buy, 10, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();
        gate.commit(h1, OrderId(1));

        // Resize to buy 10 @ 99 while mark is still 100 (loss = 0).
        let h_res = gate
            .resize(
                &ctx(1, 1, 1),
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

        // Mark drops to 50, then another order flushes line 1 (repricing live + pending resize).
        gate.update_mark(InstrumentId(1), 50, 50);
        let h2 = gate
            .reserve(
                &ctx(1, 1, 2),
                &perp(2, Side::Buy, 1, 50, 50),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(3),
            )
            .unwrap();
        gate.commit(h2, OrderId(2));

        // Commit the resize hold (either in-place under OrderId(1) or under new OrderId(99)).
        let committed_id = if same_id { OrderId(1) } else { OrderId(99) };
        gate.commit(h_res, committed_id);

        // True requirement: line 1 = IM(10@50)=50 + loss 10*(99-50)=490 = 540; line 2 = 5; cand 3 = 5 => 550.
        let cand_3 = perp(3, Side::Buy, 1, 50, 50);
        let min_col = min_collateral_for_order(
            &mut gate,
            AccountId(1),
            &ctx(1, 1, 3),
            &cand_3,
            &[],
            0,
            2_000,
        );
        assert_eq!(min_col, Some(550), "same_id={same_id}");
    }
}

#[test]
fn pr_r3_issue6_commit_duplicate_id_recreating_line_with_newer_mark_marks_dirty() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let mut gate = AdmissionGate::new(AdmissionGateConfig::default(), tiers)
        .unwrap()
        .0;
    let host = TestHost::with_collateral(10_000);

    // Order 1 on inst 1 @ 100 (mark 100).
    let h1 = gate
        .reserve(
            &ctx(1, 1, 1),
            &perp(1, Side::Buy, 10, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    gate.commit(h1, OrderId(1));

    // Hold 2 on inst 1 @ 100 (mark 100).
    let h2 = gate
        .reserve(
            &ctx(1, 1, 1),
            &perp(1, Side::Buy, 10, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap();

    // Mark moves to 90; nobody flushes yet.
    gate.update_mark(InstrumentId(1), 90, 90);

    // Commit h2 under duplicate OrderId(1): settles h2, releases old OrderId(1) (which frees line 1),
    // and recreates line 1 from h2 (at mark 100, seq 1) while get_mark(1) has seq 2 (mark 90).
    gate.commit(h2, OrderId(1));

    // Next reserve on inst 3 must flush line 1 to mark 90 (190) + cand 3 (5) = 195.
    let cand_3 = perp(3, Side::Buy, 1, 50, 50);
    assert_eq!(
        min_collateral_for_order(
            &mut gate,
            AccountId(1),
            &ctx(1, 1, 3),
            &cand_3,
            &[],
            0,
            1_000
        ),
        Some(195)
    );
}

#[test]
fn pr_r3_issue27_cached_total_req_stays_o1_and_exact_when_marks_move() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let l_count = 1_000_usize;
    let mut gate = AdmissionGate::new(
        AdmissionGateConfig::with_capacities(l_count + 64),
        tiers.clone(),
    )
    .unwrap()
    .0;
    let mut host = TestHost::with_collateral(1_000_000_000);
    host.collateral.insert(AccountId(2), 1_000_000_000);
    host.cash.insert(AccountId(2), 1_000_000_000);

    // Account 1: L instruments with 1 resting buy 1 @ 100 (mark 100 => IM=10 each, total=10*L).
    for i in 1..=l_count as u64 {
        let h = gate
            .reserve_with_positions_version(
                &ctx(1, 1, i),
                &perp(i, Side::Buy, 1, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(i),
                1,
            )
            .unwrap();
        gate.commit(h, OrderId(i));
    }

    // Warm up.
    for _ in 0..8 {
        let h = gate
            .reserve_with_positions_version(
                &ctx(1, 1, 1),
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
        gate.rollback(h);
    }

    let iters = 500_u64;
    // (a) Constant marks.
    let t_const_start = Instant::now();
    for k in 0..iters {
        let h = gate
            .reserve_with_positions_version(
                &ctx(1, 1, 1),
                &perp(1, Side::Buy, 1, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(20_000 + k),
                1,
            )
            .unwrap();
        gate.rollback(h);
    }
    let dt_const = t_const_start.elapsed();

    // (b) Candidate mark alternates 100 <-> 101 every reserve.
    let t_cand_start = Instant::now();
    for k in 0..iters {
        let m = 100 + u128::from(k & 1);
        let h = gate
            .reserve_with_positions_version(
                &ctx(1, 1, 1),
                &perp(1, Side::Buy, 1, 100, m),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(30_000 + k),
                1,
            )
            .unwrap();
        gate.rollback(h);
    }
    let dt_cand = t_cand_start.elapsed();
    // Reset inst 1 mark back to 100.
    gate.update_mark(InstrumentId(1), 100, 100);

    // (c) Host update_mark on inst 2 between A's reserves on inst 1.
    let t_host_start = Instant::now();
    for k in 0..iters {
        let m = 100 + u128::from(k & 1);
        gate.update_mark(InstrumentId(2), m, m);
        let h = gate
            .reserve_with_positions_version(
                &ctx(1, 1, 1),
                &perp(1, Side::Buy, 1, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(40_000 + k),
                1,
            )
            .unwrap();
        gate.rollback(h);
    }
    let dt_host = t_host_start.elapsed();

    // (d) Account 2 reserves on inst 2 (shared with Account 1) with moving mark, then Account 1 reserves on inst 1.
    let t_cross_start = Instant::now();
    for k in 0..iters {
        let m = 100 + u128::from(k & 1);
        let hb = gate
            .reserve_with_positions_version(
                &ctx(2, 1, 2),
                &perp(2, Side::Buy, 1, 100, m),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(50_000 + k),
                1,
            )
            .unwrap();
        gate.rollback(hb);
        let ha = gate
            .reserve_with_positions_version(
                &ctx(1, 1, 1),
                &perp(1, Side::Buy, 1, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(60_000 + k),
                1,
            )
            .unwrap();
        gate.rollback(ha);
    }
    let dt_cross = t_cross_start.elapsed();

    // Before the fix, (b)/(c)/(d) walked all L=1000 lines (~40x slower than constant mark).
    // With O(1) running cached_total_req, (b) and (c) stay within a small factor of (a).
    let const_ns = dt_const.as_nanos().max(1);
    let cand_ns = dt_cand.as_nanos();
    let host_ns = dt_host.as_nanos();
    let cross_ns = dt_cross.as_nanos();
    assert!(
        cand_ns <= const_ns * 6 + 500_000,
        "candidate mark move regressed toward O(L): const={const_ns}ns, cand={cand_ns}ns"
    );
    assert!(
        host_ns <= const_ns * 6 + 500_000,
        "host update_mark regressed toward O(L): const={const_ns}ns, host={host_ns}ns"
    );
    assert!(
        cross_ns <= const_ns * 12 + 1_000_000,
        "cross-account mark move regressed toward O(L): const={const_ns}ns, cross={cross_ns}ns"
    );

    // Verify exact running total accuracy after all those mark moves (inst 2 at mark 101 => loss 0, IM 10; wait: last k=499 is odd => mark 101).
    // Line 1 (buy 1 @ 100, mark 100) = 10; Line 2 (buy 1 @ 100, mark 101) = 11; Lines 3..=1000 = 998 * 10 = 9980.
    // Plus candidate buy 1 @ 100 on inst 1001 = 10. Total = 10 + 11 + 9980 + 10 = 10_011.
    let cand_1001 = perp(1_001, Side::Buy, 1, 100, 100);
    assert_eq!(
        min_collateral_for_order(
            &mut gate,
            AccountId(1),
            &ctx(1, 1, 1_001),
            &cand_1001,
            &[],
            9_900,
            10_200
        ),
        Some(10_011)
    );
}

#[test]
fn pr_r3_issue27_running_total_exact_across_position_drops_and_fills() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let mut gate = AdmissionGate::new(AdmissionGateConfig::default(), tiers)
        .unwrap()
        .0;
    let mut host = TestHost::with_collateral(1_000_000);
    host.positions.insert(
        AccountId(1),
        vec![pos_entry(1, 10, 100), pos_entry(2, -5, 200)],
    );

    // Reserve + commit order on inst 3, then mark moves on inst 1 and 2, then drop pos 2.
    let h3 = gate
        .reserve(
            &ctx(1, 1, 3),
            &perp(3, Side::Buy, 4, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    gate.commit(h3, OrderId(3));
    // Total so far: pos 1 (10@100 => 100) + pos 2 (-5@200 => 100) + ord 3 (4@100 => 40) = 240.

    gate.update_mark(InstrumentId(2), 220, 220);
    // Drop position 2 from host slice, update position 1 mark to 90.
    host.positions
        .insert(AccountId(1), vec![pos_entry(1, 10, 90)]);

    // Partial fill of 1 lot on order 3 => remaining 3 lots @ 100 (loss 0, IM 30).
    gate.on_fill(OrderId(3), 1, 0, 0);

    // Next candidate on inst 4 (1@100 => 10): true req = pos 1 (10@90 = 90) + ord 3 (3@100 = 30) + cand 4 (10) = 130.
    let cand_4 = perp(4, Side::Buy, 1, 100, 100);
    assert_eq!(
        min_collateral_for_order(
            &mut gate,
            AccountId(1),
            &ctx(1, 1, 4),
            &cand_4,
            host.positions.get(&AccountId(1)).unwrap(),
            0,
            500
        ),
        Some(130)
    );
}

#[test]
fn pr_r3_issue27_resize_with_positions_version_skips_open_positions_sweep() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let p_count = 512_usize;
    let mut gate = AdmissionGate::new(AdmissionGateConfig::with_capacities(p_count + 64), tiers)
        .unwrap()
        .0;
    let mut host = TestHost::with_collateral(100_000_000);
    let positions: Vec<PositionEntry> = (1..=p_count as u64)
        .map(|inst| pos_entry(inst, 2, 100))
        .collect();
    host.positions.insert(AccountId(1), positions);

    // Initial reserve_with_positions_version(ver=1) reads open_positions once.
    let h1 = gate
        .reserve_with_positions_version(
            &ctx(1, 1, 1),
            &perp(1, Side::Buy, 10, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
            1,
        )
        .unwrap();
    gate.commit(h1, OrderId(1));
    assert_eq!(host.open_positions_calls.get(), 1);

    // Versioned resize via both inherent method and AdmissionEngine trait with same version=1:
    // MUST make 0 open_positions calls!
    let calls_before_ver = host.open_positions_calls.get();
    let h_ver = gate
        .resize_with_positions_version(
            &ctx(1, 1, 1),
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
            TimestampNs(3),
            1,
        )
        .unwrap();
    assert_eq!(host.open_positions_calls.get(), calls_before_ver);
    gate.commit(h_ver, OrderId(1));

    // Also test via trait object / generic AdmissionEngine + update_mark reflected in resize.
    gate.update_mark(InstrumentId(1), 50, 50);
    let h_trait = AdmissionEngine::resize_with_positions_version(
        &mut gate,
        &ctx(1, 1, 1),
        OrderId(1),
        &OrderShape {
            side: Side::Buy,
            qty_lots: 12,
            limit_price_ticks: 100,
            reduce_only: false,
            trigger: false,
        },
        &OrderShape {
            side: Side::Buy,
            qty_lots: 12,
            limit_price_ticks: 99,
            reduce_only: false,
            trigger: false,
        },
        &host,
        &host,
        &ZeroFeeModel,
        None,
        None,
        TimestampNs(4),
        1,
    )
    .unwrap();
    assert_eq!(host.open_positions_calls.get(), calls_before_ver);
    // At mark 50, buy 12 @ 99 has frag_loss = 12 * (99 - 50) = 588.
    assert_eq!(h_trait.reserved_cash(), 588);
    gate.commit(h_trait, OrderId(1));

    // Quote overrides update_mark even with same version=1 and 0 open_positions calls.
    let q = ReferenceQuote {
        index_ticks: 80,
        mark_ticks: Some(80),
        best_bid_ticks: None,
        best_ask_ticks: None,
        timestamp: TimestampNs(5),
        ..ReferenceQuote::default()
    };
    let h_q = gate
        .resize_with_positions_version(
            &ctx(1, 1, 1),
            OrderId(1),
            &OrderShape {
                side: Side::Buy,
                qty_lots: 12,
                limit_price_ticks: 99,
                reduce_only: false,
                trigger: false,
            },
            &OrderShape {
                side: Side::Buy,
                qty_lots: 12,
                limit_price_ticks: 99,
                reduce_only: false,
                trigger: false,
            },
            &host,
            &host,
            &ZeroFeeModel,
            None,
            Some(&q),
            TimestampNs(5),
            1,
        )
        .unwrap();
    assert_eq!(host.open_positions_calls.get(), calls_before_ver);
    assert_eq!(h_q.reserved_cash(), 12 * (99 - 80));
    gate.rollback(h_q);

    // Bumping positions_version to 2 reads open_positions ONCE and picks up updated positions.
    host.positions.get_mut(&AccountId(1)).unwrap()[0] = pos_entry(1, 2, 70);
    let h_v2 = gate
        .resize_with_positions_version(
            &ctx(1, 1, 1),
            OrderId(1),
            &OrderShape {
                side: Side::Buy,
                qty_lots: 12,
                limit_price_ticks: 99,
                reduce_only: false,
                trigger: false,
            },
            &OrderShape {
                side: Side::Buy,
                qty_lots: 12,
                limit_price_ticks: 98,
                reduce_only: false,
                trigger: false,
            },
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(6),
            2,
        )
        .unwrap();
    assert_eq!(host.open_positions_calls.get(), calls_before_ver + 1);
    assert_eq!(h_v2.reserved_cash(), 12 * (98 - 70));
    gate.rollback(h_v2);

    // Plain resize (no positions_version) should call open_positions at most ONCE (not twice!).
    let calls_before_plain = host.open_positions_calls.get();
    let h_plain = gate
        .resize(
            &ctx(1, 1, 1),
            OrderId(1),
            &OrderShape {
                side: Side::Buy,
                qty_lots: 12,
                limit_price_ticks: 99,
                reduce_only: false,
                trigger: false,
            },
            &OrderShape {
                side: Side::Buy,
                qty_lots: 11,
                limit_price_ticks: 99,
                reduce_only: false,
                trigger: false,
            },
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(7),
        )
        .unwrap();
    assert_eq!(host.open_positions_calls.get() - calls_before_plain, 1);
    gate.commit(h_plain, OrderId(1));
}

#[test]
fn pr_r3_issue61_mark_change_is_o1_without_rescanning_dirty_lines() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let n_accts = 2_000_usize;
    let mut gate = AdmissionGate::new(AdmissionGateConfig::with_capacities(n_accts + 64), tiers)
        .unwrap()
        .0;
    let mut host = TestHost::default();
    for a in 1..=(n_accts as u64 + 1) {
        host.collateral.insert(AccountId(a), 1_000_000);
        host.cash.insert(AccountId(a), 1_000_000);
    }

    // N accounts each hold 1 resting buy 1 @ 100 on instrument 0 (dense) and 1 on sparse 9_000_000.
    for a in 1..=n_accts as u64 {
        let h0 = gate
            .reserve_with_positions_version(
                &ctx(a, 1, 0),
                &perp(0, Side::Buy, 1, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(a),
                1,
            )
            .unwrap();
        gate.commit(h0, OrderId(a));
    }

    // Warm up account 1 constant mark on inst 0.
    let iters = 500_u64;
    let t_const = Instant::now();
    for k in 0..iters {
        let h = gate
            .reserve_with_positions_version(
                &ctx(1, 1, 0),
                &perp(0, Side::Buy, 1, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(10_000 + k),
                1,
            )
            .unwrap();
        gate.rollback(h);
    }
    let dt_const = t_const.elapsed();

    // First mark change (100 -> 101) dirties all 2000 accounts once.
    gate.update_mark(InstrumentId(0), 101, 101);

    // Subsequent update_mark calls (nobody flushed) must be O(1), not O(N).
    let t_upd = Instant::now();
    for k in 0..iters {
        let m = 102 + u128::from(k & 1);
        gate.update_mark(InstrumentId(0), m, m);
    }
    let dt_upd = t_upd.elapsed();

    // Account 1 reserves with alternating mark 100/101 while the other 1999 accounts remain dirty:
    // only account 1's line moves back and forth between clean_head_line and dirty_head_line!
    let t_alt = Instant::now();
    for k in 0..iters {
        let m = 100 + u128::from(k & 1);
        let h = gate
            .reserve_with_positions_version(
                &ctx(1, 1, 0),
                &perp(0, Side::Buy, 1, 100, m),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(20_000 + k),
                1,
            )
            .unwrap();
        gate.rollback(h);
    }
    let dt_alt = t_alt.elapsed();

    // Account (n_accts + 1) with NO orders on inst 0 reserving on inst 0 with alternating mark:
    let t_new_acct = Instant::now();
    for k in 0..iters {
        let m = 100 + u128::from(k & 1);
        let h = gate
            .reserve_with_positions_version(
                &ctx(n_accts as u64 + 1, 1, 0),
                &perp(0, Side::Buy, 1, 100, m),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(30_000 + k),
                1,
            )
            .unwrap();
        gate.rollback(h);
    }
    let dt_new_acct = t_new_acct.elapsed();

    let const_ns = dt_const.as_nanos().max(1);
    assert!(
        dt_upd.as_nanos() <= const_ns * 4 + 500_000,
        "repeated update_mark walked dirty lines: const={const_ns}ns, upd={}ns",
        dt_upd.as_nanos()
    );
    assert!(
        dt_alt.as_nanos() <= const_ns * 6 + 500_000,
        "alternating candidate reserve walked dirty lines: const={const_ns}ns, alt={}ns",
        dt_alt.as_nanos()
    );
    assert!(
        dt_new_acct.as_nanos() <= const_ns * 6 + 500_000,
        "unrelated account reserve walked dirty lines: const={const_ns}ns, new_acct={}ns",
        dt_new_acct.as_nanos()
    );

    // Correctness check: move inst 0 mark to 50 and verify an un-flushed account (Account 500)
    // flushes its dirty line to mark 50 (buy 1 @ 100 => IM 5 + loss 50 = 55).
    gate.update_mark(InstrumentId(0), 50, 50);
    let cand_other = perp(99, Side::Buy, 1, 50, 50); // IM = 5 => total needed = 60.
    assert_eq!(
        min_collateral_for_order(
            &mut gate,
            AccountId(500),
            &ctx(500, 1, 99),
            &cand_other,
            &[],
            0,
            200
        ),
        Some(60)
    );
}

#[test]
fn pr_r3_issue64_rule_cache_2way_and_epoch_invalidation_with_many_contexts() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let mut gate = AdmissionGate::new(AdmissionGateConfig::default(), tiers)
        .unwrap()
        .0;
    gate.reserve_rule_cache_capacity(8_192);
    let host = TestHost::with_collateral(100_000_000);

    // Configure limits on all 6 hierarchy levels across 256 strategies.
    gate.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Global,
            ScopeLimits {
                max_order_qty: Some(100),
                aggregates: ScopeAggregateThresholds {
                    max_open_orders: Some(1_000),
                    ..ScopeAggregateThresholds::default()
                },
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    gate.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Venue(VenueId(1)),
            ScopeLimits {
                max_order_notional: Some(1_000_000),
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    gate.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Account(AccountId(1)),
            ScopeLimits {
                max_order_qty: Some(50),
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    gate.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Underlying(UnderlyingId(1)),
            ScopeLimits {
                max_order_qty: Some(40),
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    gate.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Instrument(InstrumentId(1)),
            ScopeLimits {
                max_order_qty: Some(25),
                ..ScopeLimits::default()
            },
        )
        .unwrap();

    for strat in 1_000_000..1_000_256_u64 {
        let cap = if strat % 2 == 0 { 10 } else { 20 };
        gate.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Strategy(StrategyId(strat)),
                ScopeLimits {
                    max_order_qty: Some(cap),
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
    }

    // Round-robin across all 256 contexts (well beyond the old 64 direct-mapped slots).
    for round in 0..3_u64 {
        for i in 0..256_u64 {
            let strat = 1_000_000 + i;
            let c = ctx(1, strat, 1);
            let allowed_qty = if strat % 2 == 0 { 10 } else { 20 };
            let ok_hold = gate
                .reserve_with_positions_version(
                    &c,
                    &perp(1, Side::Buy, allowed_qty, 100, 100),
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(round * 1_000 + i),
                    1,
                )
                .unwrap();
            gate.rollback(ok_hold);

            let err = gate
                .reserve_with_positions_version(
                    &c,
                    &perp(1, Side::Buy, allowed_qty + 1, 100, 100),
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(round * 1_000 + i),
                    1,
                )
                .unwrap_err();
            assert_eq!(err, RejectReason::OrderQtyExceeded);
        }
    }

    // Tightening a strategy limit bumps config_epoch and must invalidate cached entries immediately.
    gate.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Strategy(StrategyId(1_000_001)),
            ScopeLimits {
                max_order_qty: Some(5),
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    let err_after_tighten = gate
        .reserve_with_positions_version(
            &ctx(1, 1_000_001, 1),
            &perp(1, Side::Buy, 6, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(10_000),
            1,
        )
        .unwrap_err();
    assert_eq!(err_after_tighten, RejectReason::OrderQtyExceeded);
}
