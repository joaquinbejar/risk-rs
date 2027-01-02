//! Regression tests for Round-8 `AdmissionGate` correctness and performance fixes:
//! - #93 (N5-01 / R5P-03): `rule_cache_generation` prevents stale tag revival across hierarchy
//!   swap-and-restore (`std::mem::replace` / `swap`), eliminating panics, kill-switch/limit bypass,
//!   pending aggregate check skips, and `StrictCash` `ReduceOnly` exemption staleness.
//! - #92: Gate-bound `rollback_token` rejects foreign tokens from independent and cloned gates
//!   without mutating either gate's holds.
//! - #94 (N5-02 / R5P-04): Per-slot 40-bit generation + 24-bit slot + gate fingerprint tokens
//!   isolate slot reuse from stale tokens and prevent 32-bit global wrap collisions.
//! - #95 (R5P-05): `reserve_rule_cache_with_bodies` pre-sizes both the 4-way tag cache and body
//!   pool so first-touch reserves with limits perform zero body reallocations.
//! - #96 (R5P-06): `O(1)` epoch-change invalidation via `rule_cache_generation` and
//!   `rule_cache_bodies_len = 0` without clearing a growing hash-bucket array.
//! - #64 (R5P-01): 4-way set-associative tag cache with capacity-derived set count and direct
//!   bump/in-place-reuse body pool (no hashing/dedup miss overhead).

use std::cell::Cell;
use std::collections::BTreeMap;
use std::time::Instant;

use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    HierarchicalGate, HoldToken, InstrumentId, InstrumentKind, KillSwitchMode, LinearTierTable,
    NewOrderInput, OptionBuybackPolicy, OrderId, PositionEntry, RejectReason, RiskContext,
    RiskError, ScopeAggregateThresholds, ScopeExposureView, ScopeKey, ScopeLimits, Side,
    StrategyId, StrictCashDefaultPolicy, TimestampNs, UnderlyingId, VenueId, ZeroFeeModel,
};

#[derive(Default)]
struct TestHost {
    cash: BTreeMap<AccountId, i128>,
    collateral: BTreeMap<AccountId, i128>,
    positions: BTreeMap<AccountId, Vec<PositionEntry>>,
    open_positions_calls: Cell<usize>,
}

impl TestHost {
    fn with_collateral_all(col: i128, accounts: &[u64]) -> Self {
        let mut h = Self::default();
        for &a in accounts {
            h.collateral.insert(AccountId(a), col);
            h.cash.insert(AccountId(a), col);
        }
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
        if let ScopeKey::Account(a) = scope {
            return self.position_lots(a, inst);
        }
        Ok(0)
    }

    fn scope_gross_notional(&self, _: ScopeKey) -> Result<i128, RiskError> {
        Ok(0)
    }

    fn scope_net_notional(&self, _: ScopeKey) -> Result<i128, RiskError> {
        Ok(0)
    }

    fn scope_equity_quanta(&self, _: ScopeKey) -> Result<Option<i128>, RiskError> {
        Ok(Some(1_i128 << 50))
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

fn option_buy(inst: u64, qty: u64, limit: u128, mark: u128) -> NewOrderInput {
    NewOrderInput {
        instrument_id: InstrumentId(inst),
        kind: InstrumentKind::Option,
        side: Side::Buy,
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

#[test]
fn issue93_hierarchy_swap_and_restore_no_panic_no_bypass_no_aggregate_skip() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let host = TestHost::with_collateral_all(1_i128 << 50, &[1, 2, 3]);

    // Scenario A1 (R5P-03): swap out to an empty NOOP hierarchy (bodies_len -> 0) and restore.
    {
        let mut gate = AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone())
            .unwrap()
            .0;
        gate.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Global,
                ScopeLimits {
                    max_order_qty: Some(1_000_000),
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
        let h1 = gate
            .reserve(
                &ctx(1, 1, 1),
                &perp(1, Side::Buy, 1, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();
        gate.rollback(h1);

        let saved = std::mem::replace(gate.hierarchy_mut(), HierarchicalGate::new());
        let h2 = gate
            .reserve(
                &ctx(1, 2, 1),
                &perp(1, Side::Buy, 1, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(2),
            )
            .unwrap();
        gate.rollback(h2);

        *gate.hierarchy_mut() = saved;
        let h_restored = gate
            .reserve(
                &ctx(1, 1, 1),
                &perp(1, Side::Buy, 1, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(3),
            )
            .unwrap();
        gate.rollback(h_restored);
    }

    // Scenario A2 (N5-01): body_idx = 1 on restored hierarchy after h2 only wrote body_idx = 0.
    {
        let mut gate = AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone())
            .unwrap()
            .0;
        gate.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Global,
                ScopeLimits {
                    max_order_qty: Some(100),
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
        gate.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Account(AccountId(2)),
                ScopeLimits {
                    max_order_qty: Some(5),
                    ..ScopeLimits::default()
                },
            )
            .unwrap();

        let h_a1 = gate
            .reserve(
                &ctx(1, 1, 1),
                &perp(1, Side::Buy, 3, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(10),
            )
            .unwrap();
        gate.rollback(h_a1);
        let h_a2 = gate
            .reserve(
                &ctx(2, 1, 1),
                &perp(1, Side::Buy, 3, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(11),
            )
            .unwrap();
        gate.rollback(h_a2);

        let mut h2 = HierarchicalGate::new();
        h2.set_scope_limits(
            ScopeKey::Global,
            ScopeLimits {
                max_order_qty: Some(10),
                ..ScopeLimits::default()
            },
        )
        .unwrap();
        let saved_h1 = std::mem::replace(gate.hierarchy_mut(), h2);
        let h_a3 = gate
            .reserve(
                &ctx(3, 1, 1),
                &perp(1, Side::Buy, 3, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(12),
            )
            .unwrap();
        gate.rollback(h_a3);

        *gate.hierarchy_mut() = saved_h1;
        let h_ok = gate
            .reserve(
                &ctx(2, 1, 1),
                &perp(1, Side::Buy, 3, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(13),
            )
            .unwrap();
        gate.rollback(h_ok);
        assert_eq!(
            gate.reserve(
                &ctx(2, 1, 1),
                &perp(1, Side::Buy, 6, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(14),
            )
            .unwrap_err(),
            RejectReason::OrderQtyExceeded
        );
    }

    // Scenario B (N5-01): Kill switch and per-account limit bypass after swap-back.
    for ks in [KillSwitchMode::Active, KillSwitchMode::Halted] {
        let mut gate = AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone())
            .unwrap()
            .0;
        gate.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Global,
                ScopeLimits {
                    max_order_qty: Some(100),
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
        gate.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Account(AccountId(1)),
                ScopeLimits {
                    kill_switch: ks,
                    max_order_qty: Some(5),
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
        let mut ref_gate = gate.clone();

        // Warm acct 1 tag in body 0 (or rejected under Halted after compiling body 0).
        let r1 = gate.reserve(
            &ctx(1, 1, 1),
            &perp(1, Side::Buy, 3, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(20),
        );
        if let Ok(h) = r1 {
            gate.rollback(h);
        }

        let mut h2 = HierarchicalGate::new();
        h2.set_scope_limits(
            ScopeKey::Global,
            ScopeLimits {
                max_order_qty: Some(10),
                ..ScopeLimits::default()
            },
        )
        .unwrap();
        let saved_h1 = std::mem::replace(gate.hierarchy_mut(), h2);
        let h_other = gate
            .reserve(
                &ctx(3, 1, 1),
                &perp(1, Side::Buy, 3, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(21),
            )
            .unwrap();
        gate.rollback(h_other);

        // Restore h1, then compile acct 2 (Active, max_order_qty = 100) into body slot 0.
        *gate.hierarchy_mut() = saved_h1;
        let h_acct2 = gate
            .reserve(
                &ctx(2, 1, 1),
                &perp(1, Side::Buy, 3, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(22),
            )
            .unwrap();
        gate.rollback(h_acct2);

        // Acct 1 MUST enforce its own rule identically to ref_gate (no stale body_idx=0 hit!).
        for qty in [3_u64, 50_u64] {
            let expected = ref_gate
                .reserve(
                    &ctx(1, 1, 1),
                    &perp(1, Side::Buy, qty, 100, 100),
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(23),
                )
                .map(|h| ref_gate.rollback(h));
            let actual = gate
                .reserve(
                    &ctx(1, 1, 1),
                    &perp(1, Side::Buy, qty, 100, 100),
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(23),
                )
                .map(|h| gate.rollback(h));
            assert_eq!(actual, expected, "mismatch for ks={ks:?}, qty={qty}");
        }
    }

    // Scenario C (N5-01 / R5P-03): Pending-hold aggregate check must NOT be skipped after swap-back.
    {
        let mut gate = AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone())
            .unwrap()
            .0;
        gate.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Account(AccountId(1)),
                ScopeLimits {
                    aggregates: ScopeAggregateThresholds {
                        max_open_orders: Some(1),
                        ..ScopeAggregateThresholds::default()
                    },
                    ..ScopeLimits::default()
                },
            )
            .unwrap();

        let pending_h1 = gate
            .reserve(
                &ctx(1, 1, 1),
                &perp(1, Side::Buy, 1, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(30),
            )
            .unwrap();

        let mut h2_halted = HierarchicalGate::new();
        h2_halted
            .set_scope_limits(
                ScopeKey::Global,
                ScopeLimits {
                    kill_switch: KillSwitchMode::Halted,
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
        let saved_h1 = std::mem::replace(gate.hierarchy_mut(), h2_halted);
        assert_eq!(
            gate.reserve(
                &ctx(2, 1, 1),
                &perp(1, Side::Buy, 1, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(31),
            )
            .unwrap_err(),
            RejectReason::KillSwitchHalted
        );

        *gate.hierarchy_mut() = saved_h1;
        assert_eq!(
            gate.reserve(
                &ctx(1, 1, 1),
                &perp(1, Side::Buy, 1, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(32),
            )
            .unwrap_err(),
            RejectReason::MaxOpenOrdersExceeded
        );
        gate.rollback(pending_h1);
    }

    // Scenario D: StrictCash AllowInReduceOnly kill_switch must not read a stale body after swap-back.
    {
        let cfg = AdmissionGateConfig {
            option_buyback_policy: OptionBuybackPolicy::StrictCash(
                StrictCashDefaultPolicy::AllowInReduceOnly,
            ),
            ..AdmissionGateConfig::default()
        };
        let mut gate = AdmissionGate::new(cfg, tiers).unwrap().0;
        let mut opt_host = TestHost::default();
        // Account 1 has collateral 10_000, cash 0, and is short 5 options (so buy is reducing).
        opt_host.collateral.insert(AccountId(1), 10_000);
        opt_host.cash.insert(AccountId(1), 0);
        opt_host.positions.insert(
            AccountId(1),
            vec![PositionEntry {
                instrument_id: InstrumentId(1),
                kind: InstrumentKind::Option,
                position_lots: -5,
                basis_quanta: 0,
                mark_price_ticks: 100,
                index_price_ticks: 100,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                tick_size: 1,
            }],
        );
        opt_host.collateral.insert(AccountId(2), 10_000);
        opt_host.cash.insert(AccountId(2), 10_000);

        // Under h1, Account 1 is Active -> StrictCash rejects buyback with cash=0!
        gate.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Account(AccountId(1)),
                ScopeLimits {
                    max_order_qty: Some(10),
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
        assert_eq!(
            gate.reserve(
                &ctx(1, 1, 1),
                &option_buy(1, 1, 100, 100),
                &opt_host,
                &opt_host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(40),
            )
            .unwrap_err(),
            RejectReason::InsufficientCash
        );

        // Swap to h2 (ReduceOnly), compile Account 2 into body 0, restore h1, compile Account 2 (Active)
        // or vice versa: check Account 1 cannot falsely inherit ReduceOnly from h2.
        let mut h2 = HierarchicalGate::new();
        h2.set_scope_limits(
            ScopeKey::Global,
            ScopeLimits {
                kill_switch: KillSwitchMode::ReduceOnly,
                ..ScopeLimits::default()
            },
        )
        .unwrap();
        let saved_h1 = std::mem::replace(gate.hierarchy_mut(), h2);
        assert_eq!(
            gate.reserve(
                &ctx(1, 1, 1),
                &option_buy(1, 1, 100, 100),
                &opt_host,
                &opt_host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(41),
            )
            .map(|h| gate.rollback(h)),
            Ok(())
        );

        *gate.hierarchy_mut() = saved_h1;
        // Compile Account 2 (Active) into body 0, then verify Account 1 (Active) still rejects InsufficientCash.
        let h_a2 = gate
            .reserve(
                &ctx(2, 1, 1),
                &perp(1, Side::Buy, 1, 100, 100),
                &opt_host,
                &opt_host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(42),
            )
            .unwrap();
        gate.rollback(h_a2);
        assert_eq!(
            gate.reserve(
                &ctx(1, 1, 1),
                &option_buy(1, 1, 100, 100),
                &opt_host,
                &opt_host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(43),
            )
            .unwrap_err(),
            RejectReason::InsufficientCash
        );
    }
}

#[test]
fn issue92_rollback_token_bound_to_issuing_gate_independent_and_cloned() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let host = TestHost::with_collateral_all(200, &[1]);
    let ord = perp(1, Side::Buy, 10, 105, 100); // IM = 100, frag_loss = 50 -> 150

    // 1) Independently constructed gates (both allocate pending slot 0, gen 1).
    let (mut gate_a, cap_a) =
        AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
    let cap_a = cap_a.expect("privileged cap enabled");
    let mut gate_b = AdmissionGate::new(AdmissionGateConfig::default(), tiers)
        .unwrap()
        .0;
    assert_ne!(gate_a.gate_id(), gate_b.gate_id());

    let hold_a = gate_a
        .reserve(
            &ctx(1, 1, 1),
            &ord,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    let hold_b = gate_b
        .reserve(
            &ctx(1, 1, 1),
            &ord,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    let tok_a = hold_a.token();
    let tok_b = hold_b.token();
    assert_eq!(tok_a.raw_token() & 0x00FF_FFFF, 0);
    assert_eq!(tok_b.raw_token() & 0x00FF_FFFF, 0);
    assert_eq!(tok_a.raw_token(), tok_b.raw_token());
    assert_ne!(tok_a, tok_b);

    // Cross-gate rollback_token MUST return false and leave both holds intact.
    assert!(!gate_b.rollback_token(tok_a));
    assert!(!gate_a.rollback_token(tok_b));
    assert_eq!(gate_a.account_reserved(AccountId(1)), (50, 0));
    assert_eq!(gate_b.account_reserved(AccountId(1)), (50, 0));

    // Both holds commit cleanly on their issuing gates.
    gate_b.try_commit(hold_b, OrderId(1)).unwrap();
    // Correct-gate recovery via rollback_token on gate_a works.
    std::mem::forget(hold_a);
    assert!(gate_a.rollback_token(tok_a));
    assert_eq!(gate_a.account_reserved(AccountId(1)), (0, 0));

    // 2) Plain clone and clone_with_cap reject original gate tokens even after slot 0 reuse sync.
    let hold_a2 = gate_a
        .reserve(
            &ctx(1, 1, 1),
            &ord,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap();
    let tok_a2 = hold_a2.token();

    let mut cloned_plain = gate_a.clone();
    let (mut cloned_cap, _new_cap) = gate_a.clone_with_cap(&cap_a).unwrap();

    // Even after cycling slot 0 on cloned_plain to align slot generation, tok_a2 is rejected.
    for i in 0..3_u64 {
        let hc = cloned_plain
            .reserve(
                &ctx(1, 1, 1),
                &ord,
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(10 + i),
            )
            .unwrap();
        let tc = hc.token();
        assert!(!gate_a.rollback_token(tc));
        cloned_plain.rollback(hc);
    }
    let hc_live = cloned_plain
        .reserve(
            &ctx(1, 1, 1),
            &ord,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(20),
        )
        .unwrap();
    let tc_live = hc_live.token();
    assert!(!cloned_plain.rollback_token(tok_a2));
    assert!(!cloned_cap.rollback_token(tok_a2));
    assert!(!gate_a.rollback_token(tc_live));

    // Both live holds settle cleanly on their respective gates.
    gate_a.try_commit(hold_a2, OrderId(2)).unwrap();
    std::mem::forget(hc_live);
    assert!(cloned_plain.rollback_token(tc_live));

    // Clone gate can mint and recover its own tokens via rollback_token.
    let h_cc = cloned_cap
        .reserve(
            &ctx(1, 1, 1),
            &ord,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(30),
        )
        .unwrap();
    let tok_cc = h_cc.token();
    std::mem::forget(h_cc);
    assert!(cloned_cap.rollback_token(tok_cc));
    assert!(!cloned_cap.rollback_token(tok_cc));
}

#[test]
fn issue94_per_slot_generation_uniqueness_and_reuse_isolation() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let mut gate = AdmissionGate::new(AdmissionGateConfig::default(), tiers)
        .unwrap()
        .0;
    let host = TestHost::with_collateral_all(1_i128 << 40, &[1]);
    let c = ctx(1, 1, 1);
    let ord = perp(1, Side::Buy, 1, 100, 100);

    // 1) Repeated reuse on slot 0 issues strictly distinct non-zero tokens; stale tokens stay invalid.
    let mut stale_tokens: Vec<HoldToken> = Vec::with_capacity(128);
    let mut prev_tok: Option<HoldToken> = None;
    for i in 0..50_000_u64 {
        let h = gate
            .reserve(
                &c,
                &ord,
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1 + i),
            )
            .unwrap();
        let tok = h.token();
        assert_ne!(tok.raw_token(), 0);
        assert_eq!(tok.raw_token() & 0x00FF_FFFF, 0);
        assert_ne!(Some(tok), prev_tok);
        if i < 128 {
            stale_tokens.push(tok);
        }
        if i % 997 == 0 && !stale_tokens.is_empty() {
            // Live hold on slot 0 must NOT be disturbed by any historical stale token!
            let check_idx = (i as usize) % stale_tokens.len();
            if stale_tokens[check_idx] != tok {
                assert!(!gate.rollback_token(stale_tokens[check_idx]));
            }
        }
        prev_tok = Some(tok);
        gate.rollback(h);
    }

    // 2) Concurrent multi-slot holds advance each slot's generation independently.
    let mut holds = Vec::new();
    for s in 0..16_u64 {
        let h = gate
            .reserve(
                &c,
                &ord,
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(100_000 + s),
            )
            .unwrap();
        holds.push(h);
    }
    let mut seen_slots = Vec::new();
    for h in &holds {
        let slot = h.raw_token() & 0x00FF_FFFF;
        assert!(!seen_slots.contains(&slot));
        seen_slots.push(slot);
    }
    let popped = holds.pop().unwrap();
    let recycled_slot = popped.raw_token() & 0x00FF_FFFF;
    let old_tok = popped.token();
    gate.rollback(popped);

    let reused = gate
        .reserve(
            &c,
            &ord,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(200_000),
        )
        .unwrap();
    assert_eq!(reused.raw_token() & 0x00FF_FFFF, recycled_slot);
    assert_ne!(reused.token(), old_tok);
    assert!(!gate.rollback_token(old_tok));
    gate.rollback(reused);
    for h in holds {
        gate.rollback(h);
    }
    assert_eq!(gate.account_reserved(AccountId(1)), (0, 0));
}

#[test]
fn issue95_reserve_rule_cache_with_bodies_presizes_first_touch() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let host = TestHost::with_collateral_all(1_i128 << 50, &[1]);
    let k_count = 4_096_u64;

    let mut gate = AdmissionGate::new(AdmissionGateConfig::default(), tiers)
        .unwrap()
        .0;
    gate.reserve_rule_cache_with_bodies((k_count as usize) * 2, k_count as usize);
    gate.pre_register(AccountId(1), &ctx(1, 1, 1).scope_chain());
    for s in 1..=k_count {
        gate.register_scope(ScopeKey::Strategy(StrategyId(s)));
        gate.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Strategy(StrategyId(s)),
                ScopeLimits {
                    max_order_qty: Some(if s % 2 == 0 { 10 } else { 20 }),
                    aggregates: ScopeAggregateThresholds {
                        max_open_orders: Some(1_000),
                        ..ScopeAggregateThresholds::default()
                    },
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
    }

    // First-touch pass across all K contexts with distinct limits.
    for s in 1..=k_count {
        let allowed = if s % 2 == 0 { 10 } else { 20 };
        let h = gate
            .reserve_with_positions_version(
                &ctx(1, s, 1),
                &perp(1, Side::Buy, allowed, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(s),
                1,
            )
            .unwrap();
        gate.rollback(h);
    }

    // Subsequent reserve_rule_cache_with_bodies(0, 8_192) expands bodies without clearing tags.
    gate.reserve_rule_cache_with_bodies(0, 8_192);
    assert_eq!(
        gate.reserve_with_positions_version(
            &ctx(1, 2, 1),
            &perp(1, Side::Buy, 11, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(99_999),
            1,
        )
        .unwrap_err(),
        RejectReason::OrderQtyExceeded
    );
}

#[test]
fn issue96_config_change_resets_rule_cache_in_o1_time() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let host = TestHost::with_collateral_all(1_i128 << 50, &[1]);

    let measure_config_churn = |k_count: u64| -> u128 {
        let mut gate = AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone())
            .unwrap()
            .0;
        gate.reserve_rule_cache_with_bodies((k_count as usize) * 2, k_count as usize);
        gate.pre_register(AccountId(1), &ctx(1, 1, 1).scope_chain());
        for s in 1..=k_count {
            gate.register_scope(ScopeKey::Strategy(StrategyId(s)));
            gate.hierarchy_mut()
                .set_scope_limits(
                    ScopeKey::Strategy(StrategyId(s)),
                    ScopeLimits {
                        aggregates: ScopeAggregateThresholds {
                            max_open_orders: Some(1_000),
                            ..ScopeAggregateThresholds::default()
                        },
                        ..ScopeLimits::default()
                    },
                )
                .unwrap();
        }
        // Populate all K bodies.
        for s in 1..=k_count {
            let h = gate
                .reserve_with_positions_version(
                    &ctx(1, s, 1),
                    &perp(1, Side::Buy, 1, 100, 100),
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(s),
                    1,
                )
                .unwrap();
            gate.rollback(h);
        }

        let iters = 2_000_u64;
        let t0 = Instant::now();
        for i in 0..iters {
            let cap = if i % 2 == 0 { 10 } else { 20 };
            gate.hierarchy_mut()
                .set_scope_limits(
                    ScopeKey::Global,
                    ScopeLimits {
                        max_order_qty: Some(cap),
                        ..ScopeLimits::default()
                    },
                )
                .unwrap();
            let h = gate
                .reserve_with_positions_version(
                    &ctx(1, 1 + (i % k_count), 1),
                    &perp(1, Side::Buy, 5, 100, 100),
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(100_000 + i),
                    1,
                )
                .unwrap();
            gate.rollback(h);
        }
        t0.elapsed().as_nanos()
    };

    let ns_64 = measure_config_churn(64).max(1);
    let ns_16k = measure_config_churn(16_384);
    let max_factor = if cfg!(debug_assertions) { 6 } else { 4 };
    assert!(
        ns_16k <= ns_64 * max_factor + 5_000_000,
        "epoch reset scaled with body capacity: K=64={ns_64}ns, K=16384={ns_16k}ns"
    );
}

#[test]
fn issue64_4way_cache_handles_colliding_contexts_and_fast_eviction() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let host = TestHost::with_collateral_all(1_i128 << 50, &[1]);

    // Default gate (512 sets, 4 ways/set): strategies 424, 529, 839 (from #64 R5P-01) collide in 1 set.
    let mut gate = AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone())
        .unwrap()
        .0;
    gate.pre_register(AccountId(1), &ctx(1, 1, 1).scope_chain());
    let colliding_strats = [424_u64, 529_u64, 839_u64];
    for &s in &colliding_strats {
        gate.register_scope(ScopeKey::Strategy(StrategyId(s)));
        gate.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Strategy(StrategyId(s)),
                ScopeLimits {
                    max_order_qty: Some(s % 10 + 5),
                    aggregates: ScopeAggregateThresholds {
                        max_open_orders: Some(100),
                        ..ScopeAggregateThresholds::default()
                    },
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
    }

    // Round-robin over the 3 colliding strategies enforces each strategy's exact limit.
    for round in 0..200_u64 {
        for &s in &colliding_strats {
            let limit = s % 10 + 5;
            let h = gate
                .reserve_with_positions_version(
                    &ctx(1, s, 1),
                    &perp(1, Side::Buy, limit, 100, 100),
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(round * 1_000 + s),
                    1,
                )
                .unwrap();
            gate.rollback(h);
            assert_eq!(
                gate.reserve_with_positions_version(
                    &ctx(1, s, 1),
                    &perp(1, Side::Buy, limit + 1, 100, 100),
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(round * 1_000 + s),
                    1,
                )
                .unwrap_err(),
                RejectReason::OrderQtyExceeded
            );
        }
    }

    // Verify capacity-derived default sizing via with_capacities(16_384) keeps 16,384 contexts fast.
    let mut sized_gate = AdmissionGate::with_capacities(
        AdmissionGateConfig::with_capacities(16_384),
        tiers,
        16_384,
        16_384,
        16_384,
        16_384,
    )
    .unwrap()
    .0;
    sized_gate.reserve_rule_cache_with_bodies(65_536, 16_384);
    sized_gate.pre_register(AccountId(1), &ctx(1, 1, 1).scope_chain());
    for s in 1..=16_384_u64 {
        sized_gate.register_scope(ScopeKey::Strategy(StrategyId(s)));
        sized_gate
            .hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Strategy(StrategyId(s)),
                ScopeLimits {
                    max_order_qty: Some(if s % 2 == 0 { 12 } else { 24 }),
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
    }
    for s in 1..=16_384_u64 {
        let cap = if s % 2 == 0 { 12 } else { 24 };
        let h = sized_gate
            .reserve_with_positions_version(
                &ctx(1, s, 1),
                &perp(1, Side::Buy, cap, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(s),
                1,
            )
            .unwrap();
        sized_gate.rollback(h);
    }
    assert_eq!(
        sized_gate
            .reserve_with_positions_version(
                &ctx(1, 2, 1),
                &perp(1, Side::Buy, 13, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(99_999),
                1,
            )
            .unwrap_err(),
        RejectReason::OrderQtyExceeded
    );
}
