import pytest
import risk_rs as risk

CTX = risk.RiskContext(venue=1, account=1, strategy=1, underlying=1, instrument=100)


def _check(
    gate: risk.AdmissionGate, side: risk.Side, collateral: int, now: int, lots: int = 0
) -> risk.RejectReason | None:
    order = risk.NewOrderInput(
        instrument_id=100,
        kind=risk.InstrumentKind.LinearFutureOrPerp,
        side=side,
        qty_lots=10,
        limit_price_ticks=1_000,
        mark_price_ticks=1_000,
        index_price_ticks=1_000,
    )
    position = risk.PositionEntry(
        100, risk.InstrumentKind.LinearFutureOrPerp, lots, 0, 1_000, index_price_ticks=1_000
    )
    account = risk.AccountSnapshot(
        cash_quanta=collateral,
        collateral_quanta=collateral,
        positions=[position] if lots else [],
    )
    result = gate.reserve(
        CTX, order, account, risk.ScopeExposureSnapshot(), risk.ZeroFeeModel(), now=now
    )
    if isinstance(result, risk.Hold):
        result.rollback()
        return None
    return result.reason


def test_funding_reserve_and_limits() -> None:
    gate, _ = risk.AdmissionGate.create(
        risk.AdmissionGateConfig(initial_order_capacity=16),
        risk.LinearTierTable.flat(im_bps=1_000, mm_bps=500, cash_quantum=1),
    )
    rate = risk.FundingRate(2, 200)
    assert (rate.num, rate.den) == (1, 100)
    with pytest.raises(risk.InvalidConfigError):
        risk.FundingRate(1, 0)
    index = risk.TimedPrice(2_000, 1_000)
    data = risk.FundingData(rate, timestamp=1_000, next_payment=1_100, index_price=index)
    assert (data.rate, data.timestamp, data.next_payment) == (rate, 1_000, 1_100)
    assert data.index_price == index
    with pytest.raises(risk.InvalidInputError):
        gate.update_funding(100, data)
    with pytest.raises(risk.InvalidConfigError):
        gate.set_funding(100, risk.FundingConfig(reserve_payments=3), data)

    limit = risk.FundingPaidLimit(300, risk.FundingPaidMode.Gross)
    config = risk.FundingConfig(
        reserve_payments=3,
        payment_interval_ns=100,
        max_paid=limit,
        max_rate_age_ns=50,
        max_index_age_ns=50,
    )
    assert config.max_rate is None
    assert config.max_paid == limit
    assert (limit.max_quanta, limit.mode) == (300, risk.FundingPaidMode.Gross)
    gate.set_funding(100, config, data)

    # Ten per cent of the mark and three payments of one per cent of the index.
    buy, sell, reasons = risk.Side.Buy, risk.Side.Sell, risk.RejectReason
    assert _check(gate, buy, 1_600, 1_000) is None
    assert _check(gate, buy, 1_599, 1_000) == reasons.InsufficientCollateral
    assert _check(gate, sell, 1_000, 1_000) is None
    assert _check(gate, sell, 1_000, 1_051) == reasons.StaleFundingRate
    assert _check(gate, sell, 1_000, 999) == reasons.LookAheadFundingRate

    payment = risk.FundingPayment(id=5, timestamp=1_100, position_lots=10, amount_quanta=300)
    assert gate.record_funding_payment(1, 100, payment)
    assert not gate.record_funding_payment(1, 100, payment)
    paid = gate.funding_paid(1, 100)
    assert (paid.paid_quanta, paid.received_quanta, paid.last_payment_id) == (300, 0, 5)
    terms = gate.funding_terms(1, 100)
    assert terms is not None
    assert (terms.rate, terms.payments, terms.index_price_ticks) == (rate, 2, 2_000)
    assert _check(gate, buy, 10_000, 1_000, lots=10) == reasons.FundingPaidExceeded
    assert _check(gate, sell, 0, 1_000, lots=10) is None
    assert gate.restart_funding_counters(1, 100)
    assert gate.funding_paid(1, 100).last_payment_id is None
    assert _check(gate, buy, 2_800, 1_000, lots=10) is None
    assert _check(gate, buy, 2_799, 1_000, lots=10) == reasons.InsufficientCollateral

    gate.set_funding(100, risk.FundingConfig(max_rate=rate, max_rate_age_ns=50), data)
    assert gate.funding_terms(1, 100) is None
    assert _check(gate, buy, 10_000, 1_000) == reasons.FundingRateExceeded
    assert _check(gate, sell, 10_000, 1_000) is None
    lower = risk.FundingRate(1, 101)
    assert not gate.update_funding(100, risk.FundingData(lower, 999, 1_100, index))
    assert gate.update_funding(100, risk.FundingData(lower, 1_001, 1_100, index))
    assert _check(gate, buy, 10_000, 1_001) is None
    assert gate.clear_funding(100)
    assert not gate.clear_funding(100)
