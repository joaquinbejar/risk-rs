from __future__ import annotations

import pytest
import risk_rs as risk


def _order(reduce_only: bool = False, trigger: bool = False) -> risk.NewOrderInput:
    return risk.NewOrderInput(
        1,
        risk.InstrumentKind.LinearFutureOrPerp,
        risk.Side.Buy,
        10,
        100,
        mark_price_ticks=100,
        index_price_ticks=100,
        reduce_only=reduce_only,
        trigger=trigger,
    )


def test_schedule() -> None:
    schedule = risk.OpenOrderSchedule(1_000, 5_000_000, 5_000)
    assert schedule.limit_at(4_999_999) == 1_000
    assert schedule.limit_at(5_000_000) == 1_001
    assert schedule.limit_at(2**127) == 5_000
    with pytest.raises(risk.InvalidConfigError):
        risk.OpenOrderSchedule(1, 0, 1).limit_at(0)


def test_order_flags() -> None:
    assert not _order().is_protective
    assert _order(reduce_only=True).is_protective
    assert _order(trigger=True).is_protective
    shape = risk.OrderShape(risk.Side.Buy, 10, 100, trigger=True)
    assert shape.trigger and not shape.reduce_only


def test_limit_by_class() -> None:
    limit = risk.OpenOrderLimit(2_000, protective_threshold=1_000, reserved_slots=50)
    assert (limit.ordinary_limit(), limit.protective_limit()) == (950, 1_000)

    thresholds = risk.ScopeAggregateThresholds(
        open_order_limit=risk.OpenOrderLimit(2, protective_threshold=0)
    )
    assert thresholds.open_order_limit == risk.OpenOrderLimit(2, 0)
    gate = risk.HierarchicalGate()
    gate.set_scope_limits(risk.ScopeKey.account(1), risk.ScopeLimits(aggregates=thresholds))
    ctx = risk.RiskContext(1, 1, 1, 1, 1)
    scope = risk.ScopeExposureSnapshot()
    ledger = risk.ScopeOrderLedger()
    assert gate.evaluate(ctx, _order(), 0, 0, scope, ledger).approved
    verdict = gate.evaluate(ctx, _order(trigger=True), 0, 0, scope, ledger)
    assert verdict.reason == risk.RejectReason.ProtectiveOrderLimitExceeded
