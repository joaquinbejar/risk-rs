"""Separate oracle and mark price limits."""

from typing import Optional

import pytest

import risk_rs as risk

LIMITS = risk.ReferencePriceLimits(
    oracle_band=risk.PriceBand(adverse_bps=500, passive_bps=1_000),
    mark_band=risk.PriceBand(adverse_bps=300),
    mark_oracle_band_bps=400,
    max_oracle_age_ns=100,
    max_mark_age_ns=10,
)


def quote(
    oracle: Optional[tuple[int, int]], mark: Optional[tuple[int, int]]
) -> risk.ReferenceQuote:
    return risk.ReferenceQuote(
        index_ticks=1_000,
        timestamp=1_000,
        oracle_price=risk.TimedPrice(*oracle) if oracle else None,
        mark_price=risk.TimedPrice(*mark) if mark else None,
    )


@pytest.mark.parametrize(
    ("limit", "oracle", "mark", "reason"),
    [
        (1_030, (1_000, 900), (1_000, 990), None),
        (1_000, None, (1_000, 1_000), risk.RejectReason.OraclePriceMissing),
        (1_000, (1_000, 1_000), None, risk.RejectReason.MarkPriceMissing),
        (1_000, (1_000, 1_001), (1_000, 1_000), risk.RejectReason.LookAheadOraclePrice),
        (1_000, (1_000, 1_000), (1_000, 1_001), risk.RejectReason.LookAheadMarkPrice),
        (1_000, (1_000, 899), (1_000, 1_000), risk.RejectReason.StaleOraclePrice),
        (1_000, (1_000, 1_000), (1_000, 989), risk.RejectReason.StaleMarkPrice),
        (1_000, (1_000, 1_000), (1_041, 1_000), risk.RejectReason.MarkOracleBandExceeded),
        (899, (1_000, 1_000), (1_000, 1_000), risk.RejectReason.OracleBandExceeded),
        (1_031, (1_000, 1_000), (1_000, 1_000), risk.RejectReason.MarkBandExceeded),
    ],
)
def test_reference_price_reasons(
    limit: int,
    oracle: Optional[tuple[int, int]],
    mark: Optional[tuple[int, int]],
    reason: Optional[risk.RejectReason],
) -> None:
    verdict = risk.check_reference_prices(
        risk.Side.Buy, limit, quote(oracle, mark), 1_000, LIMITS
    )
    assert verdict.approved is (reason is None)
    assert verdict.reason == reason


def test_codes_configuration_and_missing_quote() -> None:
    assert int(risk.RejectReason.OraclePriceMissing) == 38
    assert int(risk.RejectReason.MarkBandExceeded) == 46
    assert LIMITS.is_active()
    assert not risk.ReferencePriceLimits().is_active()
    assert LIMITS.oracle_band == risk.PriceBand(500, 1_000)

    missing = risk.check_reference_prices(risk.Side.Buy, 1_000, None, 1_000, LIMITS)
    assert missing.reason == risk.RejectReason.OraclePriceMissing

    risk.ScopeLimits(reference_prices=LIMITS).validate()
    bad = risk.ReferencePriceLimits(mark_oracle_band_bps=10_000)
    with pytest.raises(Exception):
        risk.ScopeLimits(reference_prices=bad).validate()
