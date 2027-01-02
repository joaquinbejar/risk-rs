//! Open order limit by traded volume, with a lower threshold for protective orders (#273).

use proptest::prelude::*;
use risk_rs::prelude::*;

struct FlatHost;

impl AccountExposureView for FlatHost {
    fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(1_000_000_000_000)
    }
    fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(1_000_000_000_000)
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

impl ScopeExposureView for FlatHost {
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

const SCOPE: ScopeKey = ScopeKey::Account(AccountId(1));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    Ordinary,
    ReduceOnly,
    Trigger,
}

impl Class {
    const ALL: [Self; 3] = [Self::Ordinary, Self::ReduceOnly, Self::Trigger];

    fn is_protective(self) -> bool {
        self != Self::Ordinary
    }
}

fn ctx() -> RiskContext {
    RiskContext {
        venue: VenueId(1),
        account: AccountId(1),
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument: InstrumentId(1),
    }
}

fn order(class: Class) -> NewOrderInput {
    NewOrderInput {
        instrument_id: InstrumentId(1),
        kind: InstrumentKind::LinearFutureOrPerp,
        side: Side::Buy,
        qty_lots: 10,
        limit_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks: 100,
        index_price_ticks: 100,
        tick_size: 1,
        is_cancel: false,
        reduce_only: class == Class::ReduceOnly,
        trigger: class == Class::Trigger,
    }
}

fn shape(class: Class, qty_lots: u64) -> OrderShape {
    OrderShape {
        side: Side::Buy,
        qty_lots,
        limit_price_ticks: 100,
        reduce_only: class == Class::ReduceOnly,
        trigger: class == Class::Trigger,
    }
}

fn dynamic(limit: OpenOrderLimit) -> ScopeAggregateThresholds {
    ScopeAggregateThresholds {
        open_order_limit: Some(limit),
        ..ScopeAggregateThresholds::default()
    }
}

fn gate(aggregates: ScopeAggregateThresholds) -> AdmissionGate {
    let (mut gate, _) = AdmissionGate::new(
        AdmissionGateConfig::default(),
        LinearTierTable::flat(1_000, 500, 1).unwrap(),
    )
    .unwrap();
    gate.hierarchy_mut()
        .set_scope_limits(
            SCOPE,
            ScopeLimits {
                aggregates,
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    gate
}

fn reserve(gate: &mut AdmissionGate, class: Class) -> Result<AdmissionHold, RejectReason> {
    gate.reserve(
        &ctx(),
        &order(class),
        &FlatHost,
        &FlatHost,
        &ZeroFeeModel,
        None,
        None,
        TimestampNs(1),
    )
}

fn resize(
    gate: &mut AdmissionGate,
    id: u64,
    old: OrderShape,
    new: OrderShape,
) -> Result<AdmissionHold, RejectReason> {
    gate.resize(
        &ctx(),
        OrderId(id),
        &old,
        &new,
        &FlatHost,
        &FlatHost,
        &ZeroFeeModel,
        None,
        None,
        TimestampNs(1),
    )
}

fn open(gate: &mut AdmissionGate, id: u64, class: Class) {
    let hold = reserve(gate, class).unwrap();
    gate.commit(hold, OrderId(id));
}

fn probe(gate: &mut AdmissionGate, class: Class) -> Result<(), RejectReason> {
    let hold = reserve(gate, class)?;
    gate.rollback(hold);
    Ok(())
}

fn count(gate: &AdmissionGate) -> u32 {
    gate.scope_orders().open_orders(SCOPE)
}

#[test]
fn schedule_grows_by_complete_steps_up_to_the_cap() {
    let schedule = OpenOrderSchedule {
        base: 1_000,
        volume_step: 5_000_000,
        cap: 5_000,
    };
    for (volume, limit) in [
        (0, 1_000),
        (4_999_999, 1_000),
        (5_000_000, 1_001),
        (5_000_001, 1_001),
        (5_000_000 * 3_999, 4_999),
        (5_000_000 * 4_000 - 1, 4_999),
        (5_000_000 * 4_000, 5_000),
        (5_000_000 * 4_001, 5_000),
        (u128::MAX, 5_000),
    ] {
        assert_eq!(schedule.limit_at(volume), Ok(limit), "volume {volume}");
    }
    let widest = OpenOrderSchedule {
        base: 0,
        volume_step: 1,
        cap: u32::MAX,
    };
    assert_eq!(widest.limit_at(u128::from(u32::MAX) - 1), Ok(u32::MAX - 1));
    assert_eq!(widest.limit_at(u128::MAX), Ok(u32::MAX));
    for bad in [
        OpenOrderSchedule {
            volume_step: 0,
            ..schedule
        },
        OpenOrderSchedule {
            cap: 999,
            ..schedule
        },
    ] {
        assert!(matches!(bad.limit_at(0), Err(RiskError::InvalidConfig(_))));
    }
}

/// Opens orders one by one and checks every class at every count.
fn assert_boundaries(limit: OpenOrderLimit, ordinary_stop: u32, protective_stop: u32) {
    let mut g = gate(dynamic(limit));
    for open_orders in 0..=limit.limit {
        for class in Class::ALL {
            let expected = if class.is_protective() {
                if open_orders < protective_stop {
                    Ok(())
                } else if protective_stop < limit.limit {
                    Err(RejectReason::ProtectiveOrderLimitExceeded)
                } else {
                    Err(RejectReason::OpenOrderLimitExceeded)
                }
            } else if open_orders >= ordinary_stop {
                Err(RejectReason::OpenOrderLimitExceeded)
            } else {
                Ok(())
            };
            assert_eq!(probe(&mut g, class), expected, "{class:?} at {open_orders}");
            let verdict = g.hierarchy().evaluate(
                &ctx(),
                &order(class),
                0,
                0,
                &FlatHost,
                g.scope_orders(),
                None,
                TimestampNs(1),
            );
            assert_eq!(
                verdict,
                expected.map_or_else(RiskVerdict::Rejected, |()| RiskVerdict::Approved)
            );
        }
        let next = if open_orders < ordinary_stop {
            Class::Ordinary
        } else if open_orders < protective_stop {
            Class::Trigger
        } else {
            break;
        };
        open(&mut g, u64::from(open_orders) + 1, next);
    }
}

#[test]
fn documented_example_with_reserved_slots() {
    // Limit 2,000, threshold 1,000 and 50 reserved: ordinary orders stop at 950.
    let limit = OpenOrderLimit {
        limit: 2_000,
        protective_threshold: Some(1_000),
        reserved_slots: 50,
    };
    assert_eq!(limit.ordinary_limit(), 950);
    assert_eq!(limit.protective_limit(), 1_000);
    assert_boundaries(limit, 950, 1_000);
}

#[test]
fn documented_example_without_reserved_slots() {
    let limit = OpenOrderLimit {
        limit: 2_000,
        protective_threshold: Some(1_000),
        reserved_slots: 0,
    };
    assert_boundaries(limit, 2_000, 1_000);
}

#[test]
fn limits_below_the_threshold_and_without_it() {
    let low = OpenOrderLimit {
        limit: 6,
        protective_threshold: Some(9),
        reserved_slots: 2,
    };
    assert_boundaries(low, 4, 6);
    let none = OpenOrderLimit {
        limit: 6,
        protective_threshold: None,
        reserved_slots: 0,
    };
    assert_boundaries(none, 6, 6);
    // More reserved slots than capacity leaves nothing for ordinary orders.
    let all = OpenOrderLimit {
        limit: 6,
        protective_threshold: Some(3),
        reserved_slots: 10,
    };
    assert_boundaries(all, 0, 3);
}

#[test]
fn fixed_limit_ignores_the_flags_and_keeps_its_reason() {
    let mut g = gate(ScopeAggregateThresholds {
        max_open_orders: Some(3),
        ..ScopeAggregateThresholds::default()
    });
    for id in 1..=3 {
        for class in Class::ALL {
            assert_eq!(probe(&mut g, class), Ok(()));
        }
        open(&mut g, id, Class::Ordinary);
    }
    for class in Class::ALL {
        assert_eq!(
            probe(&mut g, class),
            Err(RejectReason::MaxOpenOrdersExceeded)
        );
    }
    // A change of class is not a new order for the fixed limit.
    let hold = resize(
        &mut g,
        1,
        shape(Class::Ordinary, 10),
        shape(Class::Trigger, 10),
    )
    .unwrap();
    g.commit(hold, OrderId(1));
    assert_eq!(count(&g), 3);
}

#[test]
fn both_limits_apply_when_both_are_set() {
    let mut g = gate(ScopeAggregateThresholds {
        max_open_orders: Some(1),
        ..dynamic(OpenOrderLimit {
            limit: 2,
            ..OpenOrderLimit::default()
        })
    });
    open(&mut g, 1, Class::Ordinary);
    assert_eq!(
        probe(&mut g, Class::Ordinary),
        Err(RejectReason::MaxOpenOrdersExceeded)
    );
}

#[test]
fn pending_holds_take_a_slot_until_rollback() {
    let mut g = gate(dynamic(OpenOrderLimit {
        limit: 3,
        protective_threshold: Some(2),
        reserved_slots: 1,
    }));
    let first = reserve(&mut g, Class::Ordinary).unwrap();
    assert_eq!(
        probe(&mut g, Class::Ordinary),
        Err(RejectReason::OpenOrderLimitExceeded)
    );
    let second = reserve(&mut g, Class::ReduceOnly).unwrap();
    assert_eq!(
        probe(&mut g, Class::Trigger),
        Err(RejectReason::ProtectiveOrderLimitExceeded)
    );
    g.rollback(second);
    assert_eq!(probe(&mut g, Class::Trigger), Ok(()));
    g.rollback(first);
    assert_eq!(probe(&mut g, Class::Ordinary), Ok(()));
    assert_eq!(count(&g), 0);
}

#[test]
fn slot_is_held_until_the_order_is_final_and_returned_once() {
    let mut g = gate(dynamic(OpenOrderLimit {
        limit: 2,
        ..OpenOrderLimit::default()
    }));
    open(&mut g, 1, Class::Ordinary);
    open(&mut g, 2, Class::Ordinary);
    let full = Err(RejectReason::OpenOrderLimitExceeded);

    // A partial fill keeps the slot.
    g.on_fill(OrderId(1), 4, 0, 0);
    assert_eq!(probe(&mut g, Class::Ordinary), full);
    // A cancel in flight keeps it too.
    g.mark_pending_cancel(OrderId(2)).unwrap();
    assert_eq!(probe(&mut g, Class::Ordinary), full);
    // The confirmed cancel returns one slot, and a repeated release returns nothing more.
    g.release(OrderId(2));
    g.release(OrderId(2));
    assert_eq!(count(&g), 1);
    // The last fill and its release return the other.
    g.on_fill(OrderId(1), 6, 0, 0);
    g.release(OrderId(1));
    g.release(OrderId(1));
    assert_eq!(count(&g), 0);

    open(&mut g, 3, Class::Ordinary);
    open(&mut g, 4, Class::Ordinary);
    assert_eq!(probe(&mut g, Class::Ordinary), full);
}

#[test]
fn replacement_at_the_limit_keeps_its_slot() {
    let mut g = gate(dynamic(OpenOrderLimit {
        limit: 2,
        protective_threshold: Some(1),
        reserved_slots: 0,
    }));
    open(&mut g, 1, Class::ReduceOnly);
    open(&mut g, 2, Class::Ordinary);
    let hold = resize(
        &mut g,
        2,
        shape(Class::Ordinary, 10),
        shape(Class::Ordinary, 20),
    )
    .unwrap();
    g.commit(hold, OrderId(2));
    // Under a new identifier as well.
    let hold = resize(
        &mut g,
        2,
        shape(Class::Ordinary, 20),
        shape(Class::Ordinary, 5),
    )
    .unwrap();
    g.commit(hold, OrderId(3));
    // Reduce-only to trigger stays in the protective class.
    let hold = resize(
        &mut g,
        1,
        shape(Class::ReduceOnly, 10),
        shape(Class::Trigger, 10),
    )
    .unwrap();
    g.commit(hold, OrderId(1));
    assert_eq!(count(&g), 2);
}

#[test]
fn replacement_that_changes_class_is_checked_again() {
    let mut g = gate(dynamic(OpenOrderLimit {
        limit: 4,
        protective_threshold: Some(3),
        reserved_slots: 1,
    }));
    open(&mut g, 1, Class::Ordinary);
    open(&mut g, 2, Class::Ordinary);
    open(&mut g, 3, Class::Trigger);
    // Two other orders are open and ordinary orders stop at 2.
    let rejected = resize(
        &mut g,
        3,
        shape(Class::Trigger, 10),
        shape(Class::Ordinary, 10),
    );
    assert_eq!(rejected.err(), Some(RejectReason::OpenOrderLimitExceeded));
    // The rejection changed nothing: the order still has its class, and its slot.
    assert_eq!(count(&g), 3);
    // Two others are below the protective threshold.
    let hold = resize(
        &mut g,
        1,
        shape(Class::Ordinary, 10),
        shape(Class::ReduceOnly, 10),
    )
    .unwrap();
    g.commit(hold, OrderId(1));
    assert_eq!(count(&g), 3);
    // With a free slot the first change passes.
    g.release(OrderId(2));
    let hold = resize(
        &mut g,
        3,
        shape(Class::Trigger, 10),
        shape(Class::Ordinary, 10),
    )
    .unwrap();
    g.commit(hold, OrderId(3));
    assert_eq!(count(&g), 2);
}

#[test]
fn class_change_counts_pending_orders() {
    let mut g = gate(dynamic(OpenOrderLimit {
        limit: 5,
        protective_threshold: Some(2),
        reserved_slots: 0,
    }));
    open(&mut g, 1, Class::Ordinary);
    open(&mut g, 2, Class::Ordinary);
    let pending = reserve(&mut g, Class::Ordinary).unwrap();
    let change =
        |g: &mut AdmissionGate| resize(g, 1, shape(Class::Ordinary, 10), shape(Class::Trigger, 10));
    assert_eq!(
        change(&mut g).err(),
        Some(RejectReason::ProtectiveOrderLimitExceeded)
    );
    g.rollback(pending);
    let hold = change(&mut g).unwrap();
    g.rollback(hold);
    assert_eq!(count(&g), 2);
}

#[test]
fn resize_refuses_an_old_shape_with_other_flags() {
    let mut g = gate(ScopeAggregateThresholds::default());
    open(&mut g, 1, Class::Trigger);
    for class in [Class::Ordinary, Class::ReduceOnly] {
        let res = resize(&mut g, 1, shape(class, 10), shape(class, 5));
        assert_eq!(res.err(), Some(RejectReason::InvalidState));
    }
}

#[test]
fn every_scope_applies_its_own_limit() {
    let mut g = gate(dynamic(OpenOrderLimit {
        limit: 10,
        ..OpenOrderLimit::default()
    }));
    g.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Strategy(StrategyId(1)),
            ScopeLimits {
                aggregates: dynamic(OpenOrderLimit {
                    limit: 10,
                    protective_threshold: Some(1),
                    reserved_slots: 0,
                }),
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    open(&mut g, 1, Class::Ordinary);
    assert_eq!(probe(&mut g, Class::Ordinary), Ok(()));
    assert_eq!(
        probe(&mut g, Class::ReduceOnly),
        Err(RejectReason::ProtectiveOrderLimitExceeded)
    );
}

#[test]
fn new_volume_raises_the_limit_of_a_running_gate() {
    let schedule = OpenOrderSchedule {
        base: 1,
        volume_step: 100,
        cap: 3,
    };
    let at = |volume| {
        dynamic(OpenOrderLimit {
            limit: schedule.limit_at(volume).unwrap(),
            ..OpenOrderLimit::default()
        })
    };
    let mut g = gate(at(99));
    open(&mut g, 1, Class::Ordinary);
    assert_eq!(
        probe(&mut g, Class::Ordinary),
        Err(RejectReason::OpenOrderLimitExceeded)
    );
    g.hierarchy_mut()
        .set_scope_limits(
            SCOPE,
            ScopeLimits {
                aggregates: at(100),
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    assert_eq!(probe(&mut g, Class::Ordinary), Ok(()));
}

proptest! {
    /// Random lifecycles against a direct count of the live orders and holds.
    #[test]
    fn random_lifecycles_match_a_direct_count(
        limit in 1_u32..8,
        threshold in proptest::option::of(0_u32..8),
        reserved_slots in 0_u32..3,
        ops in proptest::collection::vec((0_u8..7, 0_usize..8, 0_usize..3), 1..80),
    ) {
        let lim = OpenOrderLimit { limit, protective_threshold: threshold, reserved_slots };
        let protective_stop = threshold.map_or(limit, |t| t.min(limit));
        let ordinary_stop = if reserved_slots == 0 {
            limit
        } else {
            protective_stop.saturating_sub(reserved_slots)
        };
        let expected = |others: usize, class: Class| {
            let n = u32::try_from(others).unwrap();
            if class.is_protective() {
                if n < protective_stop {
                    Ok(())
                } else if protective_stop < limit {
                    Err(RejectReason::ProtectiveOrderLimitExceeded)
                } else {
                    Err(RejectReason::OpenOrderLimitExceeded)
                }
            } else if n >= ordinary_stop {
                Err(RejectReason::OpenOrderLimitExceeded)
            } else {
                Ok(())
            }
        };

        let mut g = gate(dynamic(lim));
        let mut live: Vec<(u64, Class, u64)> = Vec::new();
        let mut holds: Vec<(AdmissionHold, Class)> = Vec::new();
        let mut next_id = 1_u64;
        for (op, pick, class_idx) in ops {
            let class = Class::ALL[class_idx];
            match op {
                0 | 1 => {
                    let want = expected(live.len() + holds.len(), class);
                    match reserve(&mut g, class) {
                        Ok(hold) => {
                            prop_assert_eq!(want, Ok(()));
                            holds.push((hold, class));
                        }
                        Err(reason) => prop_assert_eq!(want, Err(reason)),
                    }
                }
                2 if !holds.is_empty() => {
                    let (hold, class) = holds.swap_remove(pick % holds.len());
                    g.commit(hold, OrderId(next_id));
                    live.push((next_id, class, 10));
                    next_id += 1;
                }
                3 if !holds.is_empty() => {
                    let (hold, _) = holds.swap_remove(pick % holds.len());
                    g.rollback(hold);
                }
                4 if !live.is_empty() => {
                    let (id, _, _) = live.swap_remove(pick % live.len());
                    g.release(OrderId(id));
                    g.release(OrderId(id));
                }
                5 if !live.is_empty() => {
                    let slot = pick % live.len();
                    if live[slot].2 > 1 {
                        g.on_fill(OrderId(live[slot].0), 1, 0, 0);
                        live[slot].2 -= 1;
                    }
                }
                6 if !live.is_empty() => {
                    let slot = pick % live.len();
                    let (id, old_class, qty) = live[slot];
                    let want = if old_class.is_protective() == class.is_protective() {
                        Ok(())
                    } else {
                        expected(live.len() + holds.len() - 1, class)
                    };
                    match resize(&mut g, id, shape(old_class, qty), shape(class, 10)) {
                        Ok(hold) => {
                            prop_assert_eq!(want, Ok(()));
                            g.commit(hold, OrderId(id));
                            live[slot] = (id, class, 10);
                        }
                        Err(reason) => prop_assert_eq!(want, Err(reason)),
                    }
                }
                _ => {}
            }
            prop_assert_eq!(count(&g) as usize, live.len());
        }
        for (hold, _) in holds {
            g.rollback(hold);
        }
        for (id, _, _) in live {
            g.release(OrderId(id));
        }
        prop_assert_eq!(count(&g), 0);
        prop_assert_eq!(g.account_reserved(AccountId(1)), (0, 0));
    }

    /// Without a threshold or reserve, the dynamic limit decides like the fixed one.
    #[test]
    fn plain_dynamic_limit_decides_like_the_fixed_one(
        limit in 0_u32..6,
        classes in proptest::collection::vec(0_usize..3, 1..12),
    ) {
        let mut fixed = gate(ScopeAggregateThresholds {
            max_open_orders: Some(limit),
            ..ScopeAggregateThresholds::default()
        });
        let mut plain = gate(dynamic(OpenOrderLimit { limit, ..OpenOrderLimit::default() }));
        for (id, class_idx) in (1_u64..).zip(classes) {
            let class = Class::ALL[class_idx];
            let (a, b) = (reserve(&mut fixed, class), reserve(&mut plain, class));
            prop_assert_eq!(a.is_ok(), b.is_ok());
            if let (Ok(a), Ok(b)) = (a, b) {
                fixed.commit(a, OrderId(id));
                plain.commit(b, OrderId(id));
            }
        }
    }
}

#[cfg(feature = "serde")]
mod old_data {
    use super::*;
    use serde::Deserialize;
    use serde::de::value::{Error, MapDeserializer, StrDeserializer};
    use serde::de::{IntoDeserializer, Visitor};

    #[derive(Clone, Copy)]
    enum Field {
        None,
        Num(u64),
        Flag(bool),
        Name(&'static str),
    }

    impl<'de> IntoDeserializer<'de, Error> for Field {
        type Deserializer = Self;
        fn into_deserializer(self) -> Self {
            self
        }
    }

    impl<'de> serde::Deserializer<'de> for Field {
        type Error = Error;
        fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
            match self {
                Self::None => visitor.visit_none(),
                Self::Num(n) => visitor.visit_u64(n),
                Self::Flag(b) => visitor.visit_bool(b),
                Self::Name(s) => visitor.visit_enum(StrDeserializer::new(s)),
            }
        }
        fn deserialize_newtype_struct<V: Visitor<'de>>(
            self,
            _: &'static str,
            visitor: V,
        ) -> Result<V::Value, Error> {
            visitor.visit_newtype_struct(self)
        }
        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf
            option unit unit_struct seq tuple tuple_struct map struct enum identifier ignored_any
        }
    }

    fn read<T: for<'de> Deserialize<'de>>(fields: &[(&'static str, Field)]) -> T {
        T::deserialize(MapDeserializer::new(fields.iter().copied())).unwrap()
    }

    #[test]
    fn data_without_the_new_fields_still_loads() {
        let thresholds: ScopeAggregateThresholds = read(&[
            ("max_open_orders", Field::None),
            ("max_position_abs", Field::None),
            ("max_gross_notional", Field::None),
            ("max_net_notional", Field::None),
            ("max_leverage_bps", Field::None),
        ]);
        assert_eq!(thresholds, ScopeAggregateThresholds::default());

        let old_shape: OrderShape = read(&[
            ("side", Field::Name("Buy")),
            ("qty_lots", Field::Num(10)),
            ("limit_price_ticks", Field::Num(100)),
        ]);
        assert_eq!(old_shape, shape(Class::Ordinary, 10));

        let old_order: NewOrderInput = read(&[
            ("instrument_id", Field::Num(1)),
            ("kind", Field::Name("LinearFutureOrPerp")),
            ("side", Field::Name("Buy")),
            ("qty_lots", Field::Num(10)),
            ("limit_price_ticks", Field::Num(100)),
            ("lot_size", Field::Num(1)),
            ("contract_num", Field::Num(1)),
            ("contract_den", Field::Num(1)),
            ("mark_price_ticks", Field::Num(100)),
            ("index_price_ticks", Field::Num(100)),
            ("tick_size", Field::Num(1)),
            ("is_cancel", Field::Flag(false)),
        ]);
        assert_eq!(old_order, order(Class::Ordinary));
    }
}
