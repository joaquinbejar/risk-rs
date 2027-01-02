import pytest
import risk_rs as risk

CTX = risk.RiskContext(venue=1, account=1, strategy=1, underlying=1, instrument=100)
CAUSE = risk.ReduceOnlyCause


def _order(side: risk.Side, qty_lots: int = 2) -> risk.NewOrderInput:
    return risk.NewOrderInput(
        instrument_id=100,
        kind=risk.InstrumentKind.LinearFutureOrPerp,
        side=side,
        qty_lots=qty_lots,
        limit_price_ticks=1_000,
        mark_price_ticks=1_000,
        index_price_ticks=1_000,
    )


def test_reject_reason_codes() -> None:
    assert int(risk.RejectReason.ReduceOnlySessionClosed) == 48
    assert int(risk.RejectReason.ReduceOnlyVenueNotice) == 49
    assert int(risk.RejectReason.ReduceOnlyRulesExpired) == 50
    assert int(risk.RejectReason.ReduceOnlyHostDefined) == 51


def test_hierarchical_gate_causes_and_expiry() -> None:
    gate = risk.HierarchicalGate()
    ledger = risk.ScopeOrderLedger()
    scope = risk.ScopeExposureSnapshot()

    def reason(side: risk.Side, now: int) -> risk.RejectReason | None:
        return gate.evaluate(CTX, _order(side), 10, 0, scope, ledger, now=now).reason

    assert reason(risk.Side.Buy, 0) is None
    assert gate.set_reduce_only_cause(100, CAUSE.VenueNotice) is True
    assert gate.set_reduce_only_cause(100, CAUSE.VenueNotice) is False
    assert gate.set_market_rules_expiry(100, 50) is True
    assert gate.reduce_only_causes(100, 49) == [CAUSE.VenueNotice]
    assert gate.reduce_only_causes(100, 50) == [CAUSE.VenueNotice, CAUSE.RulesExpired]
    assert reason(risk.Side.Buy, 50) == risk.RejectReason.ReduceOnlyVenueNotice
    assert reason(risk.Side.Sell, 50) is None
    assert gate.clear_reduce_only_cause(100, CAUSE.VenueNotice) is True
    assert reason(risk.Side.Buy, 49) is None
    assert reason(risk.Side.Buy, 50) == risk.RejectReason.ReduceOnlyRulesExpired
    assert gate.set_market_rules_expiry(100, None) is True
    assert reason(risk.Side.Buy, 50) is None
    with pytest.raises(risk.InvalidInputError):
        gate.set_reduce_only_cause(100, CAUSE.RulesExpired)


def test_admission_gate_causes_and_exposure_query() -> None:
    gate, _ = risk.AdmissionGate.create(
        risk.AdmissionGateConfig(), risk.LinearTierTable.flat(im_bps=1_000, mm_bps=500)
    )
    acct = risk.AccountSnapshot(cash_quanta=100_000, collateral_quanta=100_000)
    scope = risk.ScopeExposureSnapshot()
    fee = risk.ZeroFeeModel()
    for order_id, side in ((1, risk.Side.Sell), (2, risk.Side.Buy)):
        hold = gate.reserve(CTX, _order(side), acct, scope, fee)
        assert isinstance(hold, risk.Hold)
        hold.commit(order_id)

    assert gate.hierarchy_set_reduce_only_cause(100, CAUSE.SessionClosed) is True
    assert gate.hierarchy_set_market_rules_expiry(100, 10) is True
    assert gate.hierarchy_reduce_only_causes(100, 10) == [CAUSE.SessionClosed, CAUSE.RulesExpired]
    verdict = gate.reserve(CTX, _order(risk.Side.Buy), acct, scope, fee)
    assert isinstance(verdict, risk.RiskVerdict)
    assert verdict.reason == risk.RejectReason.ReduceOnlySessionClosed
    assert gate.hierarchy_clear_reduce_only_cause(100, CAUSE.SessionClosed) is True

    orders = gate.exposure_adding_orders(100, {1: 2})
    assert [(o.order_id, o.account, o.side, o.remaining_lots) for o in orders] == [
        (2, 1, risk.Side.Buy, 2)
    ]
    assert orders[0].pending_cancel is False
    assert [o.order_id for o in gate.exposure_adding_orders(100, {1: 0})] == [1, 2]
    with pytest.raises(risk.InvalidInputError):
        gate.exposure_adding_orders(100, {})
