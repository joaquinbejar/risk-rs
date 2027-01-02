"""Issue #271: isolated margin and positions whose margin cannot be withdrawn."""

from __future__ import annotations

import pytest

import risk_rs as risk

FEE = risk.ZeroFeeModel()
OWN = risk.MarginBucket.isolated(1)


def _gate() -> risk.AdmissionGate:
    return risk.AdmissionGate.create(
        risk.AdmissionGateConfig(), risk.LinearTierTable.flat(1_000, 500, 1)
    )[0]


def _position(lots: int) -> risk.PositionEntry:
    return risk.PositionEntry(
        1, risk.InstrumentKind.LinearFutureOrPerp, lots, 100 * lots, 100, index_price_ticks=100
    )


def _reserve(gate: risk.AdmissionGate, view: object) -> object:
    return gate.reserve(
        risk.RiskContext(venue=1, account=1, strategy=1, underlying=1, instrument=1),
        risk.NewOrderInput(
            instrument_id=1,
            kind=risk.InstrumentKind.LinearFutureOrPerp,
            side=risk.Side.Buy,
            qty_lots=10,
            limit_price_ticks=110,
            mark_price_ticks=100,
            index_price_ticks=100,
        ),
        view,
        risk.ScopeExposureSnapshot(),
        FEE,
    )


def test_isolated_position_lifecycle() -> None:
    gate = _gate()
    snap = risk.AccountSnapshot(cash_quanta=10_000, collateral_quanta=10_000)
    assert gate.margin_bucket(1, 1) == risk.MarginBucket.pool(0)
    assert gate.set_margin_mode(1, 1, risk.MarginMode.Isolated, snap).is_approved()
    assert gate.margin_bucket(1, 1) == OWN
    assert (OWN.is_isolated, OWN.id) == (True, 1)

    missing = _reserve(gate, snap)
    assert isinstance(missing, risk.RiskVerdict)
    assert missing.reason == risk.RejectReason.InvalidState
    snap.set_isolated_margin(1, risk.IsolatedMargin())
    hold = _reserve(gate, snap)
    assert isinstance(hold, risk.Hold)
    assert gate.isolated_reserved(1, 1) == (100, 0)
    in_use = gate.set_margin_mode(1, 1, risk.MarginMode.Cross, snap)
    assert in_use.reason == risk.RejectReason.MarginModeInUse
    hold.rollback()

    moved = gate.settle_isolated_fill(1, risk.IsolatedFill(1, risk.Side.Buy, 10, 100, 100))
    assert isinstance(moved, risk.IsolatedSettlement)
    assert (moved.opened_lots, moved.from_pool_quanta, moved.margin_quanta) == (10, 100, 100)
    closed = gate.settle_isolated_fill(
        1,
        risk.IsolatedFill(
            1, risk.Side.Sell, 10, 90, 90, position_lots=10, margin_quanta=100,
            realized_pnl_quanta=-120,
        ),
    )
    assert isinstance(closed, risk.IsolatedSettlement)
    assert (closed.to_pool_quanta, closed.margin_quanta, closed.shortfall_quanta) == (0, 0, 20)

    own = risk.IsolatedMargin(120, _position(10))
    snap = risk.AccountSnapshot(10_000, 10_000, isolated={1: own})
    assert gate.check_isolated_deposit(1, 1, 10_000, snap, FEE).is_approved()
    short = gate.check_isolated_deposit(1, 1, 10_001, snap, FEE)
    assert short.reason == risk.RejectReason.InsufficientCollateral
    assert gate.check_isolated_withdrawal(1, 1, 20, 0, snap, FEE).is_approved()
    for amount, requirement in ((21, 0), (20, 101)):
        rejected = gate.check_isolated_withdrawal(1, 1, amount, requirement, snap, FEE)
        assert rejected.reason == risk.RejectReason.IsolatedMarginInsufficient

    margin = gate.bucket_margin(1, OWN, snap, FEE)
    assert isinstance(margin, risk.BucketMargin)
    assert (margin.collateral_quanta, margin.free_quanta) == (120, 20)
    assert margin.margin == risk.MarginResult(100, 50, 100)
    margins = gate.account_margins(1, 0, snap, FEE)
    assert isinstance(margins, list)
    assert margins[0] == margin
    assert [m.bucket for m in margins] == [OWN, risk.MarginBucket.pool(0)]
    unknown = gate.bucket_margin(1, risk.MarginBucket.isolated(2), snap, FEE)
    assert isinstance(unknown, risk.RiskVerdict)
    assert unknown.reason == risk.RejectReason.MarginModeUnsupported


def test_modes_are_saved_and_restored() -> None:
    gate = _gate()
    assert gate.restore_margin_mode(1, 1, risk.MarginMode.IsolatedNoWithdrawal).is_approved()
    restored = _gate()
    for account, instrument, mode in gate.margin_modes():
        assert restored.restore_margin_mode(account, instrument, mode).is_approved()
    assert restored.margin_mode(1, 1) == risk.MarginMode.IsolatedNoWithdrawal
    assert restored.margin_mode(1, 2) == risk.MarginMode.Cross
    snap = risk.AccountSnapshot(10_000, 10_000, isolated={1: risk.IsolatedMargin(500, _position(10))})
    blocked = restored.check_isolated_withdrawal(1, 1, 1, 0, snap, FEE)
    assert blocked.reason == risk.RejectReason.IsolatedWithdrawalNotAllowed
    assert restored.check_isolated_deposit(1, 1, 1, snap, FEE).is_approved()


class View:
    def cash_quanta(self, account: int) -> int:
        return 10_000

    collateral_quanta = cash_quanta

    def base_quanta(self, account: int, asset: int) -> int:
        return 0

    position_lots = base_quanta
    basis_quanta = base_quanta

    def open_positions(self, account: int) -> list[risk.PositionEntry]:
        return []


class IsolatedView(View):
    def isolated_margin(self, account: int, instrument: int) -> risk.IsolatedMargin:
        return risk.IsolatedMargin()


def test_callback_views() -> None:
    gate = _gate()
    assert gate.set_margin_mode(1, 1, risk.MarginMode.Isolated, View()).is_approved()
    with pytest.raises(risk.HostViewError):
        _reserve(gate, View())
    hold = _reserve(gate, IsolatedView())
    assert isinstance(hold, risk.Hold)
    hold.rollback()
