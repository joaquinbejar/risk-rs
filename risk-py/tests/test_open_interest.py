import pytest
import risk_rs as risk

CTX = risk.RiskContext(venue=1, account=1, strategy=1, underlying=1, instrument=100)
ACCT = risk.AccountSnapshot(cash_quanta=1_000_000, collateral_quanta=1_000_000)


def _reserve(gate: risk.AdmissionGate, now: int) -> risk.Hold | risk.RiskVerdict:
    order = risk.NewOrderInput(
        instrument_id=100,
        kind=risk.InstrumentKind.LinearFutureOrPerp,
        side=risk.Side.Buy,
        qty_lots=10,
        limit_price_ticks=100,
        mark_price_ticks=100,
        index_price_ticks=100,
    )
    return gate.reserve(CTX, order, ACCT, risk.ScopeExposureSnapshot(), risk.ZeroFeeModel(), now=now)


def _reason(result: risk.Hold | risk.RiskVerdict) -> risk.RejectReason | None:
    assert isinstance(result, risk.RiskVerdict)
    return result.reason


def test_open_interest_limit() -> None:
    assert int(risk.RejectReason.OpenInterestCapExceeded) == 54
    assert int(risk.RejectReason.OpenInterestDataUnavailable) == 55
    assert int(risk.RejectReason.OpenInterestDataFromFuture) == 56

    gate, _ = risk.AdmissionGate.create(
        risk.AdmissionGateConfig(initial_order_capacity=16),
        risk.LinearTierTable.flat(im_bps=1_000, mm_bps=500, cash_quantum=1),
    )
    assert gate.open_interest_usage(100) is None
    with pytest.raises(risk.InvalidInputError):
        gate.update_open_interest(100, 0, 20, 1)

    config = risk.OpenInterestConfig(max_data_age_ns=100)
    assert config.unit == risk.OpenInterestUnit.Lots
    assert config.source == risk.OpenInterestSource.ConservativeEstimate
    gate.set_open_interest_limit(100, config)
    assert _reason(_reserve(gate, 1_000)) == risk.RejectReason.OpenInterestDataUnavailable

    assert gate.update_open_interest(100, 11, 20, 1_000)
    assert not gate.update_open_interest(100, 0, 20, 999)
    assert _reason(_reserve(gate, 1_000)) == risk.RejectReason.OpenInterestCapExceeded
    assert _reason(_reserve(gate, 999)) == risk.RejectReason.OpenInterestDataFromFuture

    assert gate.update_open_interest(100, 10, 20, 1_001)
    hold = _reserve(gate, 1_001)
    assert isinstance(hold, risk.Hold)
    hold.commit(1)
    gate.on_fill_at(1, filled_lots=4, fill_cash_quanta=0, fee_quanta=0, fill_time=1_002)
    usage = gate.open_interest_usage(100, account=1)
    assert usage is not None
    assert (usage.resting_lots, usage.unconfirmed_fill_lots) == (6, 4)
    assert gate.update_open_interest(100, 14, 20, 1_003)
    usage = gate.open_interest_usage(100)
    assert usage is not None
    assert (usage.resting_lots, usage.unconfirmed_fill_lots) == (6, 0)

    gate.set_open_interest_limit(
        100,
        risk.OpenInterestConfig(
            max_data_age_ns=100, source=risk.OpenInterestSource.AccountCapacity
        ),
    )
    assert gate.update_account_open_interest_capacity(1, 100, 15, 1_003)
    assert _reason(_reserve(gate, 1_003)) == risk.RejectReason.OpenInterestCapExceeded
    gate.acknowledge_untimed_open_interest_fills(100)
    gate.clear_open_interest_data(100)
    assert _reason(_reserve(gate, 1_003)) == risk.RejectReason.OpenInterestDataUnavailable
    gate.set_open_interest_limit(100, None)
    assert isinstance(_reserve(gate, 1_003), risk.Hold)
