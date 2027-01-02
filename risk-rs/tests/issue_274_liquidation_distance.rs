//! Issue #274: minimum distance to liquidation as an admission limit.

mod issue_274_support;

use issue_274_support::*;
use risk_rs::{
    AdmissionEngine, HierarchicalGate, InstrumentId, InstrumentKind, LinearMarginTier,
    LinearTierTable, LiquidationPrice, LiquidationPriceSource, MarginBucket, NewOrderInput,
    OrderId, OrderShape, PoolId, PrivilegedOrigin, RejectReason, RiskError, RiskVerdict, ScopeKey,
    ScopeLimits, ScopeOrderLedger, Side, TimestampNs, ZeroFeeModel,
};

const POOL: MarginBucket = MarginBucket::Pool(PoolId::DEFAULT);
const TOO_CLOSE: Result<(), RejectReason> = Err(RejectReason::LiquidationTooClose);
const UNKNOWN: Result<(), RejectReason> = Err(RejectReason::LiquidationPriceUnknown);
const BEYOND: Result<(), RejectReason> = Err(RejectReason::BeyondLiquidationPrice);

fn at(price: u128) -> Result<LiquidationPrice, RiskError> {
    Ok(LiquidationPrice::At(price))
}

// Acceptance 1.
#[test]
fn without_the_limit_nothing_changes_and_the_source_is_not_called() {
    let source = Scripted::new(|_| at(MARK));
    for isolated in [&[][..], &[1]] {
        let mut host = Host::new(10_000, Some(&source)).cross(2, 5);
        if isolated.is_empty() {
            host = host.cross(1, 5);
        } else {
            host = host.isolate(1, 5, 500);
        }
        let mut gate = gate(isolated, None);
        for side in [Side::Buy, Side::Sell] {
            for qty in [1, 5, 9] {
                assert_eq!(decide(&mut gate, &host, &order(1, side, qty, MARK)), Ok(()));
            }
        }
        assert_eq!(host.source_reads.get(), 0);
    }
    assert!(source.take().is_empty());
}

// Acceptance 2. The limit is 10 % of a mark of 1000: 900 for longs and 1100 for shorts.
#[test]
fn one_tick_at_each_side_of_the_limit() {
    for isolated in [false, true] {
        for (side, sign, pass, fail) in [(Side::Buy, 1, 900, 901), (Side::Sell, -1, 1_100, 1_099)] {
            for held in [0, 4] {
                for (price, expected) in [(pass, Ok(())), (fail, TOO_CLOSE)] {
                    let source = Scripted::new(move |_| at(price));
                    let host = Host::new(10_000, Some(&source));
                    let (host, mut gate) = if isolated {
                        (
                            host.isolate(1, sign * held, 100 * i128::from(held)),
                            gate(&[1], Some(1_000)),
                        )
                    } else {
                        (host.cross(1, sign * held), gate(&[], Some(1_000)))
                    };
                    let result = decide(&mut gate, &host, &order(1, side, 2, MARK));
                    assert_eq!(
                        result, expected,
                        "isolated {isolated} {side:?} {held} {price}"
                    );
                    let calls = source.take();
                    let bucket = if isolated {
                        MarginBucket::Isolated(InstrumentId(1))
                    } else {
                        POOL
                    };
                    assert!(calls.iter().all(|c| c.bucket == bucket && c.target == 1));
                    if result.is_ok() {
                        assert_eq!(calls.last().unwrap().lots, sign * (held + 2));
                    }
                }
            }
        }
    }
}

// Acceptance 3.
#[test]
fn a_position_that_cannot_be_liquidated_passes_and_an_unknown_price_does_not() {
    let never = Scripted::new(|_| Ok(LiquidationPrice::NotLiquidatable));
    let unknown = Scripted::new(|_| Ok(LiquidationPrice::Unknown));
    let fails = Scripted::new(|_| Err(RiskError::ArithmeticOverflow));
    let sources: [(Option<&dyn LiquidationPriceSource>, _); 4] = [
        (Some(&never), Ok(())),
        (Some(&unknown), UNKNOWN),
        (Some(&fails), UNKNOWN),
        (None, UNKNOWN),
    ];
    for (source, expected) in sources {
        let cross = Host::new(10_000, source).cross(1, 5);
        let isolated = Host::new(10_000, source).isolate(1, 5, 500);
        for (host, modes) in [(cross, &[][..]), (isolated, &[1])] {
            let mut gate = gate(modes, Some(1_000));
            // More of the same side, and a flip.
            for ord in [order(1, Side::Buy, 1, MARK), order(1, Side::Sell, 9, MARK)] {
                assert_eq!(decide(&mut gate, &host, &ord), expected);
            }
            // A reduction does not depend on the price.
            assert_eq!(
                decide(&mut gate, &host, &order(1, Side::Sell, 2, MARK)),
                Ok(())
            );
        }
    }
}

// Acceptance 5.
#[test]
fn a_position_beyond_its_liquidation_price_never_passes() {
    for (held, price) in [(5, 1_001), (-5, 999)] {
        let source = Scripted::new(move |_| at(price));
        let (adds, closes) = if held > 0 {
            (Side::Buy, Side::Sell)
        } else {
            (Side::Sell, Side::Buy)
        };
        let cross = Host::new(10_000, Some(&source)).cross(1, held);
        let isolated = Host::new(10_000, Some(&source)).isolate(1, held, 500);
        for (host, modes) in [(cross, &[][..]), (isolated, &[1])] {
            // Zero only asks that no position is beyond its price.
            for limit in [0, 1_000] {
                let mut gate = gate(modes, Some(limit));
                for ord in [order(1, adds, 1, MARK), order(1, closes, 2, MARK)] {
                    assert_eq!(decide(&mut gate, &host, &ord), BEYOND);
                }
            }
        }
    }
    // At the mark the distance is zero, which is not beyond.
    let source = Scripted::new(|_| at(MARK));
    let host = Host::new(10_000, Some(&source)).cross(1, 5);
    let buy = order(1, Side::Buy, 1, MARK);
    assert_eq!(decide(&mut gate(&[], Some(0)), &host, &buy), Ok(()));
    assert_eq!(decide(&mut gate(&[], Some(1)), &host, &buy), TOO_CLOSE);
}

#[test]
fn a_privileged_order_closes_a_position_beyond_its_liquidation_price() {
    let source = Scripted::new(|_| at(MARK + 1));
    let host = Host::new(10_000, Some(&source)).cross(1, 5);
    let (mut gate, cap) = risk_rs::AdmissionGate::new(
        risk_rs::AdmissionGateConfig::default(),
        LinearTierTable::flat(1_000, 500, 1).unwrap(),
    )
    .unwrap();
    set_limit(&mut gate, ScopeKey::Global, Some(1_000));
    let hold = gate.evaluate_privileged(
        &cap.unwrap(),
        PrivilegedOrigin::LiquidationCloseout,
        &ctx(1),
        &order(1, Side::Sell, 5, MARK),
        &host,
        &ZeroFeeModel,
    );
    gate.rollback(hold.unwrap());
    assert!(source.take().is_empty());
}

// Acceptance 6, cross. A full fill of this sale leaves nothing to liquidate. If one lot stays, it
// has the loss of the other nine and only 50 to cover a fall.
#[test]
fn a_partial_fill_worse_than_the_full_fill_in_cross() {
    let source = Additive::flat(0);
    let host = Host::new(2_750, Some(&source)).cross(1, 10);
    assert_eq!(
        source.price(2_750, &[(1, 10)], 0),
        LiquidationPrice::At(725)
    );
    assert_eq!(source.price(50, &[(1, 1)], 0), LiquidationPrice::At(950));
    let sale = order(1, Side::Sell, 10, 700);
    assert_eq!(decide(&mut gate(&[], Some(500)), &host, &sale), Ok(()));
    assert_eq!(decide(&mut gate(&[], Some(501)), &host, &sale), TOO_CLOSE);
    // At the mark no partial fill costs anything.
    let at_mark = order(1, Side::Sell, 10, MARK);
    assert_eq!(decide(&mut gate(&[], Some(501)), &host, &at_mark), Ok(()));
}

// A flip is worst when nothing is filled.
#[test]
fn an_unfilled_flip_keeps_the_previous_position() {
    let source = Additive::flat(500);
    let sale = order(1, Side::Sell, 15, 950);
    let host = Host::new(1_850, Some(&source)).cross(1, 10);
    assert_eq!(
        source.price(1_100, &[(1, -5)], 0),
        LiquidationPrice::At(1_161)
    );
    assert_eq!(
        source.price(1_850, &[(1, 10)], 0),
        LiquidationPrice::At(858)
    );
    assert_eq!(decide(&mut gate(&[], Some(1_420)), &host, &sale), Ok(()));
    assert_eq!(decide(&mut gate(&[], Some(1_421)), &host, &sale), TOO_CLOSE);
}

// Acceptance 6, isolated: 20 % away before, 27 % after the whole order, 15 % after its first lot,
// because the lots above a notional of 2000 bring three times more margin.
#[test]
fn a_partial_fill_worse_than_the_full_fill_in_isolated() {
    let source = Additive::flat(0);
    let tier = |floor_notional, im_bps| LinearMarginTier {
        floor_notional,
        im_bps,
        mm_bps: 10,
    };
    let table = LinearTierTable::new(vec![tier(0, 1_000), tier(2_000, 3_000)], 1).unwrap();
    assert_eq!(source.price(200, &[(1, 1)], 0), LiquidationPrice::At(800));
    assert_eq!(
        source.price(3_000, &[(1, 11)], 0),
        LiquidationPrice::At(728)
    );
    assert_eq!(source.price(300, &[(1, 2)], 0), LiquidationPrice::At(850));
    let host = Host::new(10_000, Some(&source)).isolate(1, 1, 200);
    let buy = order(1, Side::Buy, 10, MARK);
    let decide_at = |bps| decide(&mut gate_with(table.clone(), &[1], Some(bps)), &host, &buy);
    assert_eq!(decide_at(1_500), Ok(()));
    assert_eq!(decide_at(1_501), TOO_CLOSE);
}

// Acceptance 7: 10 lots are in the second tier at the mark and in the first one at the
// liquidation price, where the rate is half.
#[test]
fn a_liquidation_price_in_another_maintenance_tier() {
    let tiered = Additive(vec![(0, 500), (5_000, 1_000)]);
    let top_rate = Additive::flat(1_000);
    let positions = [(1, 10)];
    assert_eq!(
        tiered.price(5_500, &positions, 0),
        LiquidationPrice::At(474)
    );
    assert_eq!(
        top_rate.price(5_500, &positions, 0),
        LiquidationPrice::At(500)
    );
    let buy = order(1, Side::Buy, 2, MARK);
    let host = |source| Host::new(5_500, Some(source)).cross(1, 8);
    assert_eq!(
        decide(&mut gate(&[], Some(5_260)), &host(&tiered), &buy),
        Ok(())
    );
    assert_eq!(
        decide(&mut gate(&[], Some(5_261)), &host(&tiered), &buy),
        TOO_CLOSE
    );
    assert_eq!(
        decide(&mut gate(&[], Some(5_260)), &host(&top_rate), &buy),
        TOO_CLOSE
    );
}

// 10 lots and 550 are 0.5 % away. The maintenance that a sold lot frees pays for a small loss.
#[test]
fn a_reduction_passes_below_the_limit_only_if_it_does_not_shorten_the_distance() {
    let source = Additive::flat(500);
    let host = Host::new(550, Some(&source)).cross(1, 10);
    assert_eq!(source.price(550, &[(1, 10)], 0), LiquidationPrice::At(995));
    let mut gate = gate(&[], Some(1_000));
    for (price, expected) in [
        (MARK, Ok(())),
        (975, Ok(())),
        (940, TOO_CLOSE),
        (900, BEYOND),
    ] {
        assert_eq!(
            decide(&mut gate, &host, &order(1, Side::Sell, 2, price)),
            expected
        );
    }
}

#[test]
fn a_reduction_is_compared_with_the_state_before_it() {
    let source = Scripted::new(|_| at(990));
    let sale = order(1, Side::Sell, 2, 980);
    let call = |bucket, lots, collateral, order_cost, resting| Call {
        bucket,
        target: 1,
        lots,
        collateral,
        order_cost,
        positions: vec![(1, lots)],
        resting,
    };
    let host = Host::new(5_000, Some(&source)).cross(1, 10);
    assert_eq!(decide(&mut gate(&[], Some(1_000)), &host, &sale), Ok(()));
    assert_eq!(
        source.take(),
        [call(POOL, 8, 4_960, 40, 1), call(POOL, 10, 5_000, 0, 0)]
    );
    // Two of ten lots release a fifth of the balance, which pays for the loss.
    let bucket = MarginBucket::Isolated(InstrumentId(1));
    let host = Host::new(5_000, Some(&source)).isolate(1, 10, 2_000);
    assert_eq!(decide(&mut gate(&[1], Some(1_000)), &host, &sale), Ok(()));
    assert_eq!(
        source.take(),
        [call(bucket, 8, 1_600, 40, 1), call(bucket, 10, 2_000, 0, 0)]
    );
    // A loss above the released part is taken from what stays.
    let host = Host::new(5_000, Some(&source)).isolate(1, 10, 100);
    assert_eq!(decide(&mut gate(&[1], Some(1_000)), &host, &sale), Ok(()));
    assert_eq!(source.take()[0], call(bucket, 8, 60, 40, 1));
}

// The order would leave one lot 54 % away, but the position is already lost.
#[test]
fn an_order_does_not_bring_back_a_position_beyond_its_liquidation_price() {
    let source = Additive::flat(500);
    let host = Host::new(480, Some(&source)).cross(1, 10);
    assert_eq!(
        source.price(480, &[(1, 10)], 0),
        LiquidationPrice::At(1_003)
    );
    assert_eq!(
        decide(
            &mut gate(&[], Some(1_000)),
            &host,
            &order(1, Side::Sell, 9, MARK)
        ),
        BEYOND
    );
}

// The maintenance of the four lots of 1 is 200: closing them for more than that hurts 2.
#[test]
fn a_reduction_must_not_shorten_the_distance_of_another_position() {
    let source = Additive::flat(500);
    let host = Host::new(600, Some(&source)).cross(1, 4).cross(2, 4);
    let mut gate = gate(&[], Some(1_000));
    assert_eq!(
        decide(&mut gate, &host, &order(1, Side::Sell, 4, 950)),
        Ok(())
    );
    assert_eq!(
        decide(&mut gate, &host, &order(1, Side::Sell, 4, 949)),
        TOO_CLOSE
    );
}

// A far resting sale could leave the position beyond its price by itself. The user can still
// reduce by hand.
#[test]
fn resting_orders_alone_do_not_block_a_reduction() {
    let source = Additive::flat(500);
    let host = Host::new(3_000, Some(&source)).cross(1, 10);
    let mut gate = gate(&[], None);
    place(&mut gate, &host, 1, &order(1, Side::Sell, 5, 400));
    set_limit(&mut gate, ScopeKey::Global, Some(4_000));
    assert_eq!(
        decide(&mut gate, &host, &order(1, Side::Sell, 2, MARK)),
        Ok(())
    );
}

#[test]
fn every_position_of_the_pool_is_checked_with_the_resting_orders_and_holds() {
    let far = Scripted::new(|q| {
        at(if q.positions[q.target].position_lots > 0 {
            500
        } else {
            1_500
        })
    });
    let host = Host::new(50_000, Some(&far)).cross(2, 1).cross(3, -2);
    let mut gate = gate(&[], Some(1_000));
    place(&mut gate, &host, 1, &order(1, Side::Buy, 5, 1_010));
    let hold = reserve(&mut gate, &host, &order(3, Side::Sell, 1, 990)).unwrap();
    far.take();
    decide(&mut gate, &host, &order(2, Side::Buy, 1, MARK)).unwrap();
    gate.rollback(hold);
    // One call for each position, also for the one that only exists if the resting order fills.
    // Every state has the same lots and the costs of 50 and 10.
    let calls = far.take();
    assert_eq!(
        calls.iter().map(|c| c.target).collect::<Vec<_>>(),
        [2, 3, 1]
    );
    for call in &calls {
        assert_eq!(call.bucket, POOL);
        assert_eq!(call.positions, [(2, 2), (3, -3), (1, 5)]);
        assert_eq!(
            (call.collateral, call.order_cost, call.resting),
            (49_940, 60, 3)
        );
    }

    // Another position of the pool can be the one that is too close.
    let source = Scripted::new(|q| {
        at(if q.positions[q.target].instrument_id.0 == 2 {
            901
        } else {
            500
        })
    });
    let host = Host::new(50_000, Some(&source)).cross(1, 1).cross(2, 1);
    assert_eq!(
        decide(&mut gate_of_one(), &host, &order(1, Side::Buy, 1, MARK)),
        TOO_CLOSE
    );
}

fn gate_of_one() -> risk_rs::AdmissionGate {
    gate(&[], Some(1_000))
}

#[test]
fn orders_that_can_flip_a_position_are_checked_on_both_sides() {
    let source = Scripted::new(|q| {
        at(if q.positions[q.target].position_lots > 0 {
            500
        } else {
            1_500
        })
    });
    let host = Host::new(50_000, Some(&source)).cross(1, 3);
    decide(
        &mut gate(&[], Some(1_000)),
        &host,
        &order(1, Side::Sell, 8, MARK),
    )
    .unwrap();
    let lots: Vec<_> = source.take().iter().map(|c| c.lots).collect();
    assert_eq!(lots, [3, -5]);
}

// Opening 5 isolated lots takes 500 of the pool, and the position left there gets closer.
#[test]
fn an_isolated_order_also_checks_the_pool_that_pays_its_margin() {
    let source = Scripted::new(|q| match q.bucket {
        MarginBucket::Isolated(_) => Ok(LiquidationPrice::NotLiquidatable),
        MarginBucket::Pool(_) => at(1_000 - u128::try_from(q.collateral_quanta / 10).unwrap()),
    });
    let host = Host::new(2_000, Some(&source))
        .cross(2, 10)
        .isolate(1, 0, 0);
    let buy = order(1, Side::Buy, 5, MARK);
    assert_eq!(decide(&mut gate(&[1], Some(1_500)), &host, &buy), Ok(()));
    let calls = source.take();
    assert_eq!(calls.len(), 2);
    assert_eq!((calls[0].lots, calls[0].collateral), (5, 500));
    assert_eq!((calls[1].target, calls[1].collateral), (2, 1_500));
    assert_eq!(decide(&mut gate(&[1], Some(1_501)), &host, &buy), TOO_CLOSE);
    source.take();

    // A reduction takes nothing from the pool.
    let host = Host::new(2_000, Some(&source))
        .cross(2, 10)
        .isolate(1, 5, 500);
    decide(
        &mut gate(&[1], Some(1_900)),
        &host,
        &order(1, Side::Sell, 5, 950),
    )
    .unwrap();
    assert!(source.take().iter().all(|c| c.target == 1));
}

#[test]
fn a_spot_order_changes_the_collateral_of_the_positions() {
    let source = Scripted::new(|q| at(1_000 - u128::try_from(q.collateral_quanta / 10).unwrap()));
    let mut host = Host::new(2_000, Some(&source)).cross(2, 10);
    host.base = 5;
    let spot = |side, price| NewOrderInput {
        kind: InstrumentKind::Spot,
        ..order(9, side, 1, price)
    };
    let buy = spot(Side::Buy, 1_000);
    assert_eq!(decide(&mut gate(&[], Some(1_000)), &host, &buy), Ok(()));
    assert_eq!(decide(&mut gate(&[], Some(1_001)), &host, &buy), TOO_CLOSE);
    // Below the limit, a sale passes if it costs nothing.
    let mut gate = gate(&[], Some(3_000));
    assert_eq!(decide(&mut gate, &host, &spot(Side::Sell, 1_000)), Ok(()));
    assert_eq!(decide(&mut gate, &host, &spot(Side::Sell, 980)), TOO_CLOSE);
}

#[test]
fn fees_are_part_of_the_cost_in_both_treatments() {
    for fee_treatment in [
        risk_rs::FeeTreatment::RestingFeesIncluded,
        risk_rs::FeeTreatment::Adr0014,
    ] {
        let source = Scripted::new(|_| at(500));
        let host = Host::new(50_000, Some(&source)).cross(1, 1);
        let config = risk_rs::AdmissionGateConfig {
            fee_treatment,
            ..risk_rs::AdmissionGateConfig::default()
        };
        let table = LinearTierTable::flat(1_000, 500, 1).unwrap();
        let mut gate = risk_rs::AdmissionGate::new(config, table).unwrap().0;
        set_limit(&mut gate, ScopeKey::Global, Some(1_000));
        // Ten of distance and two of fee per lot.
        let hold = reserve_with_fee(&mut gate, &host, &order(1, Side::Buy, 2, 1_010), 10);
        gate.rollback(hold.unwrap());
        assert_eq!(source.take()[0].order_cost, 24);
    }
}

#[test]
fn a_rejected_order_changes_nothing() {
    let source = Scripted::new(|q| {
        at(if q.positions[q.target].position_lots > 7 {
            950
        } else {
            500
        })
    });
    for isolated in [false, true] {
        let host = Host::new(50_000, Some(&source)).cross(2, 1);
        let (host, mut gate) = if isolated {
            (host.isolate(1, 2, 200), gate(&[1], Some(1_000)))
        } else {
            (host.cross(1, 2), gate(&[], Some(1_000)))
        };
        place(&mut gate, &host, 1, &order(1, Side::Buy, 3, 1_010));
        let state = |gate: &risk_rs::AdmissionGate| {
            (
                gate.account_reserved(ACCT),
                gate.isolated_reserved(ACCT, InstrumentId(1)),
                gate.order_booking_stats(OrderId(1)),
                gate.scope_orders().open_orders(ScopeKey::Global),
            )
        };
        let before = state(&gate);
        assert_eq!(
            decide(&mut gate, &host, &order(1, Side::Buy, 3, 1_010)),
            TOO_CLOSE
        );
        assert_eq!(state(&gate), before);

        // The replaced order leaves the state and its new size comes in: 2 + 5 passes, 2 + 6 not.
        let shape = |qty_lots| OrderShape {
            side: Side::Buy,
            qty_lots,
            limit_price_ticks: 1_010,
            reduce_only: false,
            trigger: false,
        };
        let resize = |gate: &mut risk_rs::AdmissionGate, qty| {
            gate.resize(
                &ctx(1),
                OrderId(1),
                &shape(3),
                &shape(qty),
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .map(|hold| gate.rollback(hold))
        };
        assert_eq!(resize(&mut gate, 6), TOO_CLOSE);
        assert_eq!(state(&gate), before);
        assert_eq!(resize(&mut gate, 5), Ok(()));
        assert_eq!(state(&gate), before);
        assert_eq!(
            decide(&mut gate, &host, &order(1, Side::Buy, 2, 1_010)),
            Ok(())
        );
    }
}

#[test]
fn a_known_positions_version_gives_the_same_decision() {
    let source = Additive::flat(500);
    let host = Host::new(3_000, Some(&source)).cross(1, 4).cross(2, -6);
    for bps in (0..4_000).step_by(100) {
        let mut plain = gate(&[], Some(bps));
        let mut versioned = gate(&[], Some(bps));
        for ord in [
            order(1, Side::Buy, 1, 1_005),
            order(1, Side::Sell, 2, 995),
            order(2, Side::Sell, 3, 1_000),
            order(2, Side::Buy, 9, 1_001),
        ] {
            for _ in 0..2 {
                let hold = versioned.reserve_with_positions_version(
                    &ctx(ord.instrument_id.0),
                    &ord,
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(1),
                    7,
                );
                let result = hold.map(|hold| versioned.rollback(hold));
                assert_eq!(result, decide(&mut plain, &host, &ord), "{bps} {ord:?}");
            }
        }
    }
}

#[test]
fn the_largest_distance_of_the_hierarchy_applies() {
    let source = Scripted::new(|_| at(901));
    let host = Host::new(10_000, Some(&source)).cross(1, 1);
    let buy = order(1, Side::Buy, 1, MARK);
    let scopes = ctx(1).scope_chain();
    for strict in 0..scopes.len() {
        let mut gate = gate(&[], None);
        for (i, scope) in scopes.into_iter().enumerate() {
            set_limit(&mut gate, scope, Some(if i == strict { 1_000 } else { 0 }));
        }
        assert_eq!(decide(&mut gate, &host, &buy), TOO_CLOSE);
        assert_eq!(decide(&mut gate.clone(), &host, &buy), TOO_CLOSE);
        set_limit(&mut gate, scopes[strict], Some(990));
        assert_eq!(decide(&mut gate, &host, &buy), Ok(()));
        set_limit(&mut gate, scopes[strict], None);
        assert_eq!(decide(&mut gate, &host, &buy), Ok(()));
    }
}

// HierarchicalGate has no liquidation prices, so it cannot let an order that adds risk through.
#[test]
fn the_hierarchical_gate_alone_fails_closed() {
    let mut gate = HierarchicalGate::new();
    gate.set_scope_limits(
        ScopeKey::Global,
        ScopeLimits {
            min_liquidation_distance_bps: Some(100),
            ..ScopeLimits::default()
        },
    )
    .unwrap();
    let host = Host::new(0, None);
    let orders = ScopeOrderLedger::new();
    let rule = gate.compile_rule(&ctx(1));
    for (side, expected) in [
        (
            Side::Buy,
            RiskVerdict::Rejected(RejectReason::LiquidationPriceUnknown),
        ),
        (Side::Sell, RiskVerdict::Approved),
    ] {
        let ord = order(1, side, 1, MARK);
        let now = TimestampNs(1);
        assert_eq!(
            gate.evaluate(&ctx(1), &ord, 5, 0, &host, &orders, None, now),
            expected
        );
        let compiled =
            gate.evaluate_compiled(&rule, &ctx(1), &ord, 5, 0, &host, &orders, None, now, false);
        assert_eq!(compiled, expected);
        // The caller of this one makes the check.
        let verdict = gate.evaluate_compiled_with_replaced(
            &ctx(1),
            &rule,
            &ord,
            5,
            0,
            &host,
            &orders,
            None,
            now,
            None,
        );
        assert_eq!(verdict, RiskVerdict::Approved);
    }
}

#[cfg(feature = "serde")]
#[test]
fn limits_saved_before_this_version_have_no_distance() {
    let limits = ScopeLimits {
        min_liquidation_distance_bps: Some(250),
        ..ScopeLimits::default()
    };
    let mut json = serde_json::to_value(limits).unwrap();
    assert_eq!(
        serde_json::from_value::<ScopeLimits>(json.clone()).unwrap(),
        limits
    );
    json.as_object_mut()
        .unwrap()
        .remove("min_liquidation_distance_bps");
    assert_eq!(
        serde_json::from_value::<ScopeLimits>(json).unwrap(),
        ScopeLimits::default()
    );
}
