from typing import Any, Optional

import pytest
import risk_rs as risk

ACCOUNT = 7
FLOOR = 100_000


def _table() -> risk.LinearTierTable:
    half = risk.MarginRate(1, 2)
    return risk.LinearTierTable.from_rational(
        [
            risk.RationalMarginTier.from_max_leverage(0, risk.Leverage(25), half),
            risk.RationalMarginTier.from_max_leverage(FLOOR, risk.Leverage(15), half),
        ],
        1,
    )


def _gate() -> risk.AdmissionGate:
    return risk.AdmissionGate.create(risk.AdmissionGateConfig(), _table(), pending_holds=4)[0]


def _snapshot(collateral: int) -> risk.AccountSnapshot:
    return risk.AccountSnapshot(cash_quanta=collateral, collateral_quanta=collateral)


def _reserve(
    gate: risk.AdmissionGate, collateral: int, lots: int = 10, oracle: Optional[Any] = None
) -> Optional[risk.RejectReason]:
    order = risk.NewOrderInput(
        instrument_id=1,
        kind=risk.InstrumentKind.LinearFutureOrPerp,
        side=risk.Side.Buy,
        qty_lots=lots,
        limit_price_ticks=1_000,
        mark_price_ticks=1_000,
        index_price_ticks=1_000,
    )
    result = gate.reserve(
        risk.RiskContext(venue=1, account=ACCOUNT, strategy=1, underlying=1, instrument=1),
        order,
        _snapshot(collateral),
        risk.ScopeExposureSnapshot(),
        risk.ZeroFeeModel(),
        oracle,
    )
    if isinstance(result, risk.Hold):
        result.rollback()
        return None
    return result.reason


def _set(
    gate: risk.AdmissionGate, leverage: Optional[risk.Leverage], collateral: int = 0
) -> risk.RiskVerdict:
    return gate.set_leverage(ACCOUNT, 1, leverage, _snapshot(collateral), risk.ZeroFeeModel())


def test_table_at_a_chosen_leverage() -> None:
    table = _table()
    tiered = table.margin_for_lots(120_000, 1, 1, 1, 1)
    chosen = table.margin_for_lots_at(risk.Leverage(15), 120_000, 1, 1, 1, 1)
    assert chosen == (8_000, tiered[1])
    assert table.margin_for_lots_at(None, 120_000, 1, 1, 1, 1) == tiered
    assert table.max_leverage_for_lots(FLOOR, 1, 1, 1, 1) == risk.Leverage(25)
    assert table.max_leverage_for_lots(FLOOR + 1, 1, 1, 1, 1) == risk.Leverage(15)


def test_gate_uses_the_chosen_leverage() -> None:
    gate = _gate()
    assert gate.leverage(ACCOUNT, 1) is None
    assert _reserve(gate, 400) is None
    assert _set(gate, risk.Leverage(5, 2)).is_approved()
    assert _reserve(gate, 4_000) is None
    assert _reserve(gate, 3_999) == risk.RejectReason.InsufficientCollateral
    assert gate.leverages() == [(ACCOUNT, 1, risk.Leverage(5, 2))]

    rejected = _set(gate, risk.Leverage(26))
    assert rejected.reason == risk.RejectReason.LeverageAboveMaximum
    assert gate.leverage(ACCOUNT, 1) == risk.Leverage(5, 2)

    assert _set(gate, risk.Leverage(20)).is_approved()
    assert _reserve(gate, 10**9, lots=100) is None
    assert _reserve(gate, 10**9, lots=101) == risk.RejectReason.LeverageAboveMaximum

    restored = _gate()
    for account, instrument, leverage in gate.leverages():
        restored.restore_leverage(account, instrument, leverage)
    assert _reserve(restored, 500) is None
    assert _reserve(restored, 499) == risk.RejectReason.InsufficientCollateral
    restored.restore_leverage(ACCOUNT, 1, None)
    assert restored.leverages() == []


@pytest.mark.skipif(not risk.HAS_MARGIN_ORACLE, reason="margin feature disabled")
def test_oracles_receive_the_leverage() -> None:
    inner = risk.MarginRsOracle.from_tier_table(_table())
    seen: list[dict[str, Any]] = []

    class Recorder:
        def fill_subset_semantics(self) -> risk.FillSubsetSemantics:
            return inner.fill_subset_semantics()

        def evaluate_margin(self, *args: Any, **kwargs: Any) -> risk.MarginResult:
            seen.append(kwargs)
            return inner.evaluate_margin(*args, **kwargs)

    gate = _gate()
    for oracle in (inner, Recorder()):
        assert _reserve(gate, 400, oracle=oracle) is None
    assert seen and all("leverages" not in kwargs for kwargs in seen)
    assert _set(gate, risk.Leverage(5, 2)).is_approved()
    seen.clear()
    for oracle in (inner, Recorder()):
        assert _reserve(gate, 4_000, oracle=oracle) is None
        assert _reserve(gate, 3_999, oracle=oracle) == risk.RejectReason.InsufficientCollateral
    assert seen and all(kwargs["leverages"] == [(1, risk.Leverage(5, 2))] for kwargs in seen)
