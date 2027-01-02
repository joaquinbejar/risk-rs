"""Parity of the Python portfolio APIs with the Rust results (#281).

Inputs and expected values are those of `risk-rs/tests/stress_limits_and_sizing.rs`.
"""

from decimal import Decimal
from typing import Any, Optional

import pytest
import risk_rs as risk

D = Decimal


def scenario(
    scenario_id: int, shock_pct: Optional[int], value: Optional[int] = None
) -> risk.StressScenario:
    shocks = {} if shock_pct is None else {1: risk.UnderlyingShock(D(shock_pct) / 100)}
    return risk.StressScenario(scenario_id, shocks, {} if value is None else {1: D(value)})


def linear(contracts: Decimal, greeks: Optional[risk.UnitGreeks] = None) -> risk.StressPosition:
    """Delta-one position on a spot of 100."""
    return risk.StressPosition(
        1, 1, contracts, D(1), D(100), D(100), greeks or risk.UnitGreeks(delta=D(1))
    )


def test_stress_modes() -> None:
    plain = risk.StressEngine([scenario(7, None)])
    assert plain.mode == risk.StressMode.Permissive
    assert plain.missing_inputs([linear(D(1))]) == []

    shock = ("Shock", 7, 1, None)
    value = ("RepricedValue", 7, None, 1)
    relaxed, strict = risk.StressMode.RequireShocks, risk.StressMode.Strict
    cases = [
        (relaxed, scenario(7, None), [shock]),
        (relaxed, scenario(7, -10), []),
        (relaxed, scenario(7, None, 80), []),
        (strict, scenario(7, None), [shock, value]),
        (strict, scenario(7, -10), [value]),
        (strict, scenario(7, None, 80), [shock]),
        (strict, scenario(7, -10, 80), []),
    ]
    for mode, item, expected in cases:
        base = risk.StressEngine([item])
        engine = base.with_mode(mode)
        assert (base.mode, engine.mode) == (risk.StressMode.Permissive, mode)
        missing = engine.missing_inputs([linear(D(1)), linear(D(1))])
        assert [
            (m.kind, m.scenario_id, m.underlying_id, m.instrument_id) for m in missing
        ] == expected
        if expected:
            with pytest.raises(risk.InvalidInputError):
                engine.evaluate([linear(D(1))])
        else:
            assert engine.evaluate([linear(D(1))]) == base.evaluate([linear(D(1))])


def test_joint_spot_vol_grid() -> None:
    grid = risk.StressScenario.joint_spot_vol_grid(
        10, [1, 2], [D("-0.10"), D("0.10")], [D(0), D(5)]
    )
    assert [s.scenario_id for s in grid] == [10, 11, 12, 13]
    shock = risk.UnderlyingShock(D("-0.10"), D(5))
    assert grid[1].underlying_shocks == {1: shock, 2: shock}
    assert grid[1].full_repriced_values == {}

    greeks = risk.UnitGreeks(delta=D(1), vega=D(-1), vanna=D("0.1"))
    report = risk.StressEngine(grid).evaluate([linear(D(1), greeks)])
    assert (report.worst_scenario_id, report.worst_case_loss) == (11, D(20))

    # The caller can complete the grid with repriced values.
    full = risk.StressScenario(11, grid[1].underlying_shocks, {1: D(70)})
    assert full.full_repriced_values == {1: D(70)}
    strict = risk.StressEngine([full]).with_mode(risk.StressMode.Strict)
    assert strict.evaluate([linear(D(1))]).worst_case_loss == D(30)

    with pytest.raises(risk.InvalidInputError):
        risk.StressScenario.joint_spot_vol_grid(1, [], [D(0)], [D(0)])
    with pytest.raises(risk.ArithmeticOverflowError):
        risk.StressScenario.joint_spot_vol_grid(2**64 - 1, [1], [D(0)], [D(0), D(1)])
    floats: Any = [0.1]
    with pytest.raises(TypeError):
        risk.StressScenario.joint_spot_vol_grid(1, [1], floats, [D(0)])


def test_stress_budget_allowing_reduction() -> None:
    engine = risk.StressEngine([scenario(1, -10), scenario(2, 10)])

    def check(
        before: int, after: int
    ) -> tuple[risk.RiskVerdict, Optional[risk.StressBudgetApproval]]:
        return engine.check_stress_budget_allowing_reduction(
            [linear(D(before))], [linear(D(after))], D(50)
        )

    verdict, within = check(1, 5)
    assert verdict.is_approved() and within is not None
    assert within.reduced_from is None
    verdict, reducing = check(10, 8)
    assert verdict.is_approved() and reducing is not None
    assert (reducing.reduced_from, reducing.report.worst_case_loss) == (D(100), D(80))
    for before, after in ((10, -10), (10, 11)):
        verdict, approval = check(before, after)
        assert verdict == risk.RiskVerdict.rejected(risk.RejectReason.StressBudgetExceeded)
        assert approval is None


def greeks_position(
    underlying: int, bucket: risk.ExpiryBucket, contracts: int
) -> risk.GreeksPosition:
    return risk.GreeksPosition(
        instrument_id=underlying,
        underlying_id=underlying,
        bucket=bucket,
        contracts=D(contracts),
        multiplier=D(1),
        underlying_price=D(100),
        beta=D(1),
        unit_greeks=risk.UnitGreeks(gamma=D(1), vega=D(2)),
    )


def test_per_underlying_greeks_limits() -> None:
    near, far = risk.ExpiryBucket.ZeroToOneDay, risk.ExpiryBucket.OverNinetyDays
    book = risk.PortfolioGreeks.from_positions(
        [greeks_position(1, near, -10), greeks_position(1, far, 4), greeks_position(2, near, 20)]
    )
    assert book.underlying_totals(1).net_gamma == D(-6)
    assert book.underlying_totals(3).net_gamma == D(0)

    def approved(
        limits: risk.PerUnderlyingGreeksLimits, underlying: int, side: risk.Side, qty: int
    ) -> bool:
        verdict = book.evaluate_with_underlying_limits(
            risk.GreeksLimits(),
            limits,
            underlying,
            near,
            side,
            D(qty),
            D(1),
            D(100),
            D(1),
            risk.UnitGreeks(gamma=D(1), vega=D(2)),
        )
        if not verdict.is_approved():
            assert verdict == risk.RiskVerdict.rejected(risk.RejectReason.GreeksLimitExceeded)
        return verdict.is_approved()

    buy, sell = risk.Side.Buy, risk.Side.Sell
    for field, limit, underlying, side, qty, expected in (
        ("max_short_gamma", 8, 1, sell, 2, True),
        ("max_short_gamma", 8, 1, sell, 3, False),
        ("max_short_gamma", 8, 1, buy, 500, True),
        ("max_short_gamma", 8, 2, sell, 500, True),
        ("max_short_vega", 13, 1, sell, 1, False),
        ("max_short_vega", 13, 1, buy, 500, True),
        ("max_short_gamma", 2, 1, buy, 1, True),
        ("max_short_gamma", 2, 1, sell, 1, False),
        ("max_abs_gamma", 8, 1, buy, 15, False),
    ):
        own = risk.UnderlyingGreeksLimits(**{field: D(limit)})
        limits = risk.PerUnderlyingGreeksLimits(by_underlying={1: own})
        assert approved(limits, underlying, side, qty) is expected, (field, limit, side, qty)


def test_underlying_limits_fields_and_default() -> None:
    fields = (
        "max_abs_delta",
        "max_abs_dollar_delta",
        "max_abs_gamma",
        "max_abs_dollar_gamma",
        "max_abs_vega",
        "max_abs_theta",
        "max_short_gamma",
        "max_short_dollar_gamma",
        "max_short_vega",
    )
    limits = risk.UnderlyingGreeksLimits(*(D(i) for i in range(1, 10)))
    assert [getattr(limits, name) for name in fields] == [D(i) for i in range(1, 10)]

    own = risk.UnderlyingGreeksLimits()
    table = risk.PerUnderlyingGreeksLimits(limits, {1: own})
    assert (table.limits_for(1), table.limits_for(9)) == (own, limits)
    assert (table.default_limits, table.by_underlying) == (limits, {1: own})
    assert risk.PerUnderlyingGreeksLimits().limits_for(1) is None


def test_largest_tradable_quantity() -> None:
    engine = risk.StressEngine([scenario(1, -10)])
    budgets = [
        risk.SizingBudget("premium", D(100), lambda q: q * 3),
        risk.SizingBudget(
            "stress", D("47.8"), lambda q: engine.evaluate([linear(q)]).worst_case_loss
        ),
    ]
    half = D("0.5")
    sized = risk.largest_tradable_quantity(
        risk.QuantityGrid(half, half, D("9.9")), budgets, 100
    )
    assert sized.quantity == D("4.5")
    assert [(u.index, u.name, u.usage, u.limit) for u in sized.usages] == [
        (0, "premium", D("13.5"), D(100)),
        (1, "stress", D(45), D("47.8")),
    ]
    assert (sized.binding.kind, sized.binding.at_quantity) == ("Budgets", D(5))
    assert [(u.index, u.usage) for u in sized.binding.exceeded] == [(1, D(50))]

    for top, quantity, kind in (("1.9", "1.5", "MaxQuantity"), ("0.4", "0", "BelowMinQuantity")):
        sized = risk.largest_tradable_quantity(
            risk.QuantityGrid(half, half, D(top)), budgets, 100
        )
        assert (sized.quantity, sized.binding.kind) == (D(quantity), kind)
        assert (sized.binding.at_quantity, sized.binding.exceeded) == (None, [])


def test_sizer_is_bounded_and_not_monotonic() -> None:
    grid = risk.QuantityGrid(D(1), D(1), D(20))

    def size(limit: int, candidates: int) -> risk.SizingDecision:
        residual = risk.SizingBudget("residual", D(limit), lambda q: abs(D(10) - q))
        return risk.largest_tradable_quantity(grid, [residual], candidates)

    assert size(2, 100).quantity == D(12)
    none = size(-1, 20)
    assert (none.quantity, none.usages, none.binding.at_quantity) == (D(0), [], D(1))
    with pytest.raises(risk.InvalidInputError):
        size(-1, 19)
    with pytest.raises(risk.InvalidInputError):
        risk.largest_tradable_quantity(grid, [], 10)


def test_sizer_propagates_python_exceptions() -> None:
    grid = risk.QuantityGrid(D(1), D(1), D(5))

    def failing(quantity: Decimal) -> Decimal:
        raise LookupError(f"no risk at {quantity}")

    with pytest.raises(LookupError, match="no risk at 5"):
        risk.largest_tradable_quantity(grid, [risk.SizingBudget("x", D(1), failing)], 10)
    as_float: Any = lambda quantity: 1.0
    with pytest.raises(TypeError):
        risk.largest_tradable_quantity(grid, [risk.SizingBudget("x", D(1), as_float)], 10)
    with pytest.raises(ValueError):
        risk.largest_tradable_quantity(
            grid, [risk.SizingBudget("x", D(1), lambda q: D("NaN"))], 10
        )
    not_callable: Any = None
    with pytest.raises(TypeError):
        risk.SizingBudget("x", D(1), not_callable)
