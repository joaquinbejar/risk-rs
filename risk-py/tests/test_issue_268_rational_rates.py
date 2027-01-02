import pytest
import risk_rs as risk

FLOOR = 100_000_000


def _table(cash_quantum: int = 1) -> risk.LinearTierTable:
    half = risk.MarginRate(1, 2)
    return risk.LinearTierTable.from_rational(
        [
            risk.RationalMarginTier.from_max_leverage(0, risk.Leverage(25), half),
            risk.RationalMarginTier.from_max_leverage(FLOOR, risk.Leverage(15), half),
        ],
        cash_quantum,
    )


def test_fractions_are_normalized_and_validated() -> None:
    assert risk.MarginRate(2, 30) == risk.MarginRate(1, 15)
    assert risk.MarginRate.from_bps(500).as_bps() == 500
    assert risk.MarginRate(1, 15).as_bps() is None
    assert risk.MarginRate(1, 30) < risk.MarginRate(1, 15)
    assert risk.Leverage(5, 2).initial_rate() == risk.MarginRate(2, 5)
    for num, den in [(0, 1), (1, 0), (3, 2)]:
        with pytest.raises(risk.InvalidConfigError):
            risk.MarginRate(num, den)
    with pytest.raises(risk.InvalidConfigError):
        risk.Leverage(0)


def test_exact_margin_at_the_tier_boundary() -> None:
    table = _table()
    assert table.tiers() == []
    assert table.rational_tiers()[1].maintenance_rate == risk.MarginRate(1, 30)
    assert table.margin_for_lots(FLOOR, 1, 1, 1, 1) == (4_000_000, 2_000_000)
    assert table.margin_for_lots(FLOOR + 30, 1, 1, 1, 1) == (4_000_002, 2_000_001)
    assert table.margin_for_lots(FLOOR + 31, 1, 1, 1, 1) == (4_000_003, 2_000_002)


@pytest.mark.skipif(not risk.HAS_MARGIN_ORACLE, reason="margin feature disabled")
def test_oracle_uses_the_exact_rates() -> None:
    oracle = risk.MarginRsOracle.from_tier_table(_table())
    position = risk.PositionEntry(
        instrument_id=1,
        kind=risk.InstrumentKind.LinearFutureOrPerp,
        position_lots=FLOOR + 31,
        basis_quanta=0,
        mark_price_ticks=1,
        index_price_ticks=1,
    )
    result = oracle.evaluate_margin(
        account=1,
        collateral_quanta=0,
        fee_treatment=risk.FeeTreatment.RestingFeesIncluded,
        positions=[position],
        resting_orders=[],
    )
    assert result.initial_margin_positions_only == 4_000_003
    assert result.maintenance_margin == 2_000_002
