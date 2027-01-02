"""Issue #270: several independent collateral pools per account."""

from __future__ import annotations

from typing import Optional, Sequence

import pytest

import risk_rs as risk

ALT = risk.CollateralPool(7, asset_id=9, cash_quantum=1)


def _gate() -> risk.AdmissionGate:
    gate, _ = risk.AdmissionGate.create(
        risk.AdmissionGateConfig(), risk.LinearTierTable.flat(1_000, 500, 1)
    )
    gate.register_collateral_pool(ALT, risk.LinearTierTable.flat(1_000, 500, 1))
    gate.assign_instrument_pool(1, 0)
    gate.assign_instrument_pool(2, ALT.pool_id)
    return gate


def _reserve(
    gate: risk.AdmissionGate,
    acct: object,
    instrument: int,
    oracle: object = None,
) -> object:
    ctx = risk.RiskContext(
        venue=1, account=1, strategy=1, underlying=1, instrument=instrument
    )
    order = risk.NewOrderInput(
        instrument_id=instrument,
        kind=risk.InstrumentKind.LinearFutureOrPerp,
        side=risk.Side.Buy,
        qty_lots=10,
        limit_price_ticks=110,
        lot_size=1,
        contract_num=1,
        contract_den=1,
        mark_price_ticks=100,
        index_price_ticks=100,
        tick_size=1,
    )
    return gate.reserve(
        ctx,
        order,
        acct,  # type: ignore[arg-type]
        risk.ScopeExposureSnapshot(),
        risk.ZeroFeeModel(),
        oracle=oracle,  # type: ignore[arg-type]
    )


def test_each_pool_backs_only_its_orders() -> None:
    gate = _gate()
    main = risk.AccountSnapshot(cash_quanta=10_000, collateral_quanta=10_000)
    alt = risk.AccountSnapshot(
        cash_quanta=10_000, collateral_quanta=10_000, pool_id=ALT.pool_id
    )
    assert alt.pool_id == 7
    assert not isinstance(_reserve(gate, main, 2), risk.Hold)

    hold = _reserve(gate, alt, 2)
    assert isinstance(hold, risk.Hold)
    assert hold.pool_id == 7
    assert gate.pool_reserved(1, 7) == (100, 0)
    assert gate.account_reserved(1) == (0, 0)
    hold.commit(5)
    assert gate.order_pool(5) == 7
    with pytest.raises(risk.InvalidConfigError):
        gate.change_instrument_pool(2, 0, {1: 0})
    gate.release(5)
    assert gate.pool_reserved(1, 7) == (0, 0)
    with pytest.raises(risk.InvalidConfigError):
        gate.change_instrument_pool(2, 0, {1: 3})
    with pytest.raises(risk.InvalidInputError):
        gate.change_instrument_pool(2, 0, {})
    gate.change_instrument_pool(2, 0, {1: 0})
    assert gate.instrument_pool(2) == 0


def test_leverage_uses_the_pool_of_the_instrument() -> None:
    gate = _gate()
    fee = risk.ZeroFeeModel()
    half = risk.Leverage(2, 1)
    main = risk.AccountSnapshot(cash_quanta=10_000, collateral_quanta=10_000)
    alt = risk.AccountSnapshot(
        cash_quanta=10_000, collateral_quanta=10_000, pool_id=ALT.pool_id
    )
    assert not gate.set_leverage(1, 2, half, main, fee).is_approved()
    assert gate.set_leverage(1, 2, half, alt, fee).is_approved()
    assert gate.set_leverage(1, 2, None, PoolView(), fee).is_approved()
    assert gate.set_leverage(1, 2, half, PoolView(), fee).is_approved()
    gate.change_instrument_pool(2, 0, {1: 0})
    assert gate.leverages() == [(1, 2, half)]


def test_configuration_round_trip() -> None:
    gate = _gate()
    gate.set_pool_valuation(7, 3, 2)
    assert gate.collateral_pools() == [
        (risk.CollateralPool(0), None),
        (ALT, (3, 2)),
    ]
    assert gate.instrument_pools() == {1: 0, 2: 7}
    gate.clear_pool_valuation(7)
    assert gate.collateral_pools()[1][1] is None
    assert gate.instrument_pool(3) is None
    with pytest.raises(risk.InvalidConfigError):
        gate.register_collateral_pool(ALT, risk.LinearTierTable.flat(1_000, 500, 1))
    gate.set_default_pool_asset(4)
    assert gate.collateral_pools()[0][0].asset_id == 4
    result = _reserve(gate, risk.AccountSnapshot(), 3)
    assert isinstance(result, risk.RiskVerdict)
    assert result.reason == risk.RejectReason.InstrumentPoolUnassigned


class LegacyView:
    def cash_quanta(self, account: int) -> int:
        return 10_000

    def collateral_quanta(self, account: int) -> int:
        return 10_000

    def base_quanta(self, account: int, asset: int) -> int:
        return 0

    def position_lots(self, account: int, instrument: int) -> int:
        return 0

    def basis_quanta(self, account: int, instrument: int) -> int:
        return 0

    def open_positions(self, account: int) -> list[risk.PositionEntry]:
        return []


class PoolView(LegacyView):
    def pool_cash_quanta(self, account: int, pool: int) -> int:
        return 10_000 if pool == 7 else 0

    pool_collateral_quanta = pool_cash_quanta

    def pool_open_positions(self, account: int, pool: int) -> list[risk.PositionEntry]:
        return []


def test_callback_views() -> None:
    gate = _gate()
    hold = _reserve(gate, LegacyView(), 1)
    assert isinstance(hold, risk.Hold)
    hold.rollback()
    with pytest.raises(AttributeError):
        _reserve(gate, LegacyView(), 2)
    hold = _reserve(gate, PoolView(), 2)
    assert isinstance(hold, risk.Hold)
    hold.rollback()


def test_callback_oracle_receives_the_pool() -> None:
    seen: list[Optional[risk.CollateralPool]] = []

    class Oracle:
        def fill_subset_semantics(self) -> risk.FillSubsetSemantics:
            return risk.FillSubsetSemantics.WorstCaseFillSubset

        def evaluate_margin(
            self,
            account: int,
            collateral: int,
            fee_treatment: risk.FeeTreatment,
            positions: Sequence[risk.PositionEntry],
            resting: Sequence[risk.RestingOrderExposure],
            candidate: Optional[risk.NewOrderInput],
            pool: Optional[risk.CollateralPool] = None,
        ) -> risk.MarginResult:
            seen.append(pool)
            return risk.MarginResult(0, 0, 0)

    gate = _gate()
    for instrument in (1, 2):
        hold = _reserve(gate, PoolView(), instrument, Oracle())
        assert isinstance(hold, risk.Hold)
        hold.rollback()
    assert set(seen) == {None, ALT}


@pytest.mark.skipif(not risk.HAS_MARGIN_ORACLE, reason="built without margin")
def test_tier_table_oracle_is_bound_to_its_pool() -> None:
    table = risk.LinearTierTable.flat(1_000, 500, 1)
    oracle = risk.MarginRsOracle.from_tier_table(table, pool=ALT, asset_code="USDT")
    assert oracle.pool == ALT
    assert risk.MarginRsOracle.from_tier_table(table).pool == risk.CollateralPool(0)


@pytest.mark.skipif(not risk.HAS_MARGIN_ORACLE, reason="built without margin")
def test_margin_oracle_is_bound_to_its_pool() -> None:
    oracle = risk.MarginRsOracle(
        [risk.LinearMarginTier(0, 1_000, 500)], pool=ALT, asset_code="USDT"
    )
    assert oracle.pool == ALT
    fee = risk.FeeTreatment.RestingFeesIncluded
    oracle.evaluate_margin(1, 0, fee, [], [], pool=ALT)
    with pytest.raises(risk.InvalidInputError):
        oracle.evaluate_margin(1, 0, fee, [], [])
