"""Parity of the Python analytics and monitor APIs with the Rust results (#281).

The analytics constants are also asserted by `risk-rs/tests/issue_281_python_parity.rs`, and the
monitor steps by `risk-ffi/tests/issue_281_monitor_session.rs`.
"""

import gc
import math
import weakref
from typing import Any, Callable, Optional

import pytest
import risk_rs as risk

T_OBS = 24
PANEL = [
    [((t * 7) % 11 - 5) * 0.004, ((t * 5) % 13 - 6) * 0.003] for t in range(T_OBS)
]
FILTERED_FIRST_ROW = [0.015374064846016403, -0.005569194269528709]
FILTERED_LAST_ROW = [0.007846796498059005, 0.015317371407807473]
WARMUP_VAR_ES = [0.014338987185488462, 0.015409676258665588]
WARMUP_COMPONENT_ES = [0.013097216906045782, 0.002312459352619807]
FULL_VAR_ES = [70.5, 73.2]
FULL_COMPONENT_ES = [74.25, -1.05]
FULL_TAIL_ROWS = [22, 11, 0, 8]
FILTERED_FULL_VAR_ES = [69.22508718589718, 72.78625283445955]
FILTERED_FULL_COMPONENT_ES = [73.55707261866615, -0.7708197842066038]
FILTERED_FULL_TAIL_ROWS = [22, 11, 8]


def unit_value(index: int, returns: list[float]) -> float:
    if index == 0:
        return 100.0 * (1.0 + returns[0]) - 98.0 + 20.0 * returns[1]
    return 50.0 * (1.0 + returns[1])


def make_book(
    price: Callable[[int, list[float]], float] = unit_value,
) -> risk.RevalPortfolio:
    return risk.RevalPortfolio(
        [
            risk.RevalPosition(3.0, 10.0, 2.5, value_floor=0.0),
            risk.RevalPosition(-2.0, 1.0, 50.0),
        ],
        price,
    )


def assert_close(actual: list[float], expected: list[float]) -> None:
    assert actual == pytest.approx(expected, rel=0.0, abs=1e-12)


def test_filtered_returns_and_warmup_match_rust() -> None:
    filtered = risk.filtered_historical_returns(PANEL, 0.94, 6)
    assert len(filtered) == T_OBS - 6
    assert_close(filtered[0], FILTERED_FIRST_ROW)
    assert_close(filtered[-1], FILTERED_LAST_ROW)
    flat = [x for row in PANEL for x in row]
    assert risk.filtered_historical_returns(flat, 0.94, 6, t_obs=T_OBS, n_assets=2) == filtered

    report = risk.filtered_historical_var_es_with_warmup(PANEL, [0.7, 0.3], 0.8, 0.94, 6)
    assert_close([report.var, report.expected_shortfall], WARMUP_VAR_ES)
    assert_close(report.empirical_component_es, WARMUP_COMPONENT_ES)
    # The default estimator uses min(20, t_obs / 2) warm-up rows.
    assert risk.filtered_historical_var_es_with_warmup(
        PANEL, [0.7, 0.3], 0.8, 0.94, 12
    ) == risk.filtered_historical_var_es(PANEL, [0.7, 0.3], 0.8, 0.94)

    with pytest.raises(risk.InvalidInputError):
        risk.filtered_historical_returns(PANEL, 0.94, T_OBS)
    with pytest.raises(risk.InvalidInputError):
        risk.filtered_historical_returns([[], []], 0.94, 1)


def test_full_reval_matches_rust() -> None:
    book = make_book()
    full = risk.historical_full_reval_var_es(PANEL, book, 0.8)
    assert_close([full.var, full.expected_shortfall], FULL_VAR_ES)
    assert_close(full.component_es, FULL_COMPONENT_ES)
    assert full.tail_rows == FULL_TAIL_ROWS

    filtered = risk.filtered_historical_full_reval_var_es(PANEL, book, 0.8, 0.94, 6)
    assert_close([filtered.var, filtered.expected_shortfall], FILTERED_FULL_VAR_ES)
    assert_close(filtered.component_es, FILTERED_FULL_COMPONENT_ES)
    assert filtered.tail_rows == FILTERED_FULL_TAIL_ROWS

    # Portfolio-level pricers are one component with the same totals.
    class Pricer:
        def scenario_loss(self, returns: list[float]) -> float:
            return book.scenario_loss(returns)

    for pricer in (book.scenario_loss, Pricer()):
        aggregate = risk.historical_full_reval_var_es(PANEL, pricer, 0.8)
        assert aggregate.expected_shortfall == full.expected_shortfall
        assert aggregate.component_es == pytest.approx([full.expected_shortfall])
        assert aggregate.tail_rows == full.tail_rows


def test_reval_portfolio_values() -> None:
    book = make_book()
    assert book.positions[0] == risk.RevalPosition(3.0, 10.0, 2.5, 0.0)
    assert book.positions[1].value_floor is None
    # The floor caps the long option loss at its value: 3 * 10 * 2.5.
    assert book.position_losses([-0.5, 0.0]) == [75.0, 0.0]
    assert book.scenario_loss([-0.5, 0.0]) == 75.0

    cov = risk.CovarianceMatrix([[0.04, 0.0], [0.0, 0.0001]])
    mc = risk.monte_carlo_var_es([0.0, 0.0], cov, [1.0, 1.0], 200, 0.95, 7, pricer=book)
    assert math.isfinite(mc.expected_shortfall)

    with pytest.raises(risk.InvalidInputError):
        risk.RevalPortfolio([risk.RevalPosition(1.0, 0.0, 1.0)], unit_value)
    with pytest.raises(risk.InvalidInputError):
        risk.historical_full_reval_var_es(PANEL, risk.RevalPortfolio([], unit_value), 0.8)
    not_callable: Any = 1.0
    with pytest.raises(TypeError):
        risk.RevalPortfolio([], not_callable)


class PricingFailed(Exception):
    pass


def test_python_exceptions_become_errors() -> None:
    calls = 0

    def failing(index: int, returns: list[float]) -> float:
        nonlocal calls
        calls += 1
        raise PricingFailed("no quote")

    book = make_book(failing)
    evaluations: list[Callable[[], object]] = [
        lambda: risk.historical_full_reval_var_es(PANEL, book, 0.8),
        lambda: risk.filtered_historical_full_reval_var_es(PANEL, book, 0.8, 0.94, 6),
        lambda: risk.historical_full_reval_var_es(PANEL, lambda r: failing(0, r), 0.8),
        lambda: book.position_losses([0.0, 0.0]),
        lambda: book.scenario_loss([0.0, 0.0]),
    ]
    for evaluate in evaluations:
        calls = 0
        with pytest.raises(PricingFailed, match="no quote"):
            evaluate()
        assert calls == 1

    wrong_type: Any = lambda index, returns: "1.0"
    with pytest.raises(TypeError):
        risk.historical_full_reval_var_es(PANEL, make_book(wrong_type), 0.8)
    with pytest.raises(IndexError):
        make_book(lambda index, returns: returns[9]).scenario_loss([0.0, 0.0])
    with pytest.raises(risk.NonFiniteResultError):
        risk.historical_full_reval_var_es(PANEL, make_book(lambda i, r: math.nan), 0.8)
    no_method: Any = object()
    with pytest.raises(AttributeError):
        risk.historical_full_reval_var_es(PANEL, no_method, 0.8)


def test_reval_portfolio_cycle_is_collected() -> None:
    class Owner:
        book: Optional[risk.RevalPortfolio] = None

        def price(self, index: int, returns: list[float]) -> float:
            return 1.0

    owner = Owner()
    owner.book = make_book(owner.price)
    ref = weakref.ref(owner)
    del owner
    gc.collect()
    assert ref() is None


def test_monitor_session_matches_rust() -> None:
    monitor = risk.RiskMonitor(
        risk.RiskMonitorConfig(
            max_intraday_drawdown_quanta=500,
            max_consecutive_losses=2,
            cancel_increasing_on_loss_trip=False,
        ),
        10_000,
    )
    active, reduce_only = risk.KillSwitchMode.Active, risk.KillSwitchMode.ReduceOnly
    monitor.apply_cash_flow(-4_000)
    assert monitor.on_equity_update(6_000) == []
    assert len(monitor.on_equity_update(5_499)) == 2
    monitor.start_session(5_499)
    assert monitor.current_mode() == reduce_only
    action = monitor.rearm()
    assert action is not None
    assert (action.kind, action.mode) == ("SetKillSwitch", active)
    assert monitor.rearm() is None
    with pytest.raises(risk.ArithmeticOverflowError):
        monitor.apply_cash_flow(2**127 - 1)
    assert monitor.on_equity_update(5_499) == []
    assert monitor.on_trade_pnl(-1) == []
    monitor.start_session(5_000)
    assert monitor.on_trade_pnl(-1) == []
    assert len(monitor.on_trade_pnl(-1)) == 2
    assert monitor.current_mode() == reduce_only
