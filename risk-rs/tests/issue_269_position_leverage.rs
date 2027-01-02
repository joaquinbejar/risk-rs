//! Leverage chosen per `(account, instrument)` in the tier table and the admission gate (#269).

use std::collections::BTreeMap;

use proptest::prelude::*;
use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    AdmissionHold, FeeTreatment, FillSubsetSemantics, InstrumentId, InstrumentKind, Leverage,
    LinearTierTable, MarginRate, NewOrderInput, OrderId, OrderShape, PositionEntry,
    PrivilegedOrigin, RationalMarginTier, RejectReason, RiskContext, RiskError, ScopeExposureView,
    ScopeKey, Side, StrategyId, TimestampNs, UnderlyingId, VenueId, ZeroFeeModel,
};

const ACCT: AccountId = AccountId(1);

fn lev(num: u64, den: u64) -> Leverage {
    Leverage::new(num, den).unwrap()
}

/// 25x up to `floor`, 15x above it, maintenance at half the initial rate.
fn table(floor: u128) -> LinearTierTable {
    let half = MarginRate::new(1, 2).unwrap();
    let tiers = [(0, 25), (floor, 15)]
        .into_iter()
        .map(|(floor, max)| {
            RationalMarginTier::from_max_leverage(floor, lev(max, 1), half).unwrap()
        })
        .collect();
    LinearTierTable::from_rational(tiers, 1).unwrap()
}

#[derive(Default)]
struct Host {
    collateral: i128,
    positions: Vec<PositionEntry>,
}

impl Host {
    fn new(collateral: i128) -> Self {
        Self {
            collateral,
            positions: Vec::new(),
        }
    }

    fn set(&mut self, inst: u64, lots: i64, mark: u128) {
        self.positions.retain(|p| p.instrument_id.0 != inst);
        if lots != 0 {
            self.positions.push(PositionEntry {
                instrument_id: InstrumentId(inst),
                kind: InstrumentKind::LinearFutureOrPerp,
                position_lots: lots,
                basis_quanta: 0,
                mark_price_ticks: mark,
                index_price_ticks: mark,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                tick_size: 1,
            });
        }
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
    fn position_lots(&self, _: AccountId, inst: InstrumentId) -> Result<i64, RiskError> {
        Ok(self
            .positions
            .iter()
            .find(|p| p.instrument_id == inst)
            .map_or(0, |p| p.position_lots))
    }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> {
        Ok(&self.positions)
    }
}

impl ScopeExposureView for Host {
    fn scope_position_lots(&self, _: ScopeKey, _: InstrumentId) -> Result<i64, RiskError> {
        Ok(0)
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

fn gate_with(floor: u128, semantics: FillSubsetSemantics, fees: FeeTreatment) -> AdmissionGate {
    let config = AdmissionGateConfig {
        fill_subset_semantics: semantics,
        fee_treatment: fees,
        ..AdmissionGateConfig::default()
    };
    AdmissionGate::new(config, table(floor)).unwrap().0
}

fn gate(floor: u128) -> AdmissionGate {
    gate_with(
        floor,
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
    )
}

fn ctx(inst: u64) -> RiskContext {
    RiskContext {
        venue: VenueId(1),
        account: ACCT,
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument: InstrumentId(inst),
    }
}

fn order(inst: u64, side: Side, qty: u64, limit: u128, mark: u128) -> NewOrderInput {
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

fn reserve(
    gate: &mut AdmissionGate,
    host: &Host,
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

/// Decision on `ord` without keeping the hold.
fn probe(gate: &mut AdmissionGate, host: &Host, ord: &NewOrderInput) -> Result<(), RejectReason> {
    reserve(gate, host, ord).map(|hold| gate.rollback(hold))
}

fn rest(gate: &mut AdmissionGate, host: &Host, id: u64, ord: &NewOrderInput) {
    let hold = reserve(gate, host, ord).unwrap();
    gate.commit(hold, OrderId(id));
}

fn set(
    gate: &mut AdmissionGate,
    host: &Host,
    inst: u64,
    leverage: Option<Leverage>,
) -> Result<(), RejectReason> {
    gate.set_leverage(
        ACCT,
        InstrumentId(inst),
        leverage,
        host,
        &ZeroFeeModel,
        None,
    )
}

// ---------------------------------------------------------------------------
// Tier table
// ---------------------------------------------------------------------------

#[test]
fn the_whole_notional_is_divided_by_the_chosen_leverage() {
    let table = table(100_000_000);
    let margin = |leverage| {
        table
            .margin_for_lots_at(leverage, 120_000_000, 1, 1, 1, 1)
            .unwrap()
    };
    // Tiered: 100M / 25 + 20M / 15. Chosen 15x: 120M / 15, without the lower tier.
    let (tiered_im, tiered_mm) = margin(None);
    assert_eq!(tiered_im, 5_333_334);
    assert_eq!(margin(Some(lev(15, 1))), (8_000_000, tiered_mm));
    assert_eq!(margin(Some(lev(5, 2))), (48_000_000, tiered_mm));
    assert_eq!(margin(Some(lev(1, 1))), (120_000_000, tiered_mm));
}

#[test]
fn a_zero_leverage_is_not_valid() {
    assert!(Leverage::new(0, 1).is_err());
    assert!(Leverage::new(1, 0).is_err());
    assert!(Leverage::new(1, 2).is_err());
}

#[test]
fn the_maximum_follows_the_tier_of_the_notional() {
    let table = table(1_000);
    let max = |lots| table.max_leverage_for_lots(lots, 1, 1, 1, 1).unwrap();
    assert_eq!(max(0), lev(25, 1));
    assert_eq!(max(1_000), lev(25, 1));
    assert_eq!(max(1_001), lev(15, 1));
    assert_eq!(max(-1_001), lev(15, 1));
    assert_eq!(table.highest_max_leverage(), lev(25, 1));
    // The comparison is exact with a contract denominator: 3001 / 3 > 1000.
    assert_eq!(
        table.max_leverage_for_lots(3_001, 1, 1, 1, 3).unwrap(),
        lev(15, 1)
    );
    assert!(table.max_leverage_for_lots(1, 1, 1, 1, 0).is_err());
    assert!(table.max_leverage_for_lots(2, u128::MAX, 1, 1, 1).is_err());
}

/// `a * b` as `(high, low)` halves of 256 bits.
fn mul_wide(a: u128, b: u128) -> (u128, u128) {
    let mask = u128::from(u64::MAX);
    let (a1, a0, b1, b0) = (a >> 64, a & mask, b >> 64, b & mask);
    let low = a0 * b0;
    let mid = a1 * b0 + (low >> 64);
    let mid2 = a0 * b1 + (mid & mask);
    (
        a1 * b1 + (mid >> 64) + (mid2 >> 64),
        (mid2 << 64) | (low & mask),
    )
}

proptest! {
    /// The margin is the smallest multiple of the quantum that covers `notional / leverage`.
    #[test]
    fn prop_margin_at_leverage_is_the_exact_ceiling(
        raw in prop_oneof![1_u128..1_000_000_000, (1_u128 << 90)..(1 << 125)],
        contract_den in prop_oneof![Just(1_u128), 1_u128..1_000_000],
        num in 1_u64..1_000_000,
        den in 1_u64..1_000_000,
        quantum in prop_oneof![Just(1_u128), 1_u128..1_000],
    ) {
        prop_assume!(num >= den);
        let table = LinearTierTable::flat(10_000, 1, quantum).unwrap();
        let leverage = lev(num, den);
        let im = table.im_for_lots_at(Some(leverage), 1, raw, 1, 1, contract_den).unwrap();
        let im = im.unsigned_abs();
        prop_assert_eq!(im % quantum, 0);
        let scale = contract_den * u128::from(leverage.num());
        let exact = mul_wide(raw, u128::from(leverage.den()));
        prop_assert!(mul_wide(im, scale) >= exact);
        prop_assert!(mul_wide(im - quantum, scale) < exact);
    }

    #[test]
    fn prop_without_leverage_the_table_is_unchanged(
        lots in -1_000_000_i128..1_000_000,
        mark in 1_u128..1_000_000_000,
        contract_den in 1_u128..10_000,
    ) {
        let table = table(5_000_000);
        prop_assert_eq!(
            table.margin_for_lots_at(None, lots, mark, 1, 1, contract_den).unwrap(),
            table.margin_for_lots(lots, mark, 1, 1, contract_den).unwrap()
        );
        prop_assert_eq!(
            table.im_for_lots_at(None, lots, mark, 1, 1, contract_den).unwrap(),
            table.im_for_lots(lots, mark, 1, 1, contract_den).unwrap()
        );
    }
}

#[test]
fn margin_at_leverage_fails_closed_on_overflow() {
    let table = table(1_000);
    let chosen = Some(lev(3, 2));
    assert!(table.im_for_lots_at(chosen, 2, u128::MAX, 1, 1, 1).is_err());
    assert!(table.im_for_lots_at(chosen, 1, u128::MAX, 1, 1, 1).is_err());
    assert!(table.im_for_lots_at(chosen, 1, 1, 0, 1, 1).is_err());
    assert_eq!(
        table.im_for_lots_at(chosen, 0, u128::MAX, 1, 1, 1).unwrap(),
        0
    );
}

// ---------------------------------------------------------------------------
// Gate
// ---------------------------------------------------------------------------

#[test]
fn changing_the_leverage_changes_the_requirement_of_new_orders() {
    let mut g = gate(1_000_000);
    let ord = order(1, Side::Buy, 100, 100, 100);
    // 10_000 of notional: 400 at the tier, 4_000 at 2.5x, 1_000 at 10x.
    assert!(probe(&mut g, &Host::new(400), &ord).is_ok());
    for (chosen, needed) in [(lev(5, 2), 4_000), (lev(10, 1), 1_000), (lev(25, 1), 400)] {
        set(&mut g, &Host::new(0), 1, Some(chosen)).unwrap();
        assert_eq!(g.leverage(ACCT, InstrumentId(1)), Some(chosen));
        assert!(probe(&mut g, &Host::new(needed), &ord).is_ok());
        assert_eq!(
            probe(&mut g, &Host::new(needed - 1), &ord),
            Err(RejectReason::InsufficientCollateral)
        );
    }
    set(&mut g, &Host::new(0), 1, None).unwrap();
    assert!(probe(&mut g, &Host::new(400), &ord).is_ok());
    // Other instruments keep the tier table.
    set(&mut g, &Host::new(0), 1, Some(lev(2, 1))).unwrap();
    assert!(probe(&mut g, &Host::new(400), &order(2, Side::Buy, 100, 100, 100)).is_ok());
}

#[test]
fn resting_orders_use_the_worst_fill_subset_at_the_chosen_leverage() {
    let mut g = gate(1_000_000);
    let mut host = Host::new(1_000_000);
    host.set(1, 50, 100);
    set(&mut g, &host, 1, Some(lev(5, 1))).unwrap();
    rest(&mut g, &host, 1, &order(1, Side::Buy, 30, 100, 100));
    rest(&mut g, &host, 2, &order(1, Side::Sell, 200, 100, 100));
    // Worst subset: every sell fills and no buy does, so |50 - 200| = 150 lots.
    // One more sell lot: 151 * 100 / 5.
    let ord = order(1, Side::Sell, 1, 100, 100);
    host.collateral = 3_020;
    assert!(probe(&mut g, &host, &ord).is_ok());
    host.collateral = 3_019;
    assert_eq!(
        probe(&mut g, &host, &ord),
        Err(RejectReason::InsufficientCollateral)
    );
    // A buy that stays below the sell side does not raise the worst subset: 3_000.
    let buy = order(1, Side::Buy, 70, 100, 100);
    host.collateral = 3_000;
    assert!(probe(&mut g, &host, &buy).is_ok());
    host.collateral = 2_999;
    assert_eq!(
        probe(&mut g, &host, &buy),
        Err(RejectReason::InsufficientCollateral)
    );
}

#[test]
fn lowering_needs_free_collateral_for_resting_and_pending_orders() {
    let mut g = gate(1_000_000);
    let mut host = Host::new(1_000_000);
    host.set(1, 10, 100);
    set(&mut g, &host, 1, Some(lev(10, 1))).unwrap();
    rest(&mut g, &host, 1, &order(1, Side::Buy, 20, 100, 100));
    let pending = reserve(&mut g, &host, &order(1, Side::Buy, 10, 100, 100)).unwrap();

    // 40 lots at 100 and 5x need 800; at 10x they need 400.
    host.collateral = 799;
    assert_eq!(
        set(&mut g, &host, 1, Some(lev(5, 1))),
        Err(RejectReason::InsufficientCollateral)
    );
    assert_eq!(g.leverage(ACCT, InstrumentId(1)), Some(lev(10, 1)));
    // Nothing changed: 40 + 39 lots still fit at 10x, and one more does not.
    assert!(probe(&mut g, &host, &order(1, Side::Buy, 39, 100, 100)).is_ok());
    assert_eq!(
        probe(&mut g, &host, &order(1, Side::Buy, 40, 100, 100)),
        Err(RejectReason::InsufficientCollateral)
    );

    host.collateral = 800;
    set(&mut g, &host, 1, Some(lev(5, 1))).unwrap();
    assert_eq!(
        probe(&mut g, &host, &order(1, Side::Buy, 1, 100, 100)),
        Err(RejectReason::InsufficientCollateral)
    );
    // The pending hold settles at the new leverage.
    g.commit(pending, OrderId(2));
    host.collateral = 820;
    assert!(probe(&mut g, &host, &order(1, Side::Buy, 1, 100, 100)).is_ok());
    host.collateral = 819;
    assert_eq!(
        probe(&mut g, &host, &order(1, Side::Buy, 1, 100, 100)),
        Err(RejectReason::InsufficientCollateral)
    );
    // Raising frees margin, so it is accepted without free collateral.
    host.collateral = 0;
    set(&mut g, &host, 1, Some(lev(20, 1))).unwrap();
}

#[test]
fn clearing_a_leverage_above_the_blended_tier_needs_collateral() {
    // 1_200 at 15x needs 80; the tiers need 1_000 / 25 + 200 / 15 = 54. Clearing releases margin,
    // and choosing 15x again needs the difference.
    let mut g = gate(1_000);
    let mut host = Host::new(80);
    host.set(1, 1_200, 1);
    set(&mut g, &host, 1, Some(lev(15, 1))).unwrap();
    host.collateral = 54;
    set(&mut g, &host, 1, None).unwrap();
    assert_eq!(
        set(&mut g, &host, 1, Some(lev(15, 1))),
        Err(RejectReason::InsufficientCollateral)
    );
    assert_eq!(g.leverage(ACCT, InstrumentId(1)), None);
}

#[test]
fn a_leverage_above_the_maximum_is_rejected_and_never_clamped() {
    let mut g = gate(1_000);
    let mut host = Host::new(1_000_000);
    assert_eq!(
        set(&mut g, &host, 1, Some(lev(26, 1))),
        Err(RejectReason::LeverageAboveMaximum)
    );
    set(&mut g, &host, 1, Some(lev(20, 1))).unwrap();
    // 20x is allowed up to 1_000 of resulting notional, resting orders included.
    rest(&mut g, &host, 1, &order(1, Side::Buy, 600, 1, 1));
    assert!(probe(&mut g, &host, &order(1, Side::Buy, 400, 1, 1)).is_ok());
    assert_eq!(
        probe(&mut g, &host, &order(1, Side::Buy, 401, 1, 1)),
        Err(RejectReason::LeverageAboveMaximum)
    );
    // The other side is measured on its own.
    assert!(probe(&mut g, &host, &order(1, Side::Sell, 1_000, 1, 1)).is_ok());
    assert_eq!(g.leverage(ACCT, InstrumentId(1)), Some(lev(20, 1)));

    // Choosing 20x with an exposure that is already in the 15x tier.
    host.set(2, 1_001, 1);
    assert_eq!(
        set(&mut g, &host, 2, Some(lev(20, 1))),
        Err(RejectReason::LeverageAboveMaximum)
    );
    set(&mut g, &host, 2, Some(lev(15, 1))).unwrap();
}

#[test]
fn a_mark_move_into_a_lower_maximum_blocks_increases_only() {
    let mut g = gate(1_000);
    let mut host = Host::new(1_000_000);
    host.set(1, 8, 100);
    set(&mut g, &host, 1, Some(lev(25, 1))).unwrap();
    rest(&mut g, &host, 1, &order(1, Side::Buy, 2, 50, 100));

    // 8 lots and 2 resting at 101 are 1_010 of notional: the tier allows 15x.
    host.set(1, 8, 101);
    g.update_mark(InstrumentId(1), 101, 101);
    for qty in [1, 5] {
        assert_eq!(
            probe(&mut g, &host, &order(1, Side::Buy, qty, 101, 101)),
            Err(RejectReason::LeverageAboveMaximum)
        );
    }
    for qty in [1, 8] {
        assert!(probe(&mut g, &host, &order(1, Side::Sell, qty, 101, 101)).is_ok());
    }
    // A reduction passes even without collateral.
    host.collateral = 0;
    assert!(probe(&mut g, &host, &order(1, Side::Sell, 8, 101, 101)).is_ok());
    host.collateral = 1_000_000;

    // Shrinking the resting buy passes and enlarging it does not.
    let shape = |qty| OrderShape {
        side: Side::Buy,
        qty_lots: qty,
        limit_price_ticks: 50,
        reduce_only: false,
        trigger: false,
    };
    for (qty, expected) in [(1, None), (3, Some(RejectReason::LeverageAboveMaximum))] {
        let got = g
            .resize(
                &ctx(1),
                OrderId(1),
                &shape(2),
                &shape(qty),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(2),
            )
            .map(|hold| g.rollback(hold));
        assert_eq!(got.err(), expected);
    }

    // A lower leverage that is still above the maximum is accepted: it reduces the risk.
    set(&mut g, &host, 1, Some(lev(20, 1))).unwrap();
    assert_eq!(
        set(&mut g, &host, 1, Some(lev(25, 1))),
        Err(RejectReason::LeverageAboveMaximum)
    );
    set(&mut g, &host, 1, Some(lev(15, 1))).unwrap();
    assert!(probe(&mut g, &host, &order(1, Side::Buy, 1, 101, 101)).is_ok());
}

#[test]
fn a_privileged_order_ignores_the_maximum() {
    let (mut g, cap) = AdmissionGate::new(AdmissionGateConfig::default(), table(1_000)).unwrap();
    let host = Host::new(0);
    set(&mut g, &host, 1, Some(lev(25, 1))).unwrap();
    let hold = g
        .evaluate_privileged(
            &cap.unwrap(),
            PrivilegedOrigin::LiquidationCloseout,
            &ctx(1),
            &order(1, Side::Buy, 2_000, 1, 1),
            &host,
            &ZeroFeeModel,
        )
        .unwrap();
    g.rollback(hold);
}

#[test]
fn a_change_follows_the_latest_mark_of_resting_orders_without_position() {
    let mut g = gate(1_000_000);
    let host = Host::new(1_000_000);
    set(&mut g, &host, 1, Some(lev(10, 1))).unwrap();
    rest(&mut g, &host, 1, &order(1, Side::Buy, 10, 100, 100));
    g.update_mark(InstrumentId(1), 200, 200);
    // 10 lots at 200 and 5x need 400; the buy at 100 has no loss against the mark.
    assert_eq!(
        set(&mut g, &Host::new(399), 1, Some(lev(5, 1))),
        Err(RejectReason::InsufficientCollateral)
    );
    set(&mut g, &Host::new(400), 1, Some(lev(5, 1))).unwrap();
}

#[test]
fn a_failing_host_view_changes_nothing() {
    struct Broken;
    impl AccountExposureView for Broken {
        fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
            Err(RiskError::ArithmeticOverflow)
        }
        fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
            Err(RiskError::ArithmeticOverflow)
        }
        fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
            Err(RiskError::ArithmeticOverflow)
        }
        fn position_lots(&self, _: AccountId, _: InstrumentId) -> Result<i64, RiskError> {
            Err(RiskError::ArithmeticOverflow)
        }
        fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
            Err(RiskError::ArithmeticOverflow)
        }
        fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> {
            Err(RiskError::ArithmeticOverflow)
        }
    }
    let mut g = gate(1_000);
    let got = g.set_leverage(
        ACCT,
        InstrumentId(1),
        Some(lev(10, 1)),
        &Broken,
        &ZeroFeeModel,
        None,
    );
    assert_eq!(got, Err(RejectReason::InvalidState));
    assert_eq!(g.leverages().count(), 0);
}

#[test]
fn leverages_survive_clone_line_removal_and_restore() {
    let mut g = gate(1_000_000);
    let host = Host::new(1_000_000);
    for (inst, chosen) in [(9, lev(5, 1)), (2, lev(5, 2)), (4, lev(10, 1))] {
        set(&mut g, &host, inst, Some(chosen)).unwrap();
    }
    // The line disappears with its last order; the choice stays.
    rest(&mut g, &host, 1, &order(2, Side::Buy, 10, 100, 100));
    g.release(OrderId(1));
    let saved: Vec<_> = g.leverages().collect();
    assert_eq!(
        saved
            .iter()
            .map(|(_, e)| e.instrument_id.0)
            .collect::<Vec<_>>(),
        [2, 4, 9]
    );
    assert_eq!(g.clone().leverages().collect::<Vec<_>>(), saved);

    let mut restored = gate(1_000_000);
    for (account, entry) in &saved {
        restored.restore_leverage(*account, entry.instrument_id, Some(entry.leverage));
    }
    assert_eq!(restored.leverages().collect::<Vec<_>>(), saved);
    for g in [&mut g, &mut restored] {
        let ord = order(2, Side::Buy, 10, 100, 100);
        assert!(probe(g, &Host::new(400), &ord).is_ok());
        assert!(probe(g, &Host::new(399), &ord).is_err());
    }
}

#[cfg(feature = "serde")]
#[test]
fn saved_leverages_are_validated_when_read() {
    use risk_rs::InstrumentLeverage;
    let entry = InstrumentLeverage {
        instrument_id: InstrumentId(7),
        leverage: lev(5, 2),
    };
    let json = serde_json::to_string(&entry).unwrap();
    assert_eq!(
        serde_json::from_str::<InstrumentLeverage>(&json).unwrap(),
        entry
    );
    let zero = json.replace("\"num\":5", "\"num\":0");
    assert_ne!(zero, json);
    assert!(serde_json::from_str::<InstrumentLeverage>(&zero).is_err());
}

// ---------------------------------------------------------------------------
// The incremental gate against a full evaluation
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct Live {
    id: u64,
    inst: usize,
    side: Side,
    qty: u64,
    limit: u128,
}

/// Plain model that recomputes every line from scratch.
struct Model {
    table: LinearTierTable,
    semantics: FillSubsetSemantics,
    marks: [u128; 3],
    lots: [i64; 3],
    leverage: [Option<Leverage>; 3],
    live: Vec<Live>,
}

impl Model {
    fn im(&self, inst: usize, lots: i128) -> i128 {
        self.table
            .im_for_lots_at(self.leverage[inst], lots, self.marks[inst], 1, 1, 1)
            .unwrap()
    }

    fn side_lots(&self, inst: usize, side: Side) -> i128 {
        self.live
            .iter()
            .filter(|o| o.inst == inst && o.side == side)
            .map(|o| i128::from(o.qty))
            .sum()
    }

    fn required(&self) -> i128 {
        (0..3)
            .map(|i| {
                let q = i128::from(self.lots[i]);
                let (b, s) = (self.side_lots(i, Side::Buy), self.side_lots(i, Side::Sell));
                let mark = self.marks[i] as i128;
                // Signed loss of each order against the mark.
                let losses = self.live.iter().filter(|o| o.inst == i).map(|o| {
                    let adverse = match o.side {
                        Side::Buy => o.limit as i128 - mark,
                        Side::Sell => mark - o.limit as i128,
                    };
                    i128::from(o.qty) * adverse
                });
                match self.semantics {
                    FillSubsetSemantics::WorstCaseFillSubset => {
                        let worst = self.im(i, q).max(self.im(i, q + b)).max(self.im(i, q - s));
                        worst + losses.map(|l| l.max(0)).sum::<i128>()
                    }
                    FillSubsetSemantics::AllOrdersFilled => {
                        self.im(i, q + b - s) + losses.sum::<i128>()
                    }
                }
            })
            .sum()
    }

    fn worst_side(&self, inst: usize) -> i128 {
        let q = i128::from(self.lots[inst]);
        (q + self.side_lots(inst, Side::Buy))
            .abs()
            .max((q - self.side_lots(inst, Side::Sell)).abs())
    }

    fn max(&self, inst: usize, lots: i128) -> Leverage {
        self.table
            .max_leverage_for_lots(lots, self.marks[inst], 1, 1, 1)
            .unwrap()
    }

    /// Expected decision on a new order, which becomes live when accepted.
    fn admit(&mut self, new: Live, collateral: i128) -> Result<(), RejectReason> {
        let q = i128::from(self.lots[new.inst]);
        let same_side = self.side_lots(new.inst, new.side) + i128::from(new.qty);
        let (reducing, resulting) = match new.side {
            Side::Buy => (q < 0 && same_side <= -q, q + same_side),
            Side::Sell => (q > 0 && same_side <= q, q - same_side),
        };
        if !reducing && self.leverage[new.inst].is_some_and(|l| l > self.max(new.inst, resulting)) {
            return Err(RejectReason::LeverageAboveMaximum);
        }
        self.live.push(new);
        if !reducing && collateral < self.required() {
            self.live.pop();
            return Err(RejectReason::InsufficientCollateral);
        }
        Ok(())
    }

    /// Expected decision on a change of leverage, which is applied when accepted.
    fn change(
        &mut self,
        inst: usize,
        new: Option<Leverage>,
        collateral: i128,
    ) -> Result<(), RejectReason> {
        let old = self.leverage[inst];
        if old == new {
            return Ok(());
        }
        if let Some(l) = new {
            let raises = old.is_none_or(|o| l > o);
            if l > lev(25, 1) || (raises && l > self.max(inst, self.worst_side(inst))) {
                return Err(RejectReason::LeverageAboveMaximum);
            }
        }
        let before = self.required();
        self.leverage[inst] = new;
        let after = self.required();
        if after > before && collateral < after {
            self.leverage[inst] = old;
            return Err(RejectReason::InsufficientCollateral);
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
enum Op {
    Order(usize, bool, u64, u128),
    Fill(usize, u64),
    Cancel(usize),
    Mark(usize, u128),
    Leverage(usize, Option<(u64, u64)>),
}

fn ops() -> impl Strategy<Value = Vec<Op>> {
    let op = prop_oneof![
        4 => (0_usize..3, any::<bool>(), 1_u64..60, 80_u128..120)
            .prop_map(|(i, b, q, l)| Op::Order(i, b, q, l)),
        3 => (0_usize..16, 1_u64..60).prop_map(|(i, q)| Op::Fill(i, q)),
        1 => (0_usize..16).prop_map(Op::Cancel),
        2 => (0_usize..3, 80_u128..120).prop_map(|(i, m)| Op::Mark(i, m)),
        3 => (0_usize..3, prop::option::weighted(0.8, (1_u64..30, 1_u64..3)))
            .prop_map(|(i, l)| Op::Leverage(i, l.map(|(n, d)| (n.max(d), d)))),
    ];
    prop::collection::vec(op, 1..60)
}

fn run(ops: &[Op], collateral: i128, semantics: FillSubsetSemantics) -> Result<(), TestCaseError> {
    let fees = match semantics {
        FillSubsetSemantics::WorstCaseFillSubset => FeeTreatment::RestingFeesIncluded,
        FillSubsetSemantics::AllOrdersFilled => FeeTreatment::Adr0014,
    };
    let floor = 4_000;
    let mut g = gate_with(floor, semantics, fees);
    let mut host = Host::new(collateral);
    let mut m = Model {
        table: table(floor),
        semantics,
        marks: [100; 3],
        lots: [0; 3],
        leverage: [None; 3],
        live: Vec::new(),
    };
    let mut journal: BTreeMap<u64, Option<Leverage>> = BTreeMap::new();
    for (n, op) in ops.iter().enumerate() {
        match *op {
            Op::Order(inst, buy, qty, limit) => {
                let side = if buy { Side::Buy } else { Side::Sell };
                let id = n as u64 + 1;
                let ord = order(inst as u64, side, qty, limit, m.marks[inst]);
                let got = reserve(&mut g, &host, &ord);
                let want = m.admit(
                    Live {
                        id,
                        inst,
                        side,
                        qty,
                        limit,
                    },
                    collateral,
                );
                prop_assert_eq!(got.as_ref().err().copied(), want.err(), "{} {:?}", n, op);
                if let Ok(hold) = got {
                    g.commit(hold, OrderId(id));
                }
            }
            Op::Fill(pick, qty) if !m.live.is_empty() => {
                let idx = pick % m.live.len();
                let live = m.live[idx];
                let qty = qty.min(live.qty);
                g.on_fill(OrderId(live.id), qty, 0, 0);
                m.lots[live.inst] += match live.side {
                    Side::Buy => qty as i64,
                    Side::Sell => -(qty as i64),
                };
                host.set(live.inst as u64, m.lots[live.inst], m.marks[live.inst]);
                if qty == live.qty {
                    g.release(OrderId(live.id));
                    m.live.remove(idx);
                } else {
                    m.live[idx].qty -= qty;
                }
            }
            Op::Cancel(pick) if !m.live.is_empty() => {
                let live = m.live.remove(pick % m.live.len());
                g.release(OrderId(live.id));
            }
            Op::Fill(..) | Op::Cancel(_) => {}
            Op::Mark(inst, mark) => {
                m.marks[inst] = mark;
                g.update_mark(InstrumentId(inst as u64), mark, mark);
                host.set(inst as u64, m.lots[inst], mark);
            }
            Op::Leverage(inst, chosen) => {
                let chosen = chosen.map(|(num, den)| lev(num, den));
                let got = set(&mut g, &host, inst as u64, chosen);
                let want = m.change(inst, chosen, collateral);
                prop_assert_eq!(got, want, "{} {:?}", n, op);
                if got.is_ok() {
                    journal.insert(inst as u64, chosen);
                }
            }
        }
        for inst in 0..3_u64 {
            prop_assert_eq!(
                g.leverage(ACCT, InstrumentId(inst)),
                journal.get(&inst).copied().flatten()
            );
        }
    }
    // The exact threshold of a last order shows that the cached total equals the full one.
    for inst in 0..3_usize {
        let base = m.required();
        let side = if m.lots[inst] >= 0 {
            Side::Buy
        } else {
            Side::Sell
        };
        let (id, qty, limit) = (u64::MAX, 1, m.marks[inst]);
        m.live.push(Live {
            id,
            inst,
            side,
            qty,
            limit,
        });
        let needed = m.required();
        m.live.pop();
        prop_assert_eq!(m.required(), base);
        let ord = order(inst as u64, side, qty, limit, limit);
        host.collateral = needed;
        let at = probe(&mut g, &host, &ord);
        host.collateral = needed - 1;
        let below = probe(&mut g, &host, &ord);
        if at != Err(RejectReason::LeverageAboveMaximum) {
            prop_assert_eq!(at, Ok(()));
            prop_assert_eq!(below, Err(RejectReason::InsufficientCollateral));
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn prop_gate_matches_a_full_evaluation(ops in ops(), collateral in 0_i128..8_000) {
        run(&ops, collateral, FillSubsetSemantics::WorstCaseFillSubset)?;
    }

    #[test]
    fn prop_gate_matches_a_full_evaluation_with_every_order_filled(
        ops in ops(),
        collateral in 0_i128..8_000,
    ) {
        run(&ops, collateral, FillSubsetSemantics::AllOrdersFilled)?;
    }
}
