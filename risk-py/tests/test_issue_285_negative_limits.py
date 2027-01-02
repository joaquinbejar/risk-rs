"""Negative Greeks limits give the same reason as in Rust (#285)."""

from decimal import Decimal

import risk_rs as risk


def _reduce(limits: risk.GreeksLimits) -> risk.RiskVerdict:
    unit = risk.UnitGreeks(delta=Decimal("1"))
    bucket = risk.ExpiryBucket.ZeroToOneDay
    book = risk.PortfolioGreeks.from_positions(
        [
            risk.GreeksPosition(
                instrument_id=1,
                underlying_id=1,
                bucket=bucket,
                contracts=Decimal("100"),
                multiplier=Decimal("1"),
                underlying_price=Decimal("100"),
                beta=Decimal("1"),
                unit_greeks=unit,
            )
        ]
    )
    return book.evaluate_with_greeks(
        limits,
        underlying_id=1,
        bucket=bucket,
        side=risk.Side.Sell,
        qty_contracts=Decimal("1"),
        multiplier=Decimal("1"),
        underlying_price=Decimal("100"),
        beta=Decimal("1"),
        unit_greeks=unit,
    )


def test_negative_limits_are_invalid_for_reducing_orders() -> None:
    negative = Decimal("-1")
    bucket = risk.ExpiryBucket.ZeroToOneDay
    for limits in (
        risk.GreeksLimits(max_abs_delta=negative),
        risk.GreeksLimits(bucket_limits={bucket: (negative, None)}),
    ):
        assert _reduce(limits).reason == risk.RejectReason.InvalidState
    assert _reduce(risk.GreeksLimits(max_abs_delta=Decimal("0"))).is_approved()
