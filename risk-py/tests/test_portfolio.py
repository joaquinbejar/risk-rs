from decimal import Decimal

import pytest
import risk_rs as risk


def test_decimal_exact_boundaries() -> None:
    max_mantissa = Decimal("79228162514264337593543950335")
    ug = risk.UnitGreeks(delta=max_mantissa)
    assert ug.delta == max_mantissa

    with pytest.raises(ValueError):
        risk.UnitGreeks(delta=Decimal("79228162514264337593543950336"))

    scale_28 = Decimal("0." + "0" * 27 + "1")
    ug28 = risk.UnitGreeks(delta=scale_28)
    assert ug28.delta == scale_28

    scale_29 = Decimal("0." + "0" * 28 + "1")
    with pytest.raises(ValueError):
        risk.UnitGreeks(delta=scale_29)

    for bad in [Decimal("NaN"), Decimal("sNaN"), Decimal("Infinity"), Decimal("-Infinity")]:
        with pytest.raises(ValueError):
            risk.UnitGreeks(delta=bad)

    with pytest.raises(TypeError):
        risk.UnitGreeks(delta=1.5)  # type: ignore[arg-type]


def test_portfolio_greeks_and_limits() -> None:
    ug = risk.UnitGreeks(delta=Decimal("0.5"), gamma=Decimal("0.02"), vega=Decimal("12.5"))
    pos = risk.GreeksPosition(
        instrument_id=10,
        underlying_id=1,
        bucket=risk.ExpiryBucket.from_days(5),
        contracts=Decimal("4"),
        multiplier=Decimal("10"),
        underlying_price=Decimal("100"),
        beta=Decimal("1"),
        unit_greeks=ug,
    )
    pg = risk.PortfolioGreeks.from_positions([pos])
    assert pg.totals.net_delta == Decimal("20.0")
    assert pg.totals.dollar_delta == Decimal("2000.0")

    limits = risk.GreeksLimits(max_abs_delta=Decimal("25"))
    v_ok = pg.evaluate_with_greeks(
        limits,
        underlying_id=1,
        bucket=risk.ExpiryBucket.OneToSevenDays,
        side=risk.Side.Buy,
        qty_contracts=Decimal("1"),
        multiplier=Decimal("10"),
        underlying_price=Decimal("100"),
        beta=Decimal("1"),
        unit_greeks=ug,
    )
    assert v_ok.is_approved()

    v_bad = pg.evaluate_with_greeks(
        limits,
        underlying_id=1,
        bucket=risk.ExpiryBucket.OneToSevenDays,
        side=risk.Side.Buy,
        qty_contracts=Decimal("2"),
        multiplier=Decimal("10"),
        underlying_price=Decimal("100"),
        beta=Decimal("1"),
        unit_greeks=ug,
    )
    assert v_bad.reason == risk.RejectReason.GreeksLimitExceeded


def test_stress_engine_and_concentration() -> None:
    ug = risk.UnitGreeks(delta=Decimal("1"), gamma=Decimal("0.01"))
    pos = risk.StressPosition(
        instrument_id=10,
        underlying_id=1,
        contracts=Decimal("10"),
        multiplier=Decimal("1"),
        current_value=Decimal("100"),
        spot_price=Decimal("100"),
        unit_greeks=ug,
    )
    s1 = risk.StressScenario(1, underlying_shocks={1: risk.UnderlyingShock(Decimal("-0.10"))})
    s2 = risk.StressScenario(2, full_repriced_values={10: Decimal("82")})
    engine = risk.StressEngine([s1, s2])
    report = engine.evaluate([pos])
    assert report.worst_scenario_id == 2
    assert report.worst_case_loss == Decimal("180")

    verdict, maybe_report = engine.check_stress_budget([pos], Decimal("150"))
    assert verdict.reason == risk.RejectReason.StressBudgetExceeded
    assert maybe_report is None

    assert risk.check_oi_concentration(Decimal("100"), Decimal("1000"), Decimal("0.15")).is_approved()
    assert risk.check_oi_concentration(Decimal("200"), Decimal("1000"), Decimal("0.15")).reason == risk.RejectReason.ConcentrationLimitExceeded
    assert risk.check_days_to_liquidate(Decimal("50"), Decimal("100"), Decimal("0.2"), Decimal("3")).is_approved()
    ve = risk.VenueExposure(1, Decimal("1000"), Decimal("200"), Decimal("5000"))
    vl = risk.VenueExposureLimits(max_gross_notional=Decimal("4000"))
    assert risk.check_venue_exposure(ve, vl).reason == risk.RejectReason.ConcentrationLimitExceeded


def test_margin_rs_oracle() -> None:
    assert risk.HAS_MARGIN_ORACLE is True
    oracle = risk.MarginRsOracle(
        [risk.LinearMarginTier(0, 1_000, 500)],
        cash_dp=0,
        semantics=risk.FillSubsetSemantics.WorstCaseFillSubset,
    )
    res = oracle.evaluate_margin(
        account=1,
        collateral_quanta=100_000,
        fee_treatment=risk.FeeTreatment.RestingFeesIncluded,
        positions=[
            risk.PositionEntry(
                instrument_id=1,
                kind=risk.InstrumentKind.LinearFutureOrPerp,
                position_lots=10,
                basis_quanta=0,
                mark_price_ticks=1_000,
            )
        ],
        resting_orders=[],
    )
    assert res.initial_margin_positions_only == 1_000
    assert res.maintenance_margin == 500
