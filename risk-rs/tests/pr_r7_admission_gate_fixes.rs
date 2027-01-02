//! Regression tests for Round-7 `AdmissionGate` and `HierarchicalGate` fixes:
//! - #83 (N4-01): `AdmissionGate::on_fill` rebases all in-flight pending resize
//!   deltas (line lots, losses, cash legs, reserves, and `PendingScopeLedger` lots)
//!   against the live order's post-fill state.
//! - #84 (N4-02): `HierarchicalGate` assigns globally unique `config_epoch` values
//!   across `new`, `default`, `clone`, `Deserialize`, and rule mutations so stale
//!   cached/compiled rules never bypass a swapped or cross-instance hierarchy.
//! - #86 (N4-04): `AdmissionGate::clone_with_cap` mints a matching `PrivilegedCap`
//!   when authorized, while plain `Clone::clone` yields a gate without privileged access.

use std::collections::{BTreeMap, BTreeSet};

use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    FeeTreatment, FillSubsetSemantics, HierarchicalGate, InstrumentId, InstrumentKind,
    KillSwitchMode, LinearTierTable, NewOrderInput, OptionBuybackPolicy, OrderId, OrderShape,
    PositionEntry, PrivilegedOrigin, RejectReason, RiskContext, RiskError, RiskVerdict,
    ScopeExposureView, ScopeKey, ScopeLimits, ScopeOrderLedger, Side, StrategyId,
    StrictCashDefaultPolicy, TimestampNs, UnderlyingId, VenueId, ZeroFeeModel,
};

#[derive(Default, Clone)]
struct TestHost {
    cash: BTreeMap<AccountId, i128>,
    collateral: BTreeMap<AccountId, i128>,
    base: BTreeMap<(AccountId, u64), i128>,
    positions: BTreeMap<AccountId, Vec<PositionEntry>>,
}

impl TestHost {
    fn set_collateral(&mut self, account: AccountId, col: i128) {
        self.collateral.insert(account, col);
        self.cash.insert(account, col);
    }

    fn add_position(
        &mut self,
        account: AccountId,
        inst: InstrumentId,
        delta_lots: i64,
        mark: u128,
    ) {
        let entries = self.positions.entry(account).or_default();
        if let Some(pos) = entries.iter_mut().find(|p| p.instrument_id == inst) {
            pos.position_lots += delta_lots;
            pos.mark_price_ticks = mark;
            pos.index_price_ticks = mark;
            if pos.position_lots == 0 {
                entries.retain(|p| p.instrument_id != inst);
            }
        } else if delta_lots != 0 {
            entries.push(PositionEntry {
                instrument_id: inst,
                kind: InstrumentKind::LinearFutureOrPerp,
                position_lots: delta_lots,
                mark_price_ticks: mark,
                index_price_ticks: mark,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                tick_size: 1,
                basis_quanta: 0,
            });
        }
    }

    fn set_positions_marks(&mut self, inst: InstrumentId, mark: u128) {
        for entries in self.positions.values_mut() {
            for pos in entries.iter_mut() {
                if pos.instrument_id == inst {
                    pos.mark_price_ticks = mark;
                    pos.index_price_ticks = mark;
                }
            }
        }
    }
}

impl AccountExposureView for TestHost {
    fn cash_quanta(&self, account: AccountId) -> Result<i128, RiskError> {
        Ok(*self.cash.get(&account).unwrap_or(&0))
    }

    fn collateral_quanta(&self, account: AccountId) -> Result<i128, RiskError> {
        Ok(*self.collateral.get(&account).unwrap_or(&0))
    }

    fn base_quanta(&self, account: AccountId, asset_id: u64) -> Result<i128, RiskError> {
        Ok(*self.base.get(&(account, asset_id)).unwrap_or(&0))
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
        match scope {
            ScopeKey::Account(a) => self.position_lots(a, inst),
            _ => Ok(0),
        }
    }

    fn scope_gross_notional(&self, _: ScopeKey) -> Result<i128, RiskError> {
        Ok(0)
    }

    fn scope_net_notional(&self, _: ScopeKey) -> Result<i128, RiskError> {
        Ok(0)
    }

    fn scope_equity_quanta(&self, _: ScopeKey) -> Result<Option<i128>, RiskError> {
        Ok(Some(10_000_000))
    }
}

fn ctx(account: u64, inst: u64) -> RiskContext {
    RiskContext {
        venue: VenueId(1),
        account: AccountId(account),
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument: InstrumentId(inst),
    }
}

fn perp_order(inst: u64, side: Side, qty: u64, limit: u128, mark: u128) -> NewOrderInput {
    NewOrderInput {
        instrument_id: InstrumentId(inst),
        kind: InstrumentKind::LinearFutureOrPerp,
        side,
        qty_lots: qty,
        limit_price_ticks: limit,
        mark_price_ticks: mark,
        index_price_ticks: mark,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
        is_cancel: false,
        reduce_only: false,
        trigger: false,
    }
}

fn probe_min_collateral(
    gate: &mut AdmissionGate,
    host: &TestHost,
    account: AccountId,
    probe_inst: InstrumentId,
    probe_mark: u128,
) -> Option<i128> {
    let mut probe_host = host.clone();
    let probe_ctx = ctx(account.0, probe_inst.0);
    let probe_ord = perp_order(probe_inst.0, Side::Buy, 1, probe_mark, probe_mark);

    let mut lo = 0_i128;
    let mut hi = 200_000_i128;
    probe_host.set_collateral(account, hi);
    if gate
        .reserve(
            &probe_ctx,
            &probe_ord,
            &probe_host,
            &probe_host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1_000_000),
        )
        .map(|h| gate.rollback(h))
        .is_err()
    {
        return None;
    }

    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        probe_host.set_collateral(account, mid);
        match gate.reserve(
            &probe_ctx,
            &probe_ord,
            &probe_host,
            &probe_host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1_000_000),
        ) {
            Ok(h) => {
                gate.rollback(h);
                hi = mid;
            }
            Err(RejectReason::InsufficientCollateral) => lo = mid + 1,
            Err(_) => return None,
        }
    }
    Some(lo)
}

#[test]
fn issue83_c3_exact_reproducer_fill_while_resize_in_flight() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let (mut gate, _) = AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
    let mut host = TestHost::default();
    let acct = AccountId(1);
    host.set_collateral(acct, 200);

    let c1 = ctx(1, 1);
    let o1 = perp_order(1, Side::Buy, 10, 100, 100);
    let h1 = gate
        .reserve(
            &c1,
            &o1,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    gate.commit(h1, OrderId(1));

    let old_shape = OrderShape {
        side: Side::Buy,
        qty_lots: 10,
        limit_price_ticks: 100,
        reduce_only: false,
        trigger: false,
    };
    let new_shape = OrderShape {
        side: Side::Buy,
        qty_lots: 20,
        limit_price_ticks: 100,
        reduce_only: false,
        trigger: false,
    };
    let h_resize = gate
        .resize(
            &c1,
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
        .unwrap();

    // Fill 6 lots while the resize hold is still in flight.
    host.add_position(acct, InstrumentId(1), 6, 100);
    gate.on_fill(OrderId(1), 6, 0, 0);

    // Position 6 + remaining 4 + rebased resize delta 16 = 26 lots (IM 260) + 1-lot probe (10) = 270.
    assert_eq!(
        probe_min_collateral(&mut gate, &host, acct, InstrumentId(99), 100),
        Some(270)
    );

    // Committing the resize keeps the exact same requirement (270).
    gate.try_commit(h_resize, OrderId(1)).unwrap();
    assert_eq!(
        probe_min_collateral(&mut gate, &host, acct, InstrumentId(99), 100),
        Some(270)
    );

    // Sequential control: fill 6 first, then resize 4 -> 20 with collateral 200 must reject.
    let (mut seq_gate, _) =
        AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
    let mut seq_host = TestHost::default();
    seq_host.set_collateral(acct, 200);
    let sh1 = seq_gate
        .reserve(
            &c1,
            &o1,
            &seq_host,
            &seq_host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    seq_gate.commit(sh1, OrderId(1));
    seq_host.add_position(acct, InstrumentId(1), 6, 100);
    seq_gate.on_fill(OrderId(1), 6, 0, 0);
    let err = seq_gate
        .resize(
            &c1,
            OrderId(1),
            &OrderShape {
                side: Side::Buy,
                qty_lots: 4,
                limit_price_ticks: 100,
                reduce_only: false,
                trigger: false,
            },
            &new_shape,
            &seq_host,
            &seq_host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2),
        )
        .unwrap_err();
    assert_eq!(err, RejectReason::InsufficientCollateral);
}

#[test]
fn issue83_seed273_all_orders_filled_spot_buyback_and_scope_ledger_rebase() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();

    // 1) Exact seed 273: shrinking resize (15 -> 8) followed by 14-lot fill.
    {
        let (mut gate, _) =
            AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
        let mut host = TestHost::default();
        let acct = AccountId(2);
        host.set_collateral(acct, 1_000);
        let c1 = ctx(2, 1);
        let o1 = perp_order(1, Side::Buy, 15, 115, 100);
        let h1 = gate
            .reserve(
                &c1,
                &o1,
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();
        gate.commit(h1, OrderId(1));

        let h_res = gate
            .resize(
                &c1,
                OrderId(1),
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 15,
                    limit_price_ticks: 115,
                    reduce_only: false,
                    trigger: false,
                },
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 8,
                    limit_price_ticks: 102,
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

        host.add_position(acct, InstrumentId(1), 14, 100);
        gate.on_fill(OrderId(1), 14, 0, 0);

        // Fresh gate holding the same book: pos 14, live Buy 1@115, resize Buy 8@102.
        let (mut fresh, _) =
            AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
        let fh = fresh
            .reserve(
                &c1,
                &perp_order(1, Side::Buy, 1, 115, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();
        fresh.commit(fh, OrderId(1));
        let fh_res = fresh
            .resize(
                &c1,
                OrderId(1),
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 1,
                    limit_price_ticks: 115,
                    reduce_only: false,
                    trigger: false,
                },
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 8,
                    limit_price_ticks: 102,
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

        assert_eq!(
            probe_min_collateral(&mut gate, &host, acct, InstrumentId(3), 100),
            Some(246)
        );
        assert_eq!(
            probe_min_collateral(&mut fresh, &host, acct, InstrumentId(3), 100),
            Some(246)
        );
        gate.commit(h_res, OrderId(1));
        fresh.commit(fh_res, OrderId(1));
        assert_eq!(
            probe_min_collateral(&mut gate, &host, acct, InstrumentId(3), 100),
            Some(246)
        );
        assert_eq!(
            probe_min_collateral(&mut fresh, &host, acct, InstrumentId(3), 100),
            Some(246)
        );
    }

    // 2) AllOrdersFilled mode: resize + partial fill while in flight matches fresh gate.
    {
        let cfg = AdmissionGateConfig {
            fill_subset_semantics: FillSubsetSemantics::AllOrdersFilled,
            fee_treatment: FeeTreatment::Adr0014,
            ..AdmissionGateConfig::default()
        };
        let (mut gate, _) = AdmissionGate::new(cfg, tiers.clone()).unwrap();
        let (mut fresh, _) = AdmissionGate::new(cfg, tiers.clone()).unwrap();
        let mut host = TestHost::default();
        let acct = AccountId(1);
        host.set_collateral(acct, 5_000);
        let c1 = ctx(1, 1);

        let o1 = perp_order(1, Side::Buy, 10, 100, 100);
        let h1 = gate
            .reserve(
                &c1,
                &o1,
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();
        gate.commit(h1, OrderId(1));
        let h_res = gate
            .resize(
                &c1,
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
                    qty_lots: 8,
                    limit_price_ticks: 120,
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
        host.add_position(acct, InstrumentId(1), 6, 100);
        gate.on_fill(OrderId(1), 6, 0, 0);

        let fh1 = fresh
            .reserve(
                &c1,
                &perp_order(1, Side::Buy, 4, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();
        fresh.commit(fh1, OrderId(1));
        let fh_res = fresh
            .resize(
                &c1,
                OrderId(1),
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 4,
                    limit_price_ticks: 100,
                    reduce_only: false,
                    trigger: false,
                },
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 8,
                    limit_price_ticks: 120,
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

        assert_eq!(
            probe_min_collateral(&mut gate, &host, acct, InstrumentId(2), 100),
            probe_min_collateral(&mut fresh, &host, acct, InstrumentId(2), 100),
        );
        gate.commit(h_res, OrderId(1));
        fresh.commit(fh_res, OrderId(1));
        assert_eq!(
            probe_min_collateral(&mut gate, &host, acct, InstrumentId(2), 100),
            probe_min_collateral(&mut fresh, &host, acct, InstrumentId(2), 100),
        );
    }

    // 3) Spot Buy (delta_spot_res_cash / delta_reserved_cash) & Spot Sell (delta_reserved_base).
    {
        let (mut gate, _) =
            AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
        let mut host = TestHost::default();
        let acct = AccountId(1);
        host.set_collateral(acct, 1_500);
        host.base.insert((acct, 20), 15);
        let c_buy = ctx(1, 10);
        let o_buy = NewOrderInput {
            instrument_id: InstrumentId(10),
            kind: InstrumentKind::Spot,
            side: Side::Buy,
            qty_lots: 10,
            limit_price_ticks: 100,
            mark_price_ticks: 100,
            index_price_ticks: 100,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
            is_cancel: false,
            reduce_only: false,
            trigger: false,
        };
        let hb = gate
            .reserve(
                &c_buy,
                &o_buy,
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();
        gate.commit(hb, OrderId(10));
        let hb_res = gate
            .resize(
                &c_buy,
                OrderId(10),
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
                TimestampNs(2),
            )
            .unwrap();
        // Fill 6 lots -> remaining 4 (spot res 400), resize delta must rebase to 800 (total 1200).
        // Free cash = 1500 - 1200 = 300. Trying to reserve another Spot Buy of 400 must fail InsufficientCash!
        *host.cash.get_mut(&acct).unwrap() -= 600;
        *host.collateral.get_mut(&acct).unwrap() -= 600;
        // Wait: host spent 600 cash on the fill (cash=900). Remaining 400 + delta 800 = 1200 > 900.
        // Instead keep cash=1500 to test exact boundary: remaining 400 + delta 800 = 1200 -> 300 free.
        *host.cash.get_mut(&acct).unwrap() = 1_500;
        *host.collateral.get_mut(&acct).unwrap() = 1_500;
        gate.on_fill(OrderId(10), 6, 0, 0);

        let o_extra = NewOrderInput {
            qty_lots: 4,
            ..o_buy
        };
        assert_eq!(
            gate.reserve(
                &c_buy,
                &o_extra,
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
        let o_fits = NewOrderInput {
            qty_lots: 3,
            ..o_buy
        };
        let hf = gate
            .reserve(
                &c_buy,
                &o_fits,
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(3),
            )
            .unwrap();
        gate.rollback(hf);
        gate.commit(hb_res, OrderId(10));
        gate.release(OrderId(10));

        // Spot Sell base reservation rebase:
        let c_sell = ctx(1, 20);
        let o_sell = NewOrderInput {
            instrument_id: InstrumentId(20),
            kind: InstrumentKind::Spot,
            side: Side::Sell,
            qty_lots: 10,
            limit_price_ticks: 100,
            mark_price_ticks: 100,
            index_price_ticks: 100,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
            is_cancel: false,
            reduce_only: false,
            trigger: false,
        };
        let hs = gate
            .reserve(
                &c_sell,
                &o_sell,
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(4),
            )
            .unwrap();
        gate.commit(hs, OrderId(20));
        let hs_res = gate
            .resize(
                &c_sell,
                OrderId(20),
                &OrderShape {
                    side: Side::Sell,
                    qty_lots: 10,
                    limit_price_ticks: 100,
                    reduce_only: false,
                    trigger: false,
                },
                &OrderShape {
                    side: Side::Sell,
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
                TimestampNs(5),
            )
            .unwrap();
        gate.on_fill(OrderId(20), 6, 0, 0);
        // Base = 15; remaining 4 + rebased delta 8 = 12 reserved -> 3 free (4 fails, 3 succeeds).
        assert_eq!(
            gate.reserve(
                &c_sell,
                &NewOrderInput {
                    qty_lots: 4,
                    ..o_sell
                },
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(6),
            )
            .unwrap_err(),
            RejectReason::InsufficientCollateral
        );
        let hs_ok = gate
            .reserve(
                &c_sell,
                &NewOrderInput {
                    qty_lots: 3,
                    ..o_sell
                },
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(6),
            )
            .unwrap();
        gate.rollback(hs_ok);
        gate.commit(hs_res, OrderId(20));
        gate.release(OrderId(20));
    }

    // 4) StrictCash buyback resize + fill while in flight.
    {
        let cfg = AdmissionGateConfig {
            option_buyback_policy: OptionBuybackPolicy::StrictCash(
                StrictCashDefaultPolicy::DenyAlways,
            ),
            ..AdmissionGateConfig::default()
        };
        let (mut gate, _) = AdmissionGate::new(cfg, tiers.clone()).unwrap();
        gate.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Account(AccountId(1)),
                ScopeLimits {
                    aggregates: risk_rs::ScopeAggregateThresholds {
                        max_position_abs: Some(30),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )
            .unwrap();
        let mut host = TestHost::default();
        host.set_collateral(AccountId(1), 200);
        host.positions.insert(
            AccountId(1),
            vec![PositionEntry {
                instrument_id: InstrumentId(30),
                kind: InstrumentKind::Option,
                position_lots: -27,
                mark_price_ticks: 10,
                index_price_ticks: 10,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                tick_size: 1,
                basis_quanta: 0,
            }],
        );
        let c_opt = ctx(1, 30);
        let o_opt = NewOrderInput {
            instrument_id: InstrumentId(30),
            kind: InstrumentKind::Option,
            side: Side::Buy,
            qty_lots: 10,
            limit_price_ticks: 10,
            mark_price_ticks: 10,
            index_price_ticks: 10,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
            is_cancel: false,
            reduce_only: false,
            trigger: false,
        };
        let ho = gate
            .reserve(
                &c_opt,
                &o_opt,
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();
        gate.commit(ho, OrderId(30));

        // Resize 10 -> 12 (worst-case buyback cash = 120 <= 200).
        let ho_res = gate
            .resize(
                &c_opt,
                OrderId(30),
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 10,
                    limit_price_ticks: 10,
                    reduce_only: false,
                    trigger: false,
                },
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 12,
                    limit_price_ticks: 10,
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
        // Also place a second pending order so PendingScopeLedger is flushed and active!
        let c_other = ctx(1, 31);
        let h_other = gate
            .reserve(
                &c_other,
                &perp_order(31, Side::Buy, 1, 10, 10),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(3),
            )
            .unwrap();

        // Fill 6 lots of option order while resize is in flight (host pos -> -21; remaining 4 ->
        // rebased delta 8; buyback cash: remaining 40 + rebased delta 80 = 120).
        host.positions.get_mut(&AccountId(1)).unwrap()[0].position_lots = -21;
        gate.on_fill(OrderId(30), 6, 0, 0);
        // Free cash = 200 - 120 = 80; reducing Buy 9 (90 > 80) fails InsufficientCash,
        // while reducing Buy 8 (80 <= 80) succeeds!
        let err = gate
            .reserve(
                &c_opt,
                &NewOrderInput {
                    qty_lots: 9,
                    ..o_opt
                },
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(4),
            )
            .unwrap_err();
        assert_eq!(err, RejectReason::InsufficientCash);
        let ho_fits = gate
            .reserve(
                &c_opt,
                &NewOrderInput {
                    qty_lots: 8,
                    ..o_opt
                },
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(4),
            )
            .unwrap();
        gate.rollback(ho_fits);

        gate.rollback(h_other);
        gate.commit(ho_res, OrderId(30));
        gate.release(OrderId(30));
    }

    // 5) PendingScopeLedger `adjust_inst_lots` with shrinking resize + fill while in flight.
    {
        let (mut gate, _) = AdmissionGate::new(AdmissionGateConfig::default(), tiers).unwrap();
        gate.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Account(AccountId(1)),
                ScopeLimits {
                    aggregates: risk_rs::ScopeAggregateThresholds {
                        max_position_abs: Some(15),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )
            .unwrap();
        let mut host = TestHost::default();
        host.set_collateral(AccountId(1), 10_000);
        let c1 = ctx(1, 40);
        let h1 = gate
            .reserve(
                &c1,
                &perp_order(40, Side::Buy, 10, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();
        gate.commit(h1, OrderId(40));

        // Shrinking resize 10 -> 8 (initial delta_buys = 0).
        let h_res = gate
            .resize(
                &c1,
                OrderId(40),
                &OrderShape {
                    side: Side::Buy,
                    qty_lots: 10,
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
                TimestampNs(2),
            )
            .unwrap();
        // Add second pending order so `PendingScopeLedger` is flushed.
        let h_other = gate
            .reserve(
                &ctx(1, 41),
                &perp_order(41, Side::Buy, 1, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(3),
            )
            .unwrap();

        // Fill 6 lots while resize is in flight -> pos 6, rem 4, rebased delta_buys = 4 (total 14 <= 15).
        host.add_position(AccountId(1), InstrumentId(40), 6, 100);
        gate.on_fill(OrderId(40), 6, 0, 0);

        // Candidate Buy 2 on inst 40 -> 6 + 4 + 4 + 2 = 16 > 15 -> PositionLimitExceeded!
        assert_eq!(
            gate.reserve(
                &c1,
                &perp_order(40, Side::Buy, 2, 100, 100),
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
        // Candidate Buy 1 -> 15 <= 15 -> Approved!
        let h_ok = gate
            .reserve(
                &c1,
                &perp_order(40, Side::Buy, 1, 100, 100),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(4),
            )
            .unwrap();
        gate.rollback(h_ok);
        gate.rollback(h_other);
        gate.commit(h_res, OrderId(40));
        gate.release(OrderId(40));
    }
}

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn range(&mut self, lo: u64, hi_inclusive: u64) -> u64 {
        lo + (self.next_u64() % (hi_inclusive - lo + 1))
    }
}

#[derive(Clone, Copy)]
struct ModelOrder {
    id: u64,
    account: u64,
    inst: u64,
    side: Side,
    rem_lots: u64,
    limit: u128,
}

#[derive(Clone, Copy)]
struct ModelResize {
    order_id: u64,
    new_side: Side,
    new_qty: u64,
    new_limit: u128,
}

fn build_fresh_gate_with_book(
    cfg: AdmissionGateConfig,
    tiers: LinearTierTable,
    host: &TestHost,
    marks: &[u128; 3],
    live: &[ModelOrder],
    resizes: &[(ModelResize, risk_rs::AdmissionHold)],
) -> AdmissionGate {
    let (mut fresh, _) = AdmissionGate::new(cfg, tiers.clone()).unwrap();
    let mut fresh_host = host.clone();
    for acct in 1..=3 {
        fresh_host.set_collateral(AccountId(acct), 100_000_000);
    }
    for (idx, &m) in marks.iter().enumerate() {
        fresh.update_mark(InstrumentId((idx + 1) as u64), m, m);
    }

    let mut resize_by_oid: BTreeMap<u64, ModelResize> = BTreeMap::new();
    for (mr, _) in resizes {
        resize_by_oid.insert(mr.order_id, *mr);
    }

    let mut held_resizes = Vec::new();
    for ord in live {
        let m = marks[(ord.inst - 1) as usize];
        let c = ctx(ord.account, ord.inst);
        if ord.rem_lots == 0 {
            // Live order completely filled while its resize is in flight: equivalent
            // to a pending new order of the resize's target shape on a fresh gate.
            if let Some(mr) = resize_by_oid.get(&ord.id) {
                let pending_ord = perp_order(ord.inst, mr.new_side, mr.new_qty, mr.new_limit, m);
                let h = fresh
                    .reserve(
                        &c,
                        &pending_ord,
                        &fresh_host,
                        &fresh_host,
                        &ZeroFeeModel,
                        None,
                        None,
                        TimestampNs(10),
                    )
                    .unwrap();
                held_resizes.push(h);
            }
            continue;
        }
        let input = perp_order(ord.inst, ord.side, ord.rem_lots, ord.limit, m);
        let h = fresh
            .reserve(
                &c,
                &input,
                &fresh_host,
                &fresh_host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(10),
            )
            .unwrap();
        fresh.commit(h, OrderId(ord.id));
        if let Some(mr) = resize_by_oid.get(&ord.id) {
            let hr = fresh
                .resize(
                    &c,
                    OrderId(ord.id),
                    &OrderShape {
                        side: ord.side,
                        qty_lots: ord.rem_lots,
                        limit_price_ticks: ord.limit,
                        reduce_only: false,
                        trigger: false,
                    },
                    &OrderShape {
                        side: mr.new_side,
                        qty_lots: mr.new_qty,
                        limit_price_ticks: mr.new_limit,
                        reduce_only: false,
                        trigger: false,
                    },
                    &fresh_host,
                    &fresh_host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(11),
                )
                .unwrap();
            held_resizes.push(hr);
        }
    }
    // Keep held_resizes alive in `fresh` while probing via `core::mem::forget`
    // (fresh gate is dropped at end of probe).
    for h in held_resizes {
        core::mem::forget(h);
    }
    fresh
}

#[test]
fn issue83_fuzz_300_seeds_fill_or_release_while_resize_in_flight() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    for (semantics, fee_treatment) in [
        (
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
        ),
        (FillSubsetSemantics::AllOrdersFilled, FeeTreatment::Adr0014),
    ] {
        let cfg = AdmissionGateConfig {
            fill_subset_semantics: semantics,
            fee_treatment,
            ..AdmissionGateConfig::default()
        };
        let mut divergences = 0_usize;

        for seed in 1..=300_u64 {
            let mut rng = SplitMix64(seed ^ 0xA5A5_5A5A_1234_5678);
            let (mut gate, _) = AdmissionGate::new(cfg, tiers.clone()).unwrap();
            let mut host = TestHost::default();
            for acct in 1..=3 {
                host.set_collateral(AccountId(acct), 100_000_000);
            }
            let mut marks = [100_u128, 100_u128, 100_u128];
            let mut live: Vec<ModelOrder> = Vec::new();
            let mut resizes: Vec<(ModelResize, risk_rs::AdmissionHold)> = Vec::new();
            let mut next_oid = 1_u64;

            for step in 0..32_u64 {
                let op = rng.range(0, 5);
                match op {
                    // 0: reserve + commit new order
                    0 => {
                        let acct = rng.range(1, 3);
                        let inst = rng.range(1, 3);
                        let side = if rng.range(0, 1) == 0 {
                            Side::Buy
                        } else {
                            Side::Sell
                        };
                        let qty = rng.range(1, 20);
                        let m = marks[(inst - 1) as usize];
                        let limit = (m as i64 + rng.range(0, 40) as i64 - 20).max(1) as u128;
                        let ord = perp_order(inst, side, qty, limit, m);
                        if let Ok(h) = gate.reserve(
                            &ctx(acct, inst),
                            &ord,
                            &host,
                            &host,
                            &ZeroFeeModel,
                            None,
                            None,
                            TimestampNs(step + 1),
                        ) {
                            let oid = next_oid;
                            next_oid += 1;
                            gate.commit(h, OrderId(oid));
                            live.push(ModelOrder {
                                id: oid,
                                account: acct,
                                inst,
                                side,
                                rem_lots: qty,
                                limit,
                            });
                        }
                    }
                    // 1: start in-flight resize on a live order without one
                    1 => {
                        let has_resize: BTreeSet<u64> =
                            resizes.iter().map(|(r, _)| r.order_id).collect();
                        let candidates: Vec<usize> = live
                            .iter()
                            .enumerate()
                            .filter(|(_, o)| o.rem_lots > 0 && !has_resize.contains(&o.id))
                            .map(|(i, _)| i)
                            .collect();
                        if !candidates.is_empty() {
                            let idx =
                                candidates[rng.range(0, (candidates.len() - 1) as u64) as usize];
                            let ord = live[idx];
                            let m = marks[(ord.inst - 1) as usize];
                            let new_side = if rng.range(0, 3) == 0 {
                                match ord.side {
                                    Side::Buy => Side::Sell,
                                    Side::Sell => Side::Buy,
                                }
                            } else {
                                ord.side
                            };
                            let new_qty = rng.range(1, 20);
                            let new_limit =
                                (m as i64 + rng.range(0, 40) as i64 - 20).max(1) as u128;
                            if let Ok(hr) = gate.resize(
                                &ctx(ord.account, ord.inst),
                                OrderId(ord.id),
                                &OrderShape {
                                    side: ord.side,
                                    qty_lots: ord.rem_lots,
                                    limit_price_ticks: ord.limit,
                                    reduce_only: false,
                                    trigger: false,
                                },
                                &OrderShape {
                                    side: new_side,
                                    qty_lots: new_qty,
                                    limit_price_ticks: new_limit,
                                    reduce_only: false,
                                    trigger: false,
                                },
                                &host,
                                &host,
                                &ZeroFeeModel,
                                None,
                                None,
                                TimestampNs(step + 1),
                            ) {
                                resizes.push((
                                    ModelResize {
                                        order_id: ord.id,
                                        new_side,
                                        new_qty,
                                        new_limit,
                                    },
                                    hr,
                                ));
                            }
                        }
                    }
                    // 2: partial or full fill (explicitly targeting orders with resize in flight too!)
                    2 => {
                        let fillable: Vec<usize> = live
                            .iter()
                            .enumerate()
                            .filter(|(_, o)| o.rem_lots > 0)
                            .map(|(i, _)| i)
                            .collect();
                        if !fillable.is_empty() {
                            let idx = fillable[rng.range(0, (fillable.len() - 1) as u64) as usize];
                            let ord = &mut live[idx];
                            let fill_qty = rng.range(1, ord.rem_lots);
                            let m = marks[(ord.inst - 1) as usize];
                            let pos_delta = match ord.side {
                                Side::Buy => fill_qty as i64,
                                Side::Sell => -(fill_qty as i64),
                            };
                            host.add_position(
                                AccountId(ord.account),
                                InstrumentId(ord.inst),
                                pos_delta,
                                m,
                            );
                            gate.on_fill(OrderId(ord.id), fill_qty, 0, 0);
                            ord.rem_lots -= fill_qty;
                        }
                    }
                    // 3: settle an in-flight resize (commit or rollback)
                    3 => {
                        if !resizes.is_empty() {
                            let ridx = rng.range(0, (resizes.len() - 1) as u64) as usize;
                            let (mr, hr) = resizes.swap_remove(ridx);
                            if rng.range(0, 1) == 0 {
                                if gate.try_commit(hr, OrderId(mr.order_id)).is_ok()
                                    && let Some(o) = live.iter_mut().find(|o| o.id == mr.order_id)
                                {
                                    o.side = mr.new_side;
                                    o.rem_lots = mr.new_qty;
                                    o.limit = mr.new_limit;
                                }
                            } else {
                                gate.rollback(hr);
                            }
                        }
                    }
                    // 4: release a live order (and if an orphaned resize exists, roll it back)
                    4 => {
                        if !live.is_empty() {
                            let idx = rng.range(0, (live.len() - 1) as u64) as usize;
                            let ord = live.swap_remove(idx);
                            gate.release(OrderId(ord.id));
                            if let Some(ridx) =
                                resizes.iter().position(|(mr, _)| mr.order_id == ord.id)
                            {
                                let (_, hr) = resizes.swap_remove(ridx);
                                gate.rollback(hr);
                            }
                        }
                    }
                    // 5: move mark price on an instrument
                    _ => {
                        let inst = rng.range(1, 3);
                        let new_mark = u128::from(rng.range(70, 130));
                        marks[(inst - 1) as usize] = new_mark;
                        host.set_positions_marks(InstrumentId(inst), new_mark);
                        gate.update_mark(InstrumentId(inst), new_mark, new_mark);
                    }
                }
            }

            // Compare every account against a fresh gate holding the exact same book.
            let mut fresh =
                build_fresh_gate_with_book(cfg, tiers.clone(), &host, &marks, &live, &resizes);
            for acct in 1..=3 {
                let got =
                    probe_min_collateral(&mut gate, &host, AccountId(acct), InstrumentId(99), 100);
                let expected =
                    probe_min_collateral(&mut fresh, &host, AccountId(acct), InstrumentId(99), 100);
                if got != expected {
                    divergences += 1;
                    break;
                }
            }

            // Clean up remaining holds/orders on `gate` to ensure zero leaks.
            for (_, hr) in resizes.drain(..) {
                gate.rollback(hr);
            }
            for ord in live.drain(..) {
                gate.release(OrderId(ord.id));
            }
        }

        assert_eq!(
            divergences, 0,
            "divergences under {semantics:?}: {divergences}/300"
        );
    }
}

#[test]
fn issue84_hierarchy_swap_same_mutation_count_enforces_halted() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let (mut gate, _) = AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
    gate.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Global,
            ScopeLimits {
                max_order_qty: Some(100),
                ..ScopeLimits::default()
            },
        )
        .unwrap();

    let mut host = TestHost::default();
    host.set_collateral(AccountId(1), 100_000);
    host.set_collateral(AccountId(2), 100_000);

    // Warm rule cache for Account 1.
    let c1 = ctx(1, 1);
    let o1 = perp_order(1, Side::Buy, 50, 100, 100);
    let h1 = gate
        .reserve(
            &c1,
            &o1,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    gate.rollback(h1);

    // Config reload: construct a fresh hierarchy with the same number of set_scope_limits calls (1).
    let mut h2 = HierarchicalGate::new();
    h2.set_scope_limits(
        ScopeKey::Global,
        ScopeLimits {
            kill_switch: KillSwitchMode::Halted,
            max_order_qty: Some(10),
            ..ScopeLimits::default()
        },
    )
    .unwrap();
    assert_ne!(gate.hierarchy().config_epoch(), h2.config_epoch());

    *gate.hierarchy_mut() = h2;

    // Both cached Account 1 and uncached Account 2 must immediately observe KillSwitchHalted.
    assert_eq!(
        gate.reserve(
            &c1,
            &o1,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2)
        )
        .unwrap_err(),
        RejectReason::KillSwitchHalted
    );
    let c2 = ctx(2, 1);
    assert_eq!(
        gate.reserve(
            &c2,
            &o1,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2)
        )
        .unwrap_err(),
        RejectReason::KillSwitchHalted
    );
}

#[test]
fn issue84_global_unique_epochs_new_default_clone_and_cross_instance_evaluate_compiled() {
    let mut hg1 = HierarchicalGate::new();
    let hg_def = HierarchicalGate::default();
    assert_ne!(hg_def.config_epoch(), 0);
    assert_ne!(hg1.config_epoch(), hg_def.config_epoch());

    hg1.set_scope_limits(
        ScopeKey::Global,
        ScopeLimits {
            max_order_qty: Some(100),
            ..ScopeLimits::default()
        },
    )
    .unwrap();

    let mut hg_clone = hg1.clone();
    assert_eq!(hg_clone, hg1);
    assert_ne!(hg_clone.config_epoch(), hg1.config_epoch());

    let mut hg2 = HierarchicalGate::new();
    hg2.set_scope_limits(
        ScopeKey::Global,
        ScopeLimits {
            kill_switch: KillSwitchMode::Halted,
            max_order_qty: Some(10),
            ..ScopeLimits::default()
        },
    )
    .unwrap();
    assert_ne!(hg1.config_epoch(), hg2.config_epoch());

    let c = ctx(1, 1);
    let rule1 = hg1.compile_rule(&c);
    let host = TestHost::default();
    let ledger = ScopeOrderLedger::new();
    let ord = perp_order(1, Side::Buy, 50, 100, 100);

    // Cross-instance compiled rule from hg1 must be refreshed on hg2 (not falsely accepted!).
    assert_eq!(
        hg2.evaluate_compiled(
            &rule1,
            &c,
            &ord,
            0,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(1),
            false
        ),
        RiskVerdict::Rejected(RejectReason::KillSwitchHalted)
    );
    assert_eq!(
        hg2.evaluate_compiled_with_replaced(
            &c,
            &rule1,
            &ord,
            0,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(1),
            None
        ),
        RiskVerdict::Rejected(RejectReason::KillSwitchHalted)
    );

    // Mutating hg_clone gives yet another distinct global epoch.
    let clone_epoch_before = hg_clone.config_epoch();
    hg_clone
        .set_scope_limits(
            ScopeKey::Global,
            ScopeLimits {
                kill_switch: KillSwitchMode::ReduceOnly,
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    assert_ne!(hg_clone.config_epoch(), clone_epoch_before);
    assert_eq!(
        hg_clone.evaluate_compiled(
            &rule1,
            &c,
            &ord,
            0,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(1),
            false
        ),
        RiskVerdict::Rejected(RejectReason::ReduceOnlyRequired)
    );
}

#[cfg(feature = "serde")]
#[test]
fn issue84_serde_deserialize_assigns_fresh_epoch_and_enforces_swap() {
    use serde::ser::{
        self, SerializeMap, SerializeSeq, SerializeStruct, SerializeTuple, SerializeTupleStruct,
        SerializeTupleVariant,
    };
    use serde::{
        Deserialize, Serialize,
        de::{self, IntoDeserializer, SeqAccess, Visitor},
    };
    use std::fmt;

    #[derive(Clone)]
    enum Val {
        Bool(bool),
        I8(i8),
        I16(i16),
        I32(i32),
        I64(i64),
        I128(i128),
        U8(u8),
        U16(u16),
        U32(u32),
        U64(u64),
        U128(u128),
        Str(String),
        Unit,
        Option(Option<Box<Val>>),
        Seq(Vec<Val>),
        UnitVariant(String),
        NewtypeVariant(String, Box<Val>),
    }

    #[derive(Debug)]
    struct SerErr(String);
    impl fmt::Display for SerErr {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(&self.0)
        }
    }
    impl std::error::Error for SerErr {}
    impl ser::Error for SerErr {
        fn custom<T: fmt::Display>(msg: T) -> Self {
            Self(msg.to_string())
        }
    }
    impl de::Error for SerErr {
        fn custom<T: fmt::Display>(msg: T) -> Self {
            Self(msg.to_string())
        }
    }

    struct ValSer;
    struct SeqBuf(Vec<Val>);
    struct VariantBuf(String, Vec<Val>);
    struct RejectMap;

    impl ser::Serializer for ValSer {
        type Ok = Val;
        type Error = SerErr;
        type SerializeSeq = SeqBuf;
        type SerializeTuple = SeqBuf;
        type SerializeTupleStruct = SeqBuf;
        type SerializeTupleVariant = VariantBuf;
        type SerializeMap = RejectMap;
        type SerializeStruct = SeqBuf;
        type SerializeStructVariant = VariantBuf;

        fn serialize_bool(self, v: bool) -> Result<Val, SerErr> {
            Ok(Val::Bool(v))
        }
        fn serialize_i8(self, v: i8) -> Result<Val, SerErr> {
            Ok(Val::I8(v))
        }
        fn serialize_i16(self, v: i16) -> Result<Val, SerErr> {
            Ok(Val::I16(v))
        }
        fn serialize_i32(self, v: i32) -> Result<Val, SerErr> {
            Ok(Val::I32(v))
        }
        fn serialize_i64(self, v: i64) -> Result<Val, SerErr> {
            Ok(Val::I64(v))
        }
        fn serialize_i128(self, v: i128) -> Result<Val, SerErr> {
            Ok(Val::I128(v))
        }
        fn serialize_u8(self, v: u8) -> Result<Val, SerErr> {
            Ok(Val::U8(v))
        }
        fn serialize_u16(self, v: u16) -> Result<Val, SerErr> {
            Ok(Val::U16(v))
        }
        fn serialize_u32(self, v: u32) -> Result<Val, SerErr> {
            Ok(Val::U32(v))
        }
        fn serialize_u64(self, v: u64) -> Result<Val, SerErr> {
            Ok(Val::U64(v))
        }
        fn serialize_u128(self, v: u128) -> Result<Val, SerErr> {
            Ok(Val::U128(v))
        }
        fn serialize_f32(self, _: f32) -> Result<Val, SerErr> {
            Err(SerErr("f32 unsupported".into()))
        }
        fn serialize_f64(self, _: f64) -> Result<Val, SerErr> {
            Err(SerErr("f64 unsupported".into()))
        }
        fn serialize_char(self, v: char) -> Result<Val, SerErr> {
            Ok(Val::Str(v.to_string()))
        }
        fn serialize_str(self, v: &str) -> Result<Val, SerErr> {
            Ok(Val::Str(v.to_owned()))
        }
        fn serialize_bytes(self, _: &[u8]) -> Result<Val, SerErr> {
            Err(SerErr("bytes unsupported".into()))
        }
        fn serialize_none(self) -> Result<Val, SerErr> {
            Ok(Val::Option(None))
        }
        fn serialize_some<T: ?Sized + Serialize>(self, v: &T) -> Result<Val, SerErr> {
            Ok(Val::Option(Some(Box::new(v.serialize(self)?))))
        }
        fn serialize_unit(self) -> Result<Val, SerErr> {
            Ok(Val::Unit)
        }
        fn serialize_unit_struct(self, _: &'static str) -> Result<Val, SerErr> {
            Ok(Val::Unit)
        }
        fn serialize_unit_variant(
            self,
            _: &'static str,
            _: u32,
            variant: &'static str,
        ) -> Result<Val, SerErr> {
            Ok(Val::UnitVariant(variant.to_owned()))
        }
        fn serialize_newtype_struct<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            v: &T,
        ) -> Result<Val, SerErr> {
            v.serialize(self)
        }
        fn serialize_newtype_variant<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            _: u32,
            variant: &'static str,
            v: &T,
        ) -> Result<Val, SerErr> {
            Ok(Val::NewtypeVariant(
                variant.to_owned(),
                Box::new(v.serialize(self)?),
            ))
        }
        fn serialize_seq(self, _: Option<usize>) -> Result<SeqBuf, SerErr> {
            Ok(SeqBuf(Vec::new()))
        }
        fn serialize_tuple(self, _: usize) -> Result<SeqBuf, SerErr> {
            Ok(SeqBuf(Vec::new()))
        }
        fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<SeqBuf, SerErr> {
            Ok(SeqBuf(Vec::new()))
        }
        fn serialize_tuple_variant(
            self,
            _: &'static str,
            _: u32,
            variant: &'static str,
            _: usize,
        ) -> Result<VariantBuf, SerErr> {
            Ok(VariantBuf(variant.to_owned(), Vec::new()))
        }
        fn serialize_map(self, _: Option<usize>) -> Result<RejectMap, SerErr> {
            Err(SerErr("map unsupported".into()))
        }
        fn serialize_struct(self, _: &'static str, _: usize) -> Result<SeqBuf, SerErr> {
            Ok(SeqBuf(Vec::new()))
        }
        fn serialize_struct_variant(
            self,
            _: &'static str,
            _: u32,
            variant: &'static str,
            _: usize,
        ) -> Result<VariantBuf, SerErr> {
            Ok(VariantBuf(variant.to_owned(), Vec::new()))
        }
    }

    impl SerializeSeq for SeqBuf {
        type Ok = Val;
        type Error = SerErr;
        fn serialize_element<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), SerErr> {
            self.0.push(v.serialize(ValSer)?);
            Ok(())
        }
        fn end(self) -> Result<Val, SerErr> {
            Ok(Val::Seq(self.0))
        }
    }
    impl SerializeTuple for SeqBuf {
        type Ok = Val;
        type Error = SerErr;
        fn serialize_element<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), SerErr> {
            self.0.push(v.serialize(ValSer)?);
            Ok(())
        }
        fn end(self) -> Result<Val, SerErr> {
            Ok(Val::Seq(self.0))
        }
    }
    impl SerializeTupleStruct for SeqBuf {
        type Ok = Val;
        type Error = SerErr;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), SerErr> {
            self.0.push(v.serialize(ValSer)?);
            Ok(())
        }
        fn end(self) -> Result<Val, SerErr> {
            Ok(Val::Seq(self.0))
        }
    }
    impl SerializeStruct for SeqBuf {
        type Ok = Val;
        type Error = SerErr;
        fn serialize_field<T: ?Sized + Serialize>(
            &mut self,
            _: &'static str,
            v: &T,
        ) -> Result<(), SerErr> {
            self.0.push(v.serialize(ValSer)?);
            Ok(())
        }
        fn end(self) -> Result<Val, SerErr> {
            Ok(Val::Seq(self.0))
        }
    }
    impl SerializeTupleVariant for VariantBuf {
        type Ok = Val;
        type Error = SerErr;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), SerErr> {
            self.1.push(v.serialize(ValSer)?);
            Ok(())
        }
        fn end(self) -> Result<Val, SerErr> {
            Ok(Val::NewtypeVariant(self.0, Box::new(Val::Seq(self.1))))
        }
    }
    impl ser::SerializeStructVariant for VariantBuf {
        type Ok = Val;
        type Error = SerErr;
        fn serialize_field<T: ?Sized + Serialize>(
            &mut self,
            _: &'static str,
            v: &T,
        ) -> Result<(), SerErr> {
            self.1.push(v.serialize(ValSer)?);
            Ok(())
        }
        fn end(self) -> Result<Val, SerErr> {
            Ok(Val::NewtypeVariant(self.0, Box::new(Val::Seq(self.1))))
        }
    }
    impl SerializeMap for RejectMap {
        type Ok = Val;
        type Error = SerErr;
        fn serialize_key<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), SerErr> {
            Err(SerErr("map unsupported".into()))
        }
        fn serialize_value<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), SerErr> {
            Err(SerErr("map unsupported".into()))
        }
        fn end(self) -> Result<Val, SerErr> {
            Err(SerErr("map unsupported".into()))
        }
    }

    struct ValDe(Val);
    struct SeqDe(std::vec::IntoIter<Val>);
    struct EnumDe(String, Option<Val>);

    impl<'de> SeqAccess<'de> for SeqDe {
        type Error = SerErr;
        fn next_element_seed<T: de::DeserializeSeed<'de>>(
            &mut self,
            seed: T,
        ) -> Result<Option<T::Value>, SerErr> {
            match self.0.next() {
                Some(v) => seed.deserialize(ValDe(v)).map(Some),
                None => Ok(None),
            }
        }
    }
    impl<'de> de::VariantAccess<'de> for EnumDe {
        type Error = SerErr;
        fn unit_variant(self) -> Result<(), SerErr> {
            Ok(())
        }
        fn newtype_variant_seed<T: de::DeserializeSeed<'de>>(
            self,
            seed: T,
        ) -> Result<T::Value, SerErr> {
            seed.deserialize(ValDe(
                self.1.ok_or_else(|| SerErr("missing payload".into()))?,
            ))
        }
        fn tuple_variant<V: Visitor<'de>>(self, _: usize, visitor: V) -> Result<V::Value, SerErr> {
            match self.1 {
                Some(Val::Seq(items)) => visitor.visit_seq(SeqDe(items.into_iter())),
                _ => Err(SerErr("expected seq".into())),
            }
        }
        fn struct_variant<V: Visitor<'de>>(
            self,
            _: &'static [&'static str],
            visitor: V,
        ) -> Result<V::Value, SerErr> {
            match self.1 {
                Some(Val::Seq(items)) => visitor.visit_seq(SeqDe(items.into_iter())),
                _ => Err(SerErr("expected seq".into())),
            }
        }
    }
    impl<'de> de::EnumAccess<'de> for EnumDe {
        type Error = SerErr;
        type Variant = Self;
        fn variant_seed<V: de::DeserializeSeed<'de>>(
            self,
            seed: V,
        ) -> Result<(V::Value, Self), SerErr> {
            let v = seed.deserialize(self.0.clone().into_deserializer())?;
            Ok((v, self))
        }
    }
    impl<'de> de::Deserializer<'de> for ValDe {
        type Error = SerErr;
        fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
            match self.0 {
                Val::Bool(v) => visitor.visit_bool(v),
                Val::I8(v) => visitor.visit_i8(v),
                Val::I16(v) => visitor.visit_i16(v),
                Val::I32(v) => visitor.visit_i32(v),
                Val::I64(v) => visitor.visit_i64(v),
                Val::I128(v) => visitor.visit_i128(v),
                Val::U8(v) => visitor.visit_u8(v),
                Val::U16(v) => visitor.visit_u16(v),
                Val::U32(v) => visitor.visit_u32(v),
                Val::U64(v) => visitor.visit_u64(v),
                Val::U128(v) => visitor.visit_u128(v),
                Val::Str(v) => visitor.visit_string(v),
                Val::Unit => visitor.visit_unit(),
                Val::Seq(v) => visitor.visit_seq(SeqDe(v.into_iter())),
                Val::Option(_) | Val::UnitVariant(_) | Val::NewtypeVariant(_, _) => {
                    Err(SerErr("use typed deserialize".into()))
                }
            }
        }
        fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
            match self.0 {
                Val::Option(None) => visitor.visit_none(),
                Val::Option(Some(v)) => visitor.visit_some(ValDe(*v)),
                _ => Err(SerErr("expected option".into())),
            }
        }
        fn deserialize_newtype_struct<V: Visitor<'de>>(
            self,
            _: &'static str,
            visitor: V,
        ) -> Result<V::Value, SerErr> {
            visitor.visit_newtype_struct(self)
        }
        fn deserialize_enum<V: Visitor<'de>>(
            self,
            _: &'static str,
            _: &'static [&'static str],
            visitor: V,
        ) -> Result<V::Value, SerErr> {
            match self.0 {
                Val::UnitVariant(name) => visitor.visit_enum(EnumDe(name, None)),
                Val::NewtypeVariant(name, payload) => {
                    visitor.visit_enum(EnumDe(name, Some(*payload)))
                }
                _ => Err(SerErr("expected enum".into())),
            }
        }
        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
            bytes byte_buf unit unit_struct seq tuple tuple_struct map struct identifier ignored_any
        }
    }

    let mut halted_src = HierarchicalGate::new();
    halted_src
        .set_scope_limits(
            ScopeKey::Global,
            ScopeLimits {
                kill_switch: KillSwitchMode::Halted,
                max_order_qty: Some(10),
                ..ScopeLimits::default()
            },
        )
        .unwrap();

    let encoded = halted_src.serialize(ValSer).unwrap();
    let decoded_a = HierarchicalGate::deserialize(ValDe(encoded.clone())).unwrap();
    let decoded_b = HierarchicalGate::deserialize(ValDe(encoded)).unwrap();

    assert_eq!(decoded_a, halted_src);
    assert_eq!(decoded_b, halted_src);
    assert_ne!(decoded_a.config_epoch(), halted_src.config_epoch());
    assert_ne!(decoded_b.config_epoch(), halted_src.config_epoch());
    assert_ne!(decoded_a.config_epoch(), decoded_b.config_epoch());

    // Even if gate had a cached rule from an active hierarchy, swapping in `decoded_a`
    // must invalidate the rule cache and enforce KillSwitchHalted immediately.
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let (mut gate, _) = AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
    gate.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Global,
            ScopeLimits {
                max_order_qty: Some(100),
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    let mut host = TestHost::default();
    host.set_collateral(AccountId(1), 100_000);
    let c1 = ctx(1, 1);
    let o1 = perp_order(1, Side::Buy, 50, 100, 100);
    let h1 = gate
        .reserve(
            &c1,
            &o1,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    gate.rollback(h1);

    *gate.hierarchy_mut() = decoded_a;
    assert_eq!(
        gate.reserve(
            &c1,
            &o1,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(2)
        )
        .unwrap_err(),
        RejectReason::KillSwitchHalted
    );
}

#[test]
fn issue86_clone_with_cap_and_plain_clone_semantics() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let (mut gate, cap_opt) =
        AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
    let cap = cap_opt.unwrap();

    let mut host = TestHost::default();
    host.set_collateral(AccountId(1), 0);
    host.add_position(AccountId(1), InstrumentId(1), 10, 100);

    let c1 = ctx(1, 1);
    let closeout = perp_order(1, Side::Sell, 10, 100, 100);

    // Original gate admits privileged closeout with its cap.
    let h_orig = gate
        .evaluate_privileged(
            &cap,
            PrivilegedOrigin::LiquidationCloseout,
            &c1,
            &closeout,
            &host,
            &ZeroFeeModel,
        )
        .unwrap();
    gate.rollback(h_orig);

    // Plain `clone()` yields a gate without privileged access; original `cap` is rejected.
    let mut plain_clone = gate.clone();
    assert_ne!(plain_clone.gate_id(), gate.gate_id());
    assert_eq!(
        plain_clone
            .evaluate_privileged(
                &cap,
                PrivilegedOrigin::LiquidationCloseout,
                &c1,
                &closeout,
                &host,
                &ZeroFeeModel,
            )
            .unwrap_err(),
        RejectReason::InvalidState
    );
    assert_eq!(
        plain_clone.clone_with_cap(&cap).unwrap_err(),
        RejectReason::InvalidState
    );

    // `clone_with_cap(&cap)` yields a cloned gate + matching `PrivilegedCap`.
    let (mut standby_gate, standby_cap) = gate.clone_with_cap(&cap).unwrap();
    assert_ne!(standby_gate.gate_id(), gate.gate_id());

    let h_standby = standby_gate
        .evaluate_privileged(
            &standby_cap,
            PrivilegedOrigin::LiquidationCloseout,
            &c1,
            &closeout,
            &host,
            &ZeroFeeModel,
        )
        .unwrap();
    standby_gate.commit(h_standby, OrderId(100));
    standby_gate.release(OrderId(100));

    // Capabilities do not cross between original and standby clone.
    assert_eq!(
        standby_gate
            .evaluate_privileged(
                &cap,
                PrivilegedOrigin::LiquidationCloseout,
                &c1,
                &closeout,
                &host,
                &ZeroFeeModel,
            )
            .unwrap_err(),
        RejectReason::InvalidState
    );
    assert_eq!(
        gate.evaluate_privileged(
            &standby_cap,
            PrivilegedOrigin::LiquidationCloseout,
            &c1,
            &closeout,
            &host,
            &ZeroFeeModel,
        )
        .unwrap_err(),
        RejectReason::InvalidState
    );

    // Foreign cap is rejected by `clone_with_cap`.
    let (other_gate, other_cap_opt) =
        AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
    let other_cap = other_cap_opt.unwrap();
    assert_ne!(other_gate.gate_id(), gate.gate_id());
    assert_eq!(
        gate.clone_with_cap(&other_cap).unwrap_err(),
        RejectReason::InvalidState
    );

    // Gate constructed with `enable_privileged_cap = false` rejects `clone_with_cap`.
    let disabled_cfg = AdmissionGateConfig {
        enable_privileged_cap: false,
        ..AdmissionGateConfig::default()
    };
    let (disabled_gate, disabled_cap) = AdmissionGate::new(disabled_cfg, tiers).unwrap();
    assert!(disabled_cap.is_none());
    assert_eq!(
        disabled_gate.clone_with_cap(&cap).unwrap_err(),
        RejectReason::InvalidState
    );
}
