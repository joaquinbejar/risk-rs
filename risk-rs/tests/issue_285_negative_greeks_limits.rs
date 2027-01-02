//! Negative Greeks limits fail closed (#285).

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

/// Book that is long 100 delta, all of it in the first bucket.
fn long_book() -> PortfolioGreeks {
    PortfolioGreeks::from_positions(&[GreeksPosition {
        instrument_id: InstrumentId(1),
        underlying_id: UnderlyingId(1),
        bucket: ExpiryBucket::ZeroToOneDay,
        contracts: Decimal::from(100),
        multiplier: Decimal::ONE,
        underlying_price: Decimal::from(100),
        beta: Decimal::ONE,
        unit_greeks: unit(),
    }])
    .unwrap()
}

/// Sells one lot of [`long_book`] under portfolio limits.
fn reduce_portfolio(limits: &GreeksLimits) -> Result<(), RejectReason> {
    long_book().evaluate_with_greeks(
        limits,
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

/// Sells one lot of [`long_book`] under limits of its underlying.
fn reduce(limits: UnderlyingGreeksLimits) -> Result<(), RejectReason> {
    long_book().evaluate_with_underlying_limits(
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

#[test]
fn every_negative_portfolio_limit_is_invalid_even_for_reducing_orders() {
    type Set = fn(&mut GreeksLimits, Decimal);
    let setters: [Set; 9] = [
        |l, v| l.max_abs_delta = Some(v),
        |l, v| l.max_abs_dollar_delta = Some(v),
        |l, v| l.max_abs_beta_dollar_delta = Some(v),
        |l, v| l.max_abs_gamma = Some(v),
        |l, v| l.max_abs_dollar_gamma = Some(v),
        |l, v| l.max_abs_vega = Some(v),
        |l, v| l.max_abs_theta = Some(v),
        |l, v| {
            l.bucket_limits
                .insert(ExpiryBucket::ZeroToOneDay, (Some(v), None));
        },
        |l, v| {
            l.bucket_limits
                .insert(ExpiryBucket::ZeroToOneDay, (None, Some(v)));
        },
    ];
    for (i, set) in setters.iter().enumerate() {
        let mut limits = GreeksLimits::default();
        set(&mut limits, Decimal::NEGATIVE_ONE);
        assert_eq!(
            reduce_portfolio(&limits),
            Err(RejectReason::InvalidState),
            "limit {i}"
        );
    }
}

#[test]
fn a_zero_portfolio_limit_still_accepts_orders_that_reduce() {
    let limits = GreeksLimits {
        max_abs_delta: Some(Decimal::ZERO),
        ..GreeksLimits::default()
    };
    assert_eq!(reduce_portfolio(&limits), Ok(()));
}
