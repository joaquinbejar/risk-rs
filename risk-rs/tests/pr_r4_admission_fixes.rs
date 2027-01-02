//! Regression tests for Round-4 `AdmissionGate` correctness fixes:
//! - #65: Oracle path partial fill updates `per_lot_frag_loss` via unified `refresh_line_orders_for_mark`.
//! - #66: Mixed oracle / built-in reserve calls keep line aggregates and `last_mark_seq` consistent
//!   (plus zeroing empty-line sums in `refresh_line_orders_for_mark` and safe `last_mark_seq` at hold creation).
//! - #67: Spot buy enforces `collateral - existing_res - cand_res >= account_req` on both built-in and oracle paths.
//! - #68: `OptionBuybackPolicy::StrictCash` reserves buyback cash across pending/committed/fill/resize/release
//!   and shares free-cash budget symmetrically with spot buys.
//! - #69: `resize` rejects `ctx.scope_chain() != live.scope_chain` with `InvalidState`.
//! - #70: Foreign gate hold recovery via `try_commit_or_return`, `try_rollback`, and `rollback_token`
//!   while preserving non-panicking `commit` / `try_commit`.

use std::collections::BTreeMap;

use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    AdmissionHold, FeeModel, FeeTreatment, FillSubsetSemantics, InstrumentId, InstrumentKind,
    LinearTierTable, MarginOracle, MarginQuery, MarginResult, NewOrderInput, OptionBuybackPolicy,
    OrderId, OrderShape, PositionEntry, PrivilegedOrigin, ProportionalFeeModel, RejectReason,
    RiskContext, RiskError, ScopeAggregateThresholds, ScopeExposureView, ScopeKey, ScopeLimits,
    Side, StrategyId, StrictCashDefaultPolicy, TimestampNs, UnderlyingId, VenueId, ZeroFeeModel,
};

#[derive(Default)]
struct TestHost {
    cash: BTreeMap<AccountId, i128>,
    collateral: BTreeMap<AccountId, i128>,
    base: BTreeMap<(AccountId, u64), i128>,
    positions: BTreeMap<AccountId, Vec<PositionEntry>>,
    scope_pos: BTreeMap<(ScopeKey, InstrumentId), i64>,
    scope_gross: BTreeMap<ScopeKey, i128>,
    scope_net: BTreeMap<ScopeKey, i128>,
    scope_equity: BTreeMap<ScopeKey, Option<i128>>,
}

impl TestHost {
    fn with_collateral_and_cash(col: i128, cash: i128) -> Self {
        let mut h = Self::default();
        h.collateral.insert(AccountId(1), col);
        h.cash.insert(AccountId(1), cash);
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

    fn base_quanta(&self, account: AccountId, asset: u64) -> Result<i128, RiskError> {
        Ok(*self.base.get(&(account, asset)).unwrap_or(&0))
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

fn spot(inst: u64, side: Side, qty: u64, limit: u128) -> NewOrderInput {
    NewOrderInput {
        instrument_id: InstrumentId(inst),
        kind: InstrumentKind::Spot,
        side,
        qty_lots: qty,
        limit_price_ticks: limit,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks: limit,
        index_price_ticks: limit,
        tick_size: 1,
        is_cancel: false,
        reduce_only: false,
        trigger: false,
    }
}

fn option_order(inst: u64, side: Side, qty: u64, limit: u128, mark: u128) -> NewOrderInput {
    NewOrderInput {
        instrument_id: InstrumentId(inst),
        kind: InstrumentKind::Option,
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

fn pos_entry(inst: u64, kind: InstrumentKind, lots: i64, mark: u128) -> PositionEntry {
    PositionEntry {
        instrument_id: InstrumentId(inst),
        kind,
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

/// Additive `MarginOracle` backed by `LinearTierTable` matching `AdmissionGate`'s built-in
/// `WorstCaseFillSubset` arithmetic.
struct LinearTableOracle {
    tiers: LinearTierTable,
}

impl MarginOracle for LinearTableOracle {
    fn fill_subset_semantics(&self) -> FillSubsetSemantics {
        FillSubsetSemantics::WorstCaseFillSubset
    }

    fn evaluate_margin(&self, q: &MarginQuery<'_>) -> Result<MarginResult, RiskError> {
        #[derive(Default)]
        struct Line {
            kind: Option<InstrumentKind>,
            pos: i64,
            mark: u128,
            lot_size: u128,
            c_num: u128,
            c_den: u128,
            buys: u64,
            sells: u64,
            frag_loss: i128,
            raw_loss_pos: i128,
        }
        let mut lines: BTreeMap<InstrumentId, Line> = BTreeMap::new();
        for p in q.positions {
            if p.kind == InstrumentKind::Spot {
                continue;
            }
            let l = lines.entry(p.instrument_id).or_default();
            l.kind = Some(p.kind);
            l.pos += p.position_lots;
            l.mark = p.mark_price_ticks;
            l.lot_size = p.lot_size;
            l.c_num = p.contract_num;
            l.c_den = p.contract_den;
        }
        for r in q.resting_orders {
            if r.kind == InstrumentKind::Spot {
                continue;
            }
            let l = lines.entry(r.instrument_id).or_default();
            l.kind = Some(r.kind);
            l.mark = r.mark_price_ticks;
            l.lot_size = r.lot_size;
            l.c_num = r.contract_num;
            l.c_den = r.contract_den;
            match r.side {
                Side::Buy => l.buys += r.qty_lots,
                Side::Sell => l.sells += r.qty_lots,
            }
            l.frag_loss += r.frag_loss_quanta;
            l.raw_loss_pos += r.raw_loss_quanta.max(0);
        }

        let mut pos_im_total = 0_i128;
        let mut pos_mm_total = 0_i128;
        let mut req_with_orders = 0_i128;
        for l in lines.values() {
            let Some(kind) = l.kind else {
                continue;
            };
            if kind == InstrumentKind::Spot {
                continue;
            }
            let q_lots = i128::from(l.pos);
            let (im_q, mm_q) = if l.pos == 0 {
                (0, 0)
            } else {
                self.tiers
                    .margin_for_lots(q_lots, l.mark, l.lot_size, l.c_num, l.c_den)?
            };
            pos_im_total += im_q;
            pos_mm_total += mm_q;

            let im_b = if l.buys == 0 {
                im_q
            } else {
                self.tiers.im_for_lots(
                    q_lots + i128::from(l.buys),
                    l.mark,
                    l.lot_size,
                    l.c_num,
                    l.c_den,
                )?
            };
            let im_s = if l.sells == 0 {
                im_q
            } else {
                self.tiers.im_for_lots(
                    q_lots - i128::from(l.sells),
                    l.mark,
                    l.lot_size,
                    l.c_num,
                    l.c_den,
                )?
            };
            let loss = match q.fee_treatment {
                FeeTreatment::RestingFeesIncluded => l.frag_loss,
                FeeTreatment::Adr0014 => l.raw_loss_pos,
            };
            req_with_orders += im_q.max(im_b).max(im_s) + loss;
        }
        Ok(MarginResult {
            initial_margin_positions_only: pos_im_total,
            maintenance_margin: pos_mm_total,
            required_with_orders: req_with_orders,
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn min_collateral_for_probe(
    gate: &mut AdmissionGate,
    acct: AccountId,
    c: &RiskContext,
    ord: &NewOrderInput,
    host: &mut TestHost,
    fee_model: &dyn FeeModel,
    oracle: Option<&dyn MarginOracle>,
    hi_bound: i128,
) -> Option<i128> {
    let orig = host.collateral.get(&acct).copied().unwrap_or(0);
    let mut lo = 0_i128;
    let mut hi = hi_bound;
    let mut ans = None;
    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        host.collateral.insert(acct, mid);
        match gate.reserve(c, ord, host, host, fee_model, oracle, None, TimestampNs(1)) {
            Ok(h) => {
                gate.rollback(h);
                ans = Some(mid);
                hi = mid - 1;
            }
            Err(RejectReason::InsufficientCollateral) => {
                lo = mid + 1;
            }
            Err(_) => {
                host.collateral.insert(acct, orig);
                return None;
            }
        }
    }
    host.collateral.insert(acct, orig);
    ans
}

struct XorShift64(u64);
impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn gen_range(&mut self, n: usize) -> usize {
        (self.next() as usize) % n
    }
}

#[test]
fn issue_65_oracle_path_partial_fill_updates_per_lot_frag_loss() {
    // Exact scenario from #65 (N3-01):
    // Sell 5 @ 90 reserved and committed at mark 90 (loss 0).
    // Mark moves to 150 (IM 10% -> 5*150*10% = 75, loss 5*60 = 300, probe 1@100 -> 10 => 385).
    // 1 lot fills: short 1 @ 150 (IM 15), resting Sell 4 @ 90 at mark 150 (IM 4-1=3*150*10% = 45?
    // Wait: max(IM(-1)=15, IM(-1-4=-5)=75) = 75 + loss 4*60 = 240 + probe 10 = 325!).
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let oracle = LinearTableOracle {
        tiers: tiers.clone(),
    };
    let (mut g_oracle, _) =
        AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
    let (mut g_fresh, _) = AdmissionGate::new(AdmissionGateConfig::default(), tiers).unwrap();

    let mut host = TestHost::with_collateral_and_cash(10_000, 10_000);
    let o = perp(1, Side::Sell, 5, 90, 90);
    let h = g_oracle
        .reserve(
            &ctx(1, 1, 1),
            &o,
            &host,
            &host,
            &ZeroFeeModel,
            Some(&oracle),
            None,
            TimestampNs(1),
        )
        .unwrap();
    g_oracle.commit(h, OrderId(1));

    g_oracle.update_mark(InstrumentId(1), 150, 150);
    let probe = perp(2, Side::Buy, 1, 100, 100);
    let before = min_collateral_for_probe(
        &mut g_oracle,
        AccountId(1),
        &ctx(1, 1, 2),
        &probe,
        &mut host,
        &ZeroFeeModel,
        Some(&oracle),
        2_000,
    );
    assert_eq!(before, Some(385));

    // Partial fill of 1 lot -> host reflects short 1 on inst 1 at mark 150.
    g_oracle.on_fill(OrderId(1), 1, 90, 0);
    host.positions.insert(
        AccountId(1),
        vec![pos_entry(1, InstrumentKind::LinearFutureOrPerp, -1, 150)],
    );

    let after = min_collateral_for_probe(
        &mut g_oracle,
        AccountId(1),
        &ctx(1, 1, 2),
        &probe,
        &mut host,
        &ZeroFeeModel,
        Some(&oracle),
        2_000,
    );

    // Reference fresh gate holding short 1 @ 150 and resting Sell 4 @ 90 at mark 150.
    let h_ref = g_fresh
        .reserve(
            &ctx(1, 1, 1),
            &perp(1, Side::Sell, 4, 90, 150),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    g_fresh.commit(h_ref, OrderId(1));
    let expected = min_collateral_for_probe(
        &mut g_fresh,
        AccountId(1),
        &ctx(1, 1, 2),
        &probe,
        &mut host,
        &ZeroFeeModel,
        None,
        2_000,
    );

    assert_eq!(expected, Some(325));
    assert_eq!(after, expected);
}

#[test]
fn issue_66_mixed_oracle_and_builtin_paths_exact_scenarios() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let oracle = LinearTableOracle {
        tiers: tiers.clone(),
    };

    // Scenario A (WorstCaseFillSubset + Adr0014):
    // Commit Sell 3 @ 110 at mark 100 (built-in); mark 71; fill 2 lots + built-in probe;
    // mark 149; oracle probe; fill last lot + release; built-in probe must equal fresh gate (55).
    let cfg_a = AdmissionGateConfig {
        fee_treatment: FeeTreatment::Adr0014,
        ..AdmissionGateConfig::default()
    };
    let (mut g, _) = AdmissionGate::new(cfg_a, tiers.clone()).unwrap();
    let (mut g_fresh, _) = AdmissionGate::new(cfg_a, tiers.clone()).unwrap();
    let mut host = TestHost::with_collateral_and_cash(10_000, 10_000);

    let h = g
        .reserve(
            &ctx(1, 1, 1),
            &perp(1, Side::Sell, 3, 110, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    g.commit(h, OrderId(1));
    g.update_mark(InstrumentId(1), 71, 71);
    g.on_fill(OrderId(1), 2, 220, 0);
    host.positions.insert(
        AccountId(1),
        vec![pos_entry(1, InstrumentKind::LinearFutureOrPerp, -2, 71)],
    );
    let probe = perp(2, Side::Buy, 1, 100, 100);
    let _ = min_collateral_for_probe(
        &mut g,
        AccountId(1),
        &ctx(1, 1, 2),
        &probe,
        &mut host,
        &ZeroFeeModel,
        None,
        1_000,
    );
    g.update_mark(InstrumentId(1), 149, 149);
    host.positions.insert(
        AccountId(1),
        vec![pos_entry(1, InstrumentKind::LinearFutureOrPerp, -2, 149)],
    );
    let _ = min_collateral_for_probe(
        &mut g,
        AccountId(1),
        &ctx(1, 1, 2),
        &probe,
        &mut host,
        &ZeroFeeModel,
        Some(&oracle),
        1_000,
    );
    g.on_fill(OrderId(1), 1, 110, 0);
    g.release(OrderId(1));
    host.positions.insert(
        AccountId(1),
        vec![pos_entry(1, InstrumentKind::LinearFutureOrPerp, -3, 149)],
    );
    let got_a = min_collateral_for_probe(
        &mut g,
        AccountId(1),
        &ctx(1, 1, 2),
        &probe,
        &mut host,
        &ZeroFeeModel,
        None,
        1_000,
    );
    let exp_a = min_collateral_for_probe(
        &mut g_fresh,
        AccountId(1),
        &ctx(1, 1, 2),
        &probe,
        &mut host,
        &ZeroFeeModel,
        None,
        1_000,
    );
    assert_eq!(exp_a, Some(55));
    assert_eq!(got_a, exp_a);

    // Scenario B (default RestingFeesIncluded):
    // Commit Buy 1 @ 78 at mark 100; mark 76; probe with oracle; commit Buy 8 @ 48 at mark 76 with oracle;
    // built-in probe must match fresh gate (81).
    let (mut gb, _) = AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
    let (mut gb_fresh, _) = AdmissionGate::new(AdmissionGateConfig::default(), tiers).unwrap();
    let mut host_b = TestHost::with_collateral_and_cash(10_000, 10_000);
    let h1 = gb
        .reserve(
            &ctx(1, 1, 1),
            &perp(1, Side::Buy, 1, 78, 100),
            &host_b,
            &host_b,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    gb.commit(h1, OrderId(1));
    gb.update_mark(InstrumentId(1), 76, 76);
    let _ = min_collateral_for_probe(
        &mut gb,
        AccountId(1),
        &ctx(1, 1, 2),
        &probe,
        &mut host_b,
        &ZeroFeeModel,
        Some(&oracle),
        1_000,
    );
    let h2 = gb
        .reserve(
            &ctx(1, 1, 1),
            &perp(1, Side::Buy, 8, 48, 76),
            &host_b,
            &host_b,
            &ZeroFeeModel,
            Some(&oracle),
            None,
            TimestampNs(2),
        )
        .unwrap();
    gb.commit(h2, OrderId(2));
    let got_b = min_collateral_for_probe(
        &mut gb,
        AccountId(1),
        &ctx(1, 1, 2),
        &probe,
        &mut host_b,
        &ZeroFeeModel,
        None,
        1_000,
    );

    let rf1 = gb_fresh
        .reserve(
            &ctx(1, 1, 1),
            &perp(1, Side::Buy, 1, 78, 76),
            &host_b,
            &host_b,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    gb_fresh.commit(rf1, OrderId(1));
    let rf2 = gb_fresh
        .reserve(
            &ctx(1, 1, 1),
            &perp(1, Side::Buy, 8, 48, 76),
            &host_b,
            &host_b,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap();
    gb_fresh.commit(rf2, OrderId(2));
    let exp_b = min_collateral_for_probe(
        &mut gb_fresh,
        AccountId(1),
        &ctx(1, 1, 2),
        &probe,
        &mut host_b,
        &ZeroFeeModel,
        None,
        1_000,
    );
    assert_eq!(exp_b, Some(81));
    assert_eq!(got_b, exp_b);

    // Scenario C: Privileged reserve on line with existing order at older mark must NOT stamp
    // `last_mark_seq` without refreshing existing order's loss.
    let (mut gc, cap_c) = AdmissionGate::new(
        AdmissionGateConfig::default(),
        LinearTierTable::flat(1_000, 500, 1).unwrap(),
    )
    .unwrap();
    let cap_c = cap_c.unwrap();
    let mut host_c = TestHost::with_collateral_and_cash(10_000, 10_000);
    let hc1 = gc
        .reserve(
            &ctx(1, 1, 1),
            &perp(1, Side::Buy, 1, 78, 100),
            &host_c,
            &host_c,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    gc.commit(hc1, OrderId(1));
    let hc_priv = gc
        .evaluate_privileged(
            &cap_c,
            PrivilegedOrigin::LiquidationCloseout,
            &ctx(1, 1, 1),
            &perp(1, Side::Buy, 8, 48, 76),
            &host_c,
            &ZeroFeeModel,
        )
        .unwrap();
    gc.commit(hc_priv, OrderId(2));
    let got_c = min_collateral_for_probe(
        &mut gc,
        AccountId(1),
        &ctx(1, 1, 2),
        &probe,
        &mut host_c,
        &ZeroFeeModel,
        None,
        1_000,
    );
    assert_eq!(got_c, Some(81));
}

#[test]
fn issue_66_oracle_builtin_alternating_fuzz_200_seeds() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let oracle = LinearTableOracle {
        tiers: tiers.clone(),
    };
    let fee_model = ProportionalFeeModel {
        max_rate_bps: 10,
        flat_per_fill_quanta: 0,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    };

    for &fee_treatment in &[FeeTreatment::RestingFeesIncluded, FeeTreatment::Adr0014] {
        let cfg = AdmissionGateConfig {
            fee_treatment,
            ..AdmissionGateConfig::default()
        };
        for seed in 1..=200_u64 {
            let mut rng =
                XorShift64(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x517C_C1B7_2722_0A95);
            let (mut g, _) = AdmissionGate::new(cfg, tiers.clone()).unwrap();
            let mut host = TestHost::with_collateral_and_cash(100_000, 100_000);

            #[derive(Clone)]
            struct ShadowOrder {
                oid: OrderId,
                ord: NewOrderInput,
                rem: u64,
            }
            let mut live: Vec<ShadowOrder> = Vec::new();
            let mut marks: BTreeMap<u64, u128> = BTreeMap::from([(1, 100), (2, 100), (3, 100)]);
            let mut pos_lots: BTreeMap<u64, i64> = BTreeMap::new();
            let mut next_oid = 1_u64;

            for step in 0..35_u64 {
                let use_oracle = rng.gen_range(2) == 0;
                let ora: Option<&dyn MarginOracle> = if use_oracle { Some(&oracle) } else { None };
                let action = rng.gen_range(100);
                if action < 45 {
                    // Reserve + commit or rollback on inst 1..=3
                    let inst = (rng.gen_range(3) + 1) as u64;
                    let side = if rng.gen_range(2) == 0 {
                        Side::Buy
                    } else {
                        Side::Sell
                    };
                    let qty = (rng.gen_range(5) + 1) as u64;
                    let mark = *marks.get(&inst).unwrap();
                    let limit = (mark as i128 + (rng.gen_range(41) as i128 - 20)).max(10) as u128;
                    let ord = perp(inst, side, qty, limit, mark);
                    if let Ok(h) = g.reserve(
                        &ctx(1, 1, inst),
                        &ord,
                        &host,
                        &host,
                        &fee_model,
                        ora,
                        None,
                        TimestampNs(step + 1),
                    ) {
                        if rng.gen_range(5) == 0 {
                            g.rollback(h);
                        } else {
                            let oid = OrderId(next_oid);
                            next_oid += 1;
                            g.commit(h, oid);
                            for lo in &mut live {
                                if lo.ord.instrument_id.0 == inst {
                                    lo.ord.mark_price_ticks = mark;
                                    lo.ord.index_price_ticks = mark;
                                }
                            }
                            live.push(ShadowOrder { oid, ord, rem: qty });
                        }
                    }
                } else if action < 65 {
                    // Mark move on inst 1..=3
                    let inst = (rng.gen_range(3) + 1) as u64;
                    let new_mark = (60 + rng.gen_range(90)) as u128;
                    marks.insert(inst, new_mark);
                    g.update_mark(InstrumentId(inst), new_mark, new_mark);
                    let mut pvec = Vec::new();
                    for (&pi, &pl) in &pos_lots {
                        if pl != 0 {
                            pvec.push(pos_entry(
                                pi,
                                InstrumentKind::LinearFutureOrPerp,
                                pl,
                                *marks.get(&pi).unwrap(),
                            ));
                        }
                    }
                    host.positions.insert(AccountId(1), pvec);
                } else if action < 88 && !live.is_empty() {
                    // Partial or full fill
                    let idx = rng.gen_range(live.len());
                    let fill_qty = if live[idx].rem == 1 || rng.gen_range(3) == 0 {
                        live[idx].rem
                    } else {
                        (rng.gen_range((live[idx].rem - 1) as usize) + 1) as u64
                    };
                    let oid = live[idx].oid;
                    let inst = live[idx].ord.instrument_id.0;
                    let side = live[idx].ord.side;
                    g.on_fill(oid, fill_qty, 0, 0);
                    live[idx].rem -= fill_qty;
                    let delta = match side {
                        Side::Buy => i64::try_from(fill_qty).unwrap(),
                        Side::Sell => -i64::try_from(fill_qty).unwrap(),
                    };
                    *pos_lots.entry(inst).or_insert(0) += delta;
                    let mut pvec = Vec::new();
                    for (&pi, &pl) in &pos_lots {
                        if pl != 0 {
                            pvec.push(pos_entry(
                                pi,
                                InstrumentKind::LinearFutureOrPerp,
                                pl,
                                *marks.get(&pi).unwrap(),
                            ));
                        }
                    }
                    host.positions.insert(AccountId(1), pvec);
                    if live[idx].rem == 0 {
                        g.release(oid);
                        live.remove(idx);
                    }
                } else if !live.is_empty() {
                    // Release
                    let idx = rng.gen_range(live.len());
                    let oid = live[idx].oid;
                    g.release(oid);
                    live.remove(idx);
                }
            }

            // Compare minimum collateral for a probe on inst 4 against a fresh built-in gate and fresh oracle gate!
            let probe = perp(4, Side::Buy, 1, 100, 100);
            let got_builtin = min_collateral_for_probe(
                &mut g,
                AccountId(1),
                &ctx(1, 1, 4),
                &probe,
                &mut host,
                &fee_model,
                None,
                50_000,
            );
            let got_oracle = min_collateral_for_probe(
                &mut g,
                AccountId(1),
                &ctx(1, 1, 4),
                &probe,
                &mut host,
                &fee_model,
                Some(&oracle),
                50_000,
            );

            let (mut g_fresh, _) = AdmissionGate::new(cfg, tiers.clone()).unwrap();
            for (i, lo) in live.iter().enumerate() {
                let m = *marks.get(&lo.ord.instrument_id.0).unwrap();
                let mut o = lo.ord;
                o.qty_lots = lo.rem;
                o.mark_price_ticks = m;
                o.index_price_ticks = m;
                let fh = g_fresh
                    .reserve(
                        &ctx(1, 1, o.instrument_id.0),
                        &o,
                        &host,
                        &host,
                        &fee_model,
                        None,
                        None,
                        TimestampNs(1),
                    )
                    .unwrap();
                g_fresh.commit(fh, OrderId(10_000 + i as u64));
            }
            let expected = min_collateral_for_probe(
                &mut g_fresh,
                AccountId(1),
                &ctx(1, 1, 4),
                &probe,
                &mut host,
                &fee_model,
                None,
                50_000,
            );

            assert_eq!(
                got_builtin, expected,
                "seed={seed} fee_treatment={fee_treatment:?}: gate built-in probe diverged from fresh gate"
            );
            assert_eq!(
                got_oracle, expected,
                "seed={seed} fee_treatment={fee_treatment:?}: gate oracle probe diverged from fresh gate"
            );
        }
    }
}

#[test]
fn issue_67_spot_buy_checks_collateral_against_margin_requirement() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let oracle = LinearTableOracle {
        tiers: tiers.clone(),
    };

    // Exact scenario from #67 (N3-04):
    // collateral = cash = 100. Resting perp Buy 10 @ 100 at mark 100 uses IM 100.
    // Spot Buy 1 @ 100 (reservation 100): must be rejected (100 - 100 = 0 < 100) on BOTH built-in & oracle paths!
    for use_oracle in [false, true] {
        let ora: Option<&dyn MarginOracle> = if use_oracle { Some(&oracle) } else { None };
        let (mut g, cap) =
            AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
        let cap = cap.unwrap();
        let mut host = TestHost::with_collateral_and_cash(100, 100);

        let h_perp = g
            .reserve(
                &ctx(1, 1, 1),
                &perp(1, Side::Buy, 10, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                ora,
                None,
                TimestampNs(1),
            )
            .unwrap();
        g.commit(h_perp, OrderId(1));

        let spot_buy = spot(2, Side::Buy, 1, 100);
        assert_eq!(
            g.reserve(
                &ctx(1, 1, 2),
                &spot_buy,
                &host,
                &host,
                &ZeroFeeModel,
                ora,
                None,
                TimestampNs(2),
            )
            .unwrap_err(),
            RejectReason::InsufficientCollateral,
            "use_oracle={use_oracle}: spot buy must reject when collateral - res < margin req"
        );

        // With collateral = 200 and cash = 100, 200 - 100 = 100 >= 100 -> admitted!
        host.collateral.insert(AccountId(1), 200);
        let h_spot = g
            .reserve(
                &ctx(1, 1, 2),
                &spot_buy,
                &host,
                &host,
                &ZeroFeeModel,
                ora,
                None,
                TimestampNs(3),
            )
            .unwrap();
        g.commit(h_spot, OrderId(2));

        // Resizing the spot buy to qty 2 with collateral=200, cash=200 (200 - 200 = 0 < 100) rejects.
        host.cash.insert(AccountId(1), 200);
        assert_eq!(
            g.resize(
                &ctx(1, 1, 2),
                OrderId(2),
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 1,
                    limit_price_ticks: 100,
                    reduce_only: false,
                    trigger: false,
                },
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 2,
                    limit_price_ticks: 100,
                    reduce_only: false,
                    trigger: false,
                },
                &host,
                &host,
                &ZeroFeeModel,
                ora,
                None,
                TimestampNs(4),
            )
            .unwrap_err(),
            RejectReason::InsufficientCollateral
        );

        // Privileged spot buy bypasses collateral margin check (still checks cash).
        host.collateral.insert(AccountId(1), 100);
        let h_priv = g
            .evaluate_privileged(
                &cap,
                PrivilegedOrigin::AdminIntervention,
                &ctx(1, 1, 3),
                &spot(3, Side::Buy, 1, 50),
                &host,
                &ZeroFeeModel,
            )
            .unwrap();
        g.rollback(h_priv);
    }
}

#[test]
fn issue_68_strict_cash_buyback_reserves_cash_across_lifecycle_and_spot_buys() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let fee_model = ProportionalFeeModel {
        max_rate_bps: 100,
        flat_per_fill_quanta: 0,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    }; // 1% fee
    let cfg = AdmissionGateConfig {
        option_buyback_policy: OptionBuybackPolicy::StrictCash(StrictCashDefaultPolicy::DenyAlways),
        ..AdmissionGateConfig::default()
    };
    let (mut g, _) = AdmissionGate::new(cfg, tiers.clone()).unwrap();
    let mut host = TestHost::with_collateral_and_cash(10_000, 100);
    host.positions.insert(
        AccountId(1),
        vec![pos_entry(1, InstrumentKind::Option, -3, 100)],
    );

    // 1) Exact scenario from #68 (N3-05):
    // cash=100, short 3 options. One buyback of 2@100 -> InsufficientCash.
    assert_eq!(
        g.reserve(
            &ctx(1, 1, 1),
            &option_order(1, Side::Buy, 2, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap_err(),
        RejectReason::InsufficientCash
    );
    // Three separate buybacks of 1@100: ONLY first is admitted (reserves 100), 2nd & 3rd reject!
    let h1 = g
        .reserve(
            &ctx(1, 1, 1),
            &option_order(1, Side::Buy, 1, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap();
    assert_eq!(
        g.reserve(
            &ctx(1, 1, 1),
            &option_order(1, Side::Buy, 1, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(3),
        )
        .unwrap_err(),
        RejectReason::InsufficientCash
    );
    // Spot buy reserving 100 must ALSO be rejected while buyback hold is pending!
    assert_eq!(
        g.reserve(
            &ctx(1, 1, 2),
            &spot(2, Side::Buy, 1, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(4),
        )
        .unwrap_err(),
        RejectReason::InsufficientCash
    );
    // Rollback restores free cash so spot buy now succeeds, and then a buyback is rejected.
    g.rollback(h1);
    let hs = g
        .reserve(
            &ctx(1, 1, 2),
            &spot(2, Side::Buy, 1, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(5),
        )
        .unwrap();
    g.commit(hs, OrderId(10));
    assert_eq!(
        g.reserve(
            &ctx(1, 1, 1),
            &option_order(1, Side::Buy, 1, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(6),
        )
        .unwrap_err(),
        RejectReason::InsufficientCash
    );
    g.release(OrderId(10));

    // 2) Partial fill pro-rata recompute, resize, and release under both RestingFeesIncluded & Adr0014.
    for &ft in &[FeeTreatment::RestingFeesIncluded, FeeTreatment::Adr0014] {
        let cfg_ft = AdmissionGateConfig {
            fee_treatment: ft,
            option_buyback_policy: OptionBuybackPolicy::StrictCash(
                StrictCashDefaultPolicy::DenyAlways,
            ),
            ..AdmissionGateConfig::default()
        };
        let (mut gf, _) = AdmissionGate::new(cfg_ft, tiers.clone()).unwrap();
        let mut h_ft = TestHost::with_collateral_and_cash(10_000, 202);
        h_ft.positions.insert(
            AccountId(1),
            vec![pos_entry(1, InstrumentKind::Option, -5, 100)],
        );
        // 2 @ 100 + 1% fee (2) = 202 exact.
        let hb = gf
            .reserve(
                &ctx(1, 1, 1),
                &option_order(1, Side::Buy, 2, 100, 100),
                &h_ft,
                &h_ft,
                &fee_model,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();
        gf.commit(hb, OrderId(1));

        // 1 lot fills: remaining 1 @ 100 + fee 1 = 101 -> 101 cash becomes free!
        gf.on_fill(OrderId(1), 1, -100, 1);
        h_ft.cash.insert(AccountId(1), 101); // cash spent on fill = 101, remaining cash = 101; buyback reserves 101!
        assert_eq!(
            gf.reserve(
                &ctx(1, 1, 2),
                &spot(2, Side::Buy, 1, 1),
                &h_ft,
                &h_ft,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(2),
            )
            .unwrap_err(),
            RejectReason::InsufficientCash
        );

        // Increase cash to 202, resize remaining 1 @ 100 -> 2 @ 100 (needs 202, reuses its 101).
        h_ft.cash.insert(AccountId(1), 202);
        let h_res = gf
            .resize(
                &ctx(1, 1, 1),
                OrderId(1),
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 1,
                    limit_price_ticks: 100,
                    reduce_only: false,
                    trigger: false,
                },
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 2,
                    limit_price_ticks: 100,
                    reduce_only: false,
                    trigger: false,
                },
                &h_ft,
                &h_ft,
                &fee_model,
                None,
                None,
                TimestampNs(3),
            )
            .unwrap();
        // While resize is pending, total buyback reservation is 202 so spot 1 fails.
        assert_eq!(
            gf.reserve(
                &ctx(1, 1, 2),
                &spot(2, Side::Buy, 1, 1),
                &h_ft,
                &h_ft,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(4),
            )
            .unwrap_err(),
            RejectReason::InsufficientCash
        );
        gf.commit(h_res, OrderId(1));

        // Full fill -> remaining 0, buyback reservation drops to 0.
        gf.on_fill(OrderId(1), 2, -200, 2);
        let h_spot_after_fill = gf
            .reserve(
                &ctx(1, 1, 2),
                &spot(2, Side::Buy, 2, 101),
                &h_ft,
                &h_ft,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(5),
            )
            .unwrap();
        gf.rollback(h_spot_after_fill);
        gf.release(OrderId(1));
    }
}

#[test]
fn issue_69_resize_rejects_mismatched_scope_chain_without_leaking_open_orders() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let (mut g, _) = AdmissionGate::new(AdmissionGateConfig::default(), tiers).unwrap();
    for s in [1_u64, 2] {
        g.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Strategy(StrategyId(s)),
                ScopeLimits {
                    aggregates: ScopeAggregateThresholds {
                        max_open_orders: Some(1),
                        ..ScopeAggregateThresholds::default()
                    },
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
    }
    let host = TestHost::with_collateral_and_cash(10_000, 10_000);
    let c1 = ctx(1, 1, 1);
    let c2 = ctx(1, 2, 1);
    let c_venue2 = RiskContext {
        venue: VenueId(2),
        ..c1
    };
    let c_und2 = RiskContext {
        underlying: UnderlyingId(2),
        ..c1
    };

    let h = g
        .reserve(
            &c1,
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

    let old_shape = OrderShape {
        side: Side::Buy,
        qty_lots: 10,
        limit_price_ticks: 100,
        reduce_only: false,
        trigger: false,
    };
    let new_shape = OrderShape {
        side: Side::Buy,
        qty_lots: 10,
        limit_price_ticks: 101,
        reduce_only: false,
        trigger: false,
    };

    // Any difference in scope_chain (strategy, venue, underlying) must reject with InvalidState.
    for bad_ctx in [c2, c_venue2, c_und2] {
        assert_eq!(
            g.resize(
                &bad_ctx,
                OrderId(1),
                &old_shape,
                &new_shape,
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
    }

    // Releasing OrderId(1) leaves 0 open orders & 0 resting lots on Strategy(1).
    g.release(OrderId(1));
    assert_eq!(
        g.scope_orders()
            .open_orders(ScopeKey::Strategy(StrategyId(1))),
        0
    );
    assert_eq!(
        g.scope_orders()
            .resting_lots(ScopeKey::Strategy(StrategyId(1)), InstrumentId(1)),
        (0, 0)
    );
    let h_new = g
        .reserve(
            &c1,
            &perp(1, Side::Buy, 10, 100, 100),
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(3),
        )
        .unwrap();
    g.rollback(h_new);
}

#[test]
fn issue_70_foreign_gate_hold_recovery_and_rollback_token() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let (mut gate_a, _) =
        AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
    let (mut gate_b, _) = AdmissionGate::new(AdmissionGateConfig::default(), tiers).unwrap();
    assert_ne!(gate_a.gate_id(), gate_b.gate_id());

    let host = TestHost::with_collateral_and_cash(150, 150);
    let o = perp(1, Side::Buy, 10, 105, 100); // IM = 100, loss = 50 -> total 150

    // 1) try_commit_or_return returns foreign hold untouched so issuer can recover via try_rollback or commit!
    let hold_a = gate_a
        .reserve(
            &ctx(1, 1, 1),
            &o,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    let tok_a = hold_a.token();
    assert_eq!(hold_a.gate_id(), gate_a.gate_id());
    assert_eq!(gate_a.account_reserved(AccountId(1)), (50, 0));

    let (returned_opt, reason) = gate_b.try_commit_or_return(hold_a, OrderId(1)).unwrap_err();
    assert_eq!(reason, RejectReason::InvalidState);
    let recovered_hold: AdmissionHold = returned_opt.expect("foreign hold must be returned");

    // try_rollback on foreign gate_b also returns hold untouched.
    let (recovered_hold2, rb_reason) = gate_b.try_rollback(recovered_hold).unwrap_err();
    assert_eq!(rb_reason, RejectReason::InvalidState);

    // Rolling back on issuing gate_a succeeds and releases reservation!
    gate_a.try_rollback(recovered_hold2).unwrap();
    assert_eq!(gate_a.account_reserved(AccountId(1)), (0, 0));
    assert!(!gate_a.rollback_token(tok_a));

    // 2) Even if hold was dropped/lost via legacy `try_commit` on gate_b, `gate_a.rollback_token(tok)`
    //    recovers the stranded pending reservation on gate_a!
    let hold_a2 = gate_a
        .reserve(
            &ctx(1, 1, 1),
            &o,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap();
    let tok_a2 = hold_a2.token();
    assert_eq!(
        gate_b.try_commit(hold_a2, OrderId(1)).unwrap_err(),
        RejectReason::InvalidState
    );
    assert_eq!(gate_a.account_reserved(AccountId(1)), (50, 0));
    assert_eq!(
        gate_a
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
            .unwrap_err(),
        RejectReason::InsufficientCollateral
    );
    assert!(gate_a.rollback_token(tok_a2));
    assert_eq!(gate_a.account_reserved(AccountId(1)), (0, 0));
    let h_ok = gate_a
        .reserve(
            &ctx(1, 1, 1),
            &o,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(4),
        )
        .unwrap();
    gate_a.commit(h_ok, OrderId(1));

    // 3) Same-gate error (duplicate OrderId) on try_commit_or_return rolls back hold and returns (None, InvalidState).
    let host_rich = TestHost::with_collateral_and_cash(1_000, 1_000);
    let hold_dup = gate_a
        .reserve(
            &ctx(1, 1, 1),
            &perp(1, Side::Buy, 5, 100, 100),
            &host_rich,
            &host_rich,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(5),
        )
        .unwrap();
    let (none_opt, dup_reason) = gate_a
        .try_commit_or_return(hold_dup, OrderId(1))
        .unwrap_err();
    assert!(none_opt.is_none());
    assert_eq!(dup_reason, RejectReason::InvalidState);
    assert_eq!(gate_a.account_reserved(AccountId(1)), (50, 0));
    gate_a.release(OrderId(1));
    assert_eq!(gate_a.account_reserved(AccountId(1)), (0, 0));
}
