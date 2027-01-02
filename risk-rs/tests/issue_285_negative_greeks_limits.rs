//! Negative limits per underlying fail closed (#285).

#![cfg(feature = "decimal")]

use std::collections::BTreeMap;

use risk_rs::{
    Decimal, Delta, ExpiryBucket, GreeksLimits, GreeksPosition, InstrumentId,
    PerUnderlyingGreeksLimits, PortfolioGreeks, RejectReason, Side, UnderlyingGreeksLimits,
    UnderlyingId, UnitGreeks,
};

fn unit() -> UnitGreeks {
    UnitGreeks {
        delta: Delta(Decimal::ONE),
        ..UnitGreeks::default()
    }
}

/// Sells one lot of a book that is long 100 delta.
fn reduce(limits: UnderlyingGreeksLimits) -> Result<(), RejectReason> {
    let book = PortfolioGreeks::from_positions(&[GreeksPosition {
        instrument_id: InstrumentId(1),
        underlying_id: UnderlyingId(1),
        bucket: ExpiryBucket::ZeroToOneDay,
        contracts: Decimal::from(100),
        multiplier: Decimal::ONE,
        underlying_price: Decimal::from(100),
        beta: Decimal::ONE,
        unit_greeks: unit(),
    }])
    .unwrap();
    book.evaluate_with_underlying_limits(
        &GreeksLimits::default(),
        &PerUnderlyingGreeksLimits {
            default_limits: Some(limits),
            by_underlying: BTreeMap::new(),
        },
        UnderlyingId(1),
        ExpiryBucket::ZeroToOneDay,
        Side::Sell,
        Decimal::ONE,
        Decimal::ONE,
        Decimal::from(100),
        Decimal::ONE,
        &unit(),
    )
}

#[test]
fn every_negative_limit_is_invalid_even_for_reducing_orders() {
    type Set = fn(&mut UnderlyingGreeksLimits, Decimal);
    let setters: [Set; 9] = [
        |l, v| l.max_abs_delta = Some(v),
        |l, v| l.max_abs_dollar_delta = Some(v),
        |l, v| l.max_abs_gamma = Some(v),
        |l, v| l.max_abs_dollar_gamma = Some(v),
        |l, v| l.max_abs_vega = Some(v),
        |l, v| l.max_abs_theta = Some(v),
        |l, v| l.max_short_gamma = Some(v),
        |l, v| l.max_short_dollar_gamma = Some(v),
        |l, v| l.max_short_vega = Some(v),
    ];
    for (i, set) in setters.iter().enumerate() {
        let mut limits = UnderlyingGreeksLimits::default();
        set(&mut limits, Decimal::NEGATIVE_ONE);
        assert_eq!(reduce(limits), Err(RejectReason::InvalidState), "limit {i}");
    }
}

#[test]
fn a_zero_limit_still_accepts_orders_that_reduce() {
    assert_eq!(
        reduce(UnderlyingGreeksLimits {
            max_abs_delta: Some(Decimal::ZERO),
            ..UnderlyingGreeksLimits::default()
        }),
        Ok(())
    );
}
