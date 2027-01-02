//! Issue #275 with #274 and #278: the funding reserve next to the minimum distance to liquidation
//! and the auto-deleveraging indicator.

mod issue_274_support;

use issue_274_support::*;
use risk_rs::{
    AccountExposureView, AdlExposure, AdlFormula, AdlMonitor, AdlMonitorConfig, AdlThreshold,
    AdlThresholds, AdmissionEngine, AdmissionGate, FundingData, FundingRate, InstrumentId,
    IsolatedFill, LiquidationPrice, MarginBucket, MarginOracle, NewOrderInput, PoolId,
    ReferenceQuote, RejectReason, Side, TimedPrice, TimestampNs, ZeroFeeModel,
};

const ONE: InstrumentId = InstrumentId(1);
const POOL: MarginBucket = MarginBucket::Pool(PoolId::DEFAULT);
/// Ten per cent of the mark.
const IM: i128 = 100;
/// Three payments of one per cent of the index, which is twice the mark.
const RESERVE: i128 = 60;
/// Time of the data of the tests.
const NOW: u64 = 1_000;

fn decide_at(
    gate: &mut AdmissionGate,
    host: &Host<'_>,
    ord: &NewOrderInput,
    oracle: Option<&dyn MarginOracle>,
    quote: Option<&ReferenceQuote>,
    now: u64,
) -> Result<(), RejectReason> {
    gate.reserve(
        &ctx(ord.instrument_id.0),
        ord,
        host,
        host,
        &ZeroFeeModel,
        oracle,
        quote,
        TimestampNs(now),
    )
    .map(|hold| gate.rollback(hold))
}

/// Runs `check` without an oracle and, if the build has one, with it.
fn on_both_paths(check: impl Fn(Option<&dyn MarginOracle>)) {
    check(None);
    #[cfg(feature = "margin")]
    {
        let table = risk_rs::LinearTierTable::flat(1_000, 500, 1).unwrap();
        let oracle = risk_rs::MarginRsOracle::from_tier_table(
            &table,
            0,
            risk_rs::FillSubsetSemantics::default(),
        )
        .unwrap();
        check(Some(&oracle));
    }
}

/// What the gate asks for is what the fills move from the pool to the position.
#[test]
fn the_pool_loses_the_reserve_that_the_isolated_position_gains() {
    on_both_paths(|oracle| {
        // (lots held, side and lots of the order, lots after it, lots that take from the pool)
        for (held, side, qty, after, opened) in [
            (4, Side::Buy, 2, 6, 2),
            (0, Side::Buy, 3, 3, 3),
            (-2, Side::Buy, 5, 3, 3),
            (-4, Side::Sell, 2, -6, 2),
            (2, Side::Sell, 5, -3, 3),
        ] {
            let source = on_far_prices();
            let balance = if held == 0 { 0 } else { 1_000 };
            let host = Host::new(10_000, Some(&source))
                .isolate(1, held, balance)
                .cross(2, 5);
            let mut gate = gate(&[1], Some(1_000));
            set_funding(&mut gate, 1, 100, NOW);
            let ord = order(1, side, qty, MARK);
            assert_eq!(decide_at(&mut gate, &host, &ord, oracle, None, NOW), Ok(()));

            // Only longs pay.
            let moved = opened * if after > 0 { IM + RESERVE } else { IM };
            let settled = gate
                .settle_isolated_fill(ACCT, &fill(side, qty, held, balance))
                .unwrap();
            assert_eq!(settled.from_pool_quanta, moved, "{held} {side:?}");

            let calls = source.take();
            let own = calls
                .iter()
                .find(|c| c.bucket == MarginBucket::Isolated(ONE) && c.lots == after)
                .unwrap();
            let kept = if held.signum() * after.signum() > 0 {
                balance
            } else {
                0
            };
            assert_eq!(own.collateral, kept + moved, "{held} {side:?}");
            assert_eq!(settled.margin_quanta, own.collateral, "{held} {side:?}");
            let pool = calls.iter().find(|c| c.bucket == POOL).unwrap();
            // A flip away from the side that pays still counts the reserve of the position, in case
            // nothing is filled: the pool is asked for less than it will have.
            let unfilled = if held > 0 && after < 0 {
                2 * RESERVE
            } else {
                0
            };
            assert_eq!(
                pool.collateral,
                10_000 - moved - unfilled,
                "{held} {side:?}"
            );
        }
    });
}

fn on_far_prices()
-> Scripted<impl Fn(&risk_rs::LiquidationQuery<'_>) -> Result<LiquidationPrice, risk_rs::RiskError>>
{
    Scripted::new(|_| Ok(LiquidationPrice::NotLiquidatable))
}

fn fill(side: Side, qty: u64, held: i64, balance: i128) -> IsolatedFill {
    IsolatedFill {
        instrument_id: ONE,
        side,
        qty_lots: qty,
        price_ticks: MARK,
        mark_price_ticks: MARK,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        position_lots: held,
        margin_quanta: balance,
        realized_pnl_quanta: 0,
        fee_quanta: 0,
    }
}

/// The reserve of the orders of another isolated instrument has also left the pool.
#[test]
fn the_pool_also_loses_the_reserve_of_other_isolated_instruments() {
    on_both_paths(|oracle| {
        let source = on_far_prices();
        let host = Host::new(10_000, Some(&source))
            .isolate(1, 0, 0)
            .isolate(3, 0, 0)
            .cross(2, 5);
        let mut gate = gate(&[1, 3], None);
        place(&mut gate, &host, 1, &order(3, Side::Buy, 2, MARK));
        set_limit(&mut gate, risk_rs::ScopeKey::Global, Some(1_000));
        for instrument in [1, 3] {
            set_funding(&mut gate, instrument, 100, NOW);
        }
        let ord = order(1, Side::Buy, 1, MARK);
        assert_eq!(decide_at(&mut gate, &host, &ord, oracle, None, NOW), Ok(()));
        let calls = source.take();
        let pool = calls.iter().find(|c| c.bucket == POOL).unwrap();
        assert_eq!(pool.collateral, 10_000 - 3 * (IM + RESERVE));
    });
}

/// Ten lots with 550 are 0.5 % away from liquidation, below the minimum.
#[test]
fn a_reduction_with_an_old_rate_passes_below_the_minimum_distance() {
    on_both_paths(|oracle| {
        let source = Additive::flat(500);
        for (host, modes) in [
            (Host::new(550, Some(&source)).cross(1, 10), &[][..]),
            (Host::new(5_000, Some(&source)).isolate(1, 10, 550), &[1]),
        ] {
            let mut with = gate(modes, Some(1_000));
            set_funding(&mut with, 1, 100, NOW);
            let mut without = gate(modes, Some(1_000));
            // Only the second sale makes the distance shorter.
            for (price, passes) in [(MARK, true), (940, false)] {
                let sale = order(1, Side::Sell, 2, price);
                let expected = decide_at(&mut without, &host, &sale, oracle, None, NOW);
                assert_eq!(expected.is_ok(), passes);
                if oracle.is_none() && !passes {
                    assert_eq!(expected, Err(RejectReason::LiquidationTooClose));
                }
                for now in [NOW, NOW + 11, NOW - 1] {
                    let result = decide_at(&mut with, &host, &sale, oracle, None, now);
                    assert_eq!(result, expected, "{modes:?} {price} {now}");
                }
            }
        }
    });
}

/// A resting order brings a reserve that does not fit: the sale does not depend on it.
#[test]
fn a_reduction_passes_when_the_reserve_does_not_fit() {
    on_both_paths(|oracle| {
        let source = Additive::flat(500);
        let host = Host::new(1_000_000, Some(&source)).isolate(1, 10, 5_000);
        let mut gate = gate(&[1], None);
        place(&mut gate, &host, 1, &order(1, Side::Buy, 5, MARK));
        set_limit(&mut gate, risk_rs::ScopeKey::Global, Some(1_000));
        set_funding(&mut gate, 1, 100, NOW);
        let huge = FundingData {
            index_price: TimedPrice {
                price_ticks: u128::MAX / 12,
                timestamp: TimestampNs(NOW),
            },
            ..gate.funding().data(ONE).unwrap()
        };
        gate.update_funding(ONE, huge).unwrap();
        let mut at = |side| {
            decide_at(
                &mut gate,
                &host,
                &order(1, side, 2, MARK),
                oracle,
                None,
                NOW,
            )
        };
        assert_eq!(at(Side::Sell), Ok(()));
        assert_eq!(at(Side::Buy), Err(RejectReason::ArithmeticOverflow));
    });
}

#[test]
fn a_rejection_by_one_limit_leaves_nothing_for_the_other() {
    on_both_paths(|oracle| {
        let source = Scripted::new(|_| Ok(LiquidationPrice::At(950)));
        for (host, modes) in [
            (Host::new(10_000, Some(&source)).cross(1, 5), &[][..]),
            (Host::new(10_000, Some(&source)).isolate(1, 5, 2_000), &[1]),
        ] {
            let build = |bps| {
                let mut gate = gate(modes, Some(bps));
                set_funding(&mut gate, 1, 100, NOW);
                gate
            };
            let ord = order(1, Side::Buy, 2, MARK);
            let state = |gate: &AdmissionGate| {
                (
                    gate.funding().clone(),
                    gate.account_reserved(ACCT),
                    gate.isolated_reserved(ACCT, ONE),
                )
            };
            let mut gate = build(1_000);
            let clean = state(&gate);

            // An old rate rejects first, and the source is not asked.
            source.take();
            assert_eq!(
                decide_at(&mut gate, &host, &ord, oracle, None, NOW + 11),
                Err(RejectReason::StaleFundingRate)
            );
            assert!(source.take().is_empty());
            assert_eq!(state(&gate), clean);
            // The distance rejects with the reserve already computed.
            assert_eq!(
                decide_at(&mut gate, &host, &ord, oracle, None, NOW),
                Err(RejectReason::LiquidationTooClose)
            );
            assert_eq!(state(&gate), clean);

            // Without that limit, the gate asks and decides like a new one.
            set_limit(&mut gate, risk_rs::ScopeKey::Global, Some(500));
            let mut new = build(500);
            for short in [true, false] {
                let needed = if modes.is_empty() {
                    7 * (IM + RESERVE)
                } else {
                    2 * (IM + RESERVE)
                };
                let host = Host {
                    collateral: needed - i128::from(short),
                    cross: host.cross.clone(),
                    isolated: host.isolated.clone(),
                    ..Host::new(0, Some(&source))
                };
                source.take();
                let result = decide_at(&mut gate, &host, &ord, oracle, None, NOW);
                let calls = source.take();
                assert_eq!(
                    result,
                    if short {
                        Err(RejectReason::InsufficientCollateral)
                    } else {
                        Ok(())
                    }
                );
                assert_eq!(result, decide_at(&mut new, &host, &ord, oracle, None, NOW));
                assert_eq!(calls, source.take());
            }
        }
    });
}

/// The index price is market data: a rejected order can bring a newer one, and nothing else.
#[test]
fn a_rejected_order_only_updates_the_index_price() {
    let source = Scripted::new(|_| Ok(LiquidationPrice::At(950)));
    let host = Host::new(10_000, Some(&source)).cross(1, 5);
    let mut gate = gate(&[], Some(1_000));
    set_funding(&mut gate, 1, 100, NOW);
    let price = TimedPrice {
        price_ticks: 3_000,
        timestamp: TimestampNs(NOW + 1),
    };
    let quote = ReferenceQuote {
        index_ticks: MARK,
        mark_ticks: None,
        best_bid_ticks: None,
        best_ask_ticks: None,
        timestamp: TimestampNs(NOW + 1),
        oracle_price: Some(price),
        mark_price: None,
    };
    let expected = FundingData {
        index_price: price,
        ..gate.funding().data(ONE).unwrap()
    };
    let buy = order(1, Side::Buy, 2, MARK);
    assert_eq!(
        decide_at(&mut gate, &host, &buy, None, Some(&quote), NOW + 1),
        Err(RejectReason::LiquidationTooClose)
    );
    assert_eq!(gate.funding().data(ONE), Some(expected));
}

/// The indicator divides by the account value, which the reserve does not touch.
#[test]
fn the_reserve_changes_the_free_margin_and_not_the_account_value() {
    on_both_paths(|oracle| {
        for (host, modes, bucket) in [
            (Host::new(4_000, None).cross(1, 10), &[][..], POOL),
            (
                Host::new(9_000, None).isolate(1, 10, 4_000),
                &[1],
                MarginBucket::Isolated(ONE),
            ),
        ] {
            let read = |rate: i64| {
                let mut gate = gate(modes, None);
                set_funding(&mut gate, 1, rate, NOW);
                let own = gate
                    .bucket_margin(ACCT, bucket, &host, &ZeroFeeModel, oracle)
                    .unwrap();
                let thresholds = AdlThresholds::new(
                    AdlThreshold::new(20, 1).unwrap(),
                    AdlThreshold::new(15, 1).unwrap(),
                )
                .unwrap();
                let config = AdlMonitorConfig {
                    formula: AdlFormula::ProfitToEntry,
                    thresholds,
                };
                let mut entry = position(1, 10);
                entry.basis_quanta = 5_000;
                let update = AdlMonitor::new(config, 4)
                    .unwrap()
                    .observe(&AdlExposure {
                        account: ACCT,
                        pool: own.pool,
                        position: entry,
                        account_value_quanta: own.collateral_quanta,
                    })
                    .unwrap();
                (own, update)
            };
            let ((without, index), (with, same_index)) = (read(0), read(100));
            assert_eq!(with.collateral_quanta, 4_000);
            assert_eq!(with.collateral_quanta, without.collateral_quanta);
            assert_eq!(with.reserved_quanta, without.reserved_quanta);
            assert_eq!(with.free_quanta, without.free_quanta - 10 * RESERVE);
            assert_eq!(
                with.margin.maintenance_margin,
                without.margin.maintenance_margin
            );
            assert_eq!(same_index, index);
            assert_eq!(host.position_lots(ACCT, ONE), Ok(10));
        }
    });
}

/// Funding that the host set to zero leaves the distance limit alone, and the other way round.
#[test]
fn each_limit_works_alone() {
    let source = Scripted::new(|_| Ok(LiquidationPrice::At(950)));
    let host = Host::new(10_000, Some(&source)).cross(1, 5);
    let buy = order(1, Side::Buy, 2, MARK);
    let mut distance = gate(&[], Some(1_000));
    assert_eq!(
        decide_at(&mut distance, &host, &buy, None, None, NOW),
        Err(RejectReason::LiquidationTooClose)
    );
    source.take();
    let mut funding = gate(&[], None);
    set_funding(&mut funding, 1, 100, NOW);
    let config = risk_rs::FundingConfig {
        max_rate: Some(FundingRate::new(1, 100).unwrap()),
        ..funding.funding().config(ONE).unwrap()
    };
    let data = funding.funding().data(ONE).unwrap();
    funding.set_funding(ONE, config, data).unwrap();
    assert_eq!(
        decide_at(&mut funding, &host, &buy, None, None, NOW),
        Err(RejectReason::FundingRateExceeded)
    );
    assert!(source.take().is_empty());
}
