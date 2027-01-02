"""Issue #274: minimum distance to liquidation as an admission limit."""

from __future__ import annotations

import sys
from typing import Callable, Optional

import pytest

import risk_rs as risk

Source = Callable[[risk.LiquidationQuery], risk.LiquidationPrice]
Reason = risk.RejectReason


def _gate(bps: Optional[int] = 1_000) -> risk.AdmissionGate:
    gate = risk.AdmissionGate.create(
        risk.AdmissionGateConfig(), risk.LinearTierTable.flat(1_000, 500, 1)
    )[0]
    gate.hierarchy_set_scope_limits(
        risk.ScopeKey.global_scope(), risk.ScopeLimits(min_liquidation_distance_bps=bps)
    )
    return gate


def _reason(
    gate: risk.AdmissionGate, view: object, side: risk.Side = risk.Side.Buy
) -> Optional[risk.RejectReason]:
    out = gate.reserve(
        risk.RiskContext(venue=1, account=1, strategy=1, underlying=1, instrument=1),
        risk.NewOrderInput(
            instrument_id=1,
            kind=risk.InstrumentKind.LinearFutureOrPerp,
            side=side,
            qty_lots=10,
            limit_price_ticks=110 if side == risk.Side.Buy else 90,
            mark_price_ticks=100,
            index_price_ticks=100,
        ),
        view,
        risk.ScopeExposureSnapshot(),
        risk.ZeroFeeModel(),
    )
    if isinstance(out, risk.Hold):
        out.rollback()
        return None
    return out.reason


def _snapshot(source: Optional[Source], lots: int = 0) -> risk.AccountSnapshot:
    kind = risk.InstrumentKind.LinearFutureOrPerp
    positions = [risk.PositionEntry(1, kind, lots, 0, 100, 100)] if lots else []
    return risk.AccountSnapshot(10_000, 10_000, positions, liquidation_price=source)


def test_answers() -> None:
    gate = _gate()
    at = risk.LiquidationPrice.at
    for answer, reason in [
        (at(90), None),
        (at(91), Reason.LiquidationTooClose),
        (at(101), Reason.BeyondLiquidationPrice),
        (risk.LiquidationPrice.not_liquidatable(), None),
        (risk.LiquidationPrice.unknown(), Reason.LiquidationPriceUnknown),
    ]:
        answers = [answer]
        assert _reason(gate, _snapshot(lambda _: answers[0])) == reason
    assert _reason(gate, _snapshot(None)) == Reason.LiquidationPriceUnknown


def test_source_is_called_only_with_the_limit() -> None:
    calls: list[risk.LiquidationQuery] = []

    def source(query: risk.LiquidationQuery) -> risk.LiquidationPrice:
        calls.append(query)
        return risk.LiquidationPrice.at(90)

    assert _reason(_gate(None), _snapshot(source)) is None
    assert not calls
    assert _reason(_gate(), _snapshot(source)) is None
    (query,) = calls
    assert (query.account, query.bucket) == (1, risk.MarginBucket.pool(0))
    assert (query.pool.pool_id, query.target, query.leverages) == (0, 0, [])
    assert (query.collateral_quanta, query.order_cost_quanta) == (9_900, 100)
    assert query.fee_treatment == risk.FeeTreatment.RestingFeesIncluded
    assert query.positions == [query.target_position]
    assert query.target_position.position_lots == 10
    (order,) = query.resting_orders
    assert (order.side, order.qty_lots, order.limit_price_ticks) == (risk.Side.Buy, 10, 110)


def test_an_exception_is_an_unknown_price(monkeypatch: pytest.MonkeyPatch) -> None:
    errors: list[object] = []
    monkeypatch.setattr(sys, "unraisablehook", lambda info: errors.append(info.exc_value))

    def source(_: risk.LiquidationQuery) -> risk.LiquidationPrice:
        raise LookupError("no price")

    gate = _gate()
    assert _reason(gate, _snapshot(source)) == Reason.LiquidationPriceUnknown
    assert len(errors) == 1 and isinstance(errors[0], LookupError)
    # A reduction does not need the price.
    assert _reason(gate, _snapshot(source, 20), risk.Side.Sell) is None
    wrong: Source = lambda _: 90  # type: ignore[assignment, return-value]
    assert _reason(gate, _snapshot(wrong)) == Reason.LiquidationPriceUnknown


class View:
    def __init__(self, price: int) -> None:
        self.price = price

    def cash_quanta(self, account: int) -> int:
        return 10_000

    collateral_quanta = cash_quanta

    def base_quanta(self, account: int, asset: int) -> int:
        return 0

    position_lots = base_quanta
    basis_quanta = base_quanta

    def open_positions(self, account: int) -> list[risk.PositionEntry]:
        return []

    def liquidation_price(self, query: risk.LiquidationQuery) -> risk.LiquidationPrice:
        return risk.LiquidationPrice.at(self.price)


def test_callback_view() -> None:
    assert _reason(_gate(), View(90)) is None
    assert _reason(_gate(), View(91)) == Reason.LiquidationTooClose


def test_answer_values() -> None:
    price = risk.LiquidationPrice.at(90)
    assert price == risk.LiquidationPrice.at(90) != risk.LiquidationPrice.at(91)
    assert (price.price_ticks, price.is_unknown, price.is_not_liquidatable) == (90, False, False)
    assert repr(price) == "LiquidationPrice.at(90)"
    assert risk.LiquidationPrice.unknown().is_unknown
    assert risk.LiquidationPrice.not_liquidatable().is_not_liquidatable
    snapshot = _snapshot(None)
    snapshot.set_liquidation_price(lambda _: price)
    assert _reason(_gate(), snapshot) is None
