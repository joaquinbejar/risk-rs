import pytest
import risk_rs as risk


def test_exception_hierarchy() -> None:
    assert issubclass(risk.InvalidConfigError, risk.RiskRsError)
    assert issubclass(risk.InvalidInputError, risk.RiskRsError)
    assert issubclass(risk.ArithmeticOverflowError, risk.RiskRsError)
    assert issubclass(risk.HostViewError, risk.RiskRsError)
    assert issubclass(risk.FeeModelError, risk.RiskRsError)
    assert issubclass(risk.MarginOracleError, risk.RiskRsError)
    assert issubclass(risk.OrderNotFoundError, risk.RiskRsError)
    assert issubclass(risk.ReconciliationError, risk.RiskRsError)
    assert issubclass(risk.HoldError, risk.RiskRsError)
    assert issubclass(risk.HoldTableFullError, risk.RiskRsError)
    assert issubclass(risk.PrivilegedCapError, risk.RiskRsError)
    assert issubclass(risk.AnalyticsError, risk.RiskRsError)
    assert issubclass(risk.NotPositiveDefiniteError, risk.AnalyticsError)
    assert issubclass(risk.NonMonotoneExpansionError, risk.AnalyticsError)
    assert issubclass(risk.ConvergenceFailedError, risk.AnalyticsError)
    assert issubclass(risk.NonFiniteResultError, risk.AnalyticsError)


def test_enums_completeness_and_hashability() -> None:
    reject_names = [
        "ZeroQuantity",
        "KillSwitchHalted",
        "ReduceOnlyRequired",
        "OrderQtyExceeded",
        "PositionLimitExceeded",
        "MaxOpenOrdersExceeded",
        "ArithmeticOverflow",
        "OrderNotionalExceeded",
        "GrossNotionalExceeded",
        "NetNotionalExceeded",
        "LeverageExceeded",
        "RateLimitExceeded",
        "OtrLimitExceeded",
        "PriceBandExceeded",
        "CircuitBreakerTripped",
        "StaleMarketData",
        "LookAheadMarketData",
        "ShortLocateInsufficient",
        "InsufficientCollateral",
        "InsufficientCash",
        "GreeksLimitExceeded",
        "ConcentrationLimitExceeded",
        "StressBudgetExceeded",
        "FeeUncertified",
        "InvalidState",
        "InstrumentRestricted",
    ]
    assert len(reject_names) == 26
    reasons = {getattr(risk.RejectReason, name) for name in reject_names}
    assert len(reasons) == 26

    commit_names = [
        "Committed",
        "RolledBackStale",
        "RolledBackResizeTargetMissing",
        "RolledBackDuplicateOrderId",
    ]
    assert len({getattr(risk.CommitOutcome, name) for name in commit_names}) == 4

    assert risk.KillSwitchMode.Active.stricter(risk.KillSwitchMode.ReduceOnly) == risk.KillSwitchMode.ReduceOnly
    assert risk.KillSwitchMode.ReduceOnly.stricter(risk.KillSwitchMode.Halted) == risk.KillSwitchMode.Halted


def test_risk_verdict_truthiness_forbidden() -> None:
    approved = risk.RiskVerdict.approved_verdict()
    rejected = risk.RiskVerdict.rejected(risk.RejectReason.OrderQtyExceeded)

    assert approved.approved is True
    assert approved.is_approved() is True
    assert approved.reason is None

    assert rejected.approved is False
    assert rejected.is_approved() is False
    assert rejected.reason == risk.RejectReason.OrderQtyExceeded

    with pytest.raises(TypeError, match="not truth-testable"):
        bool(approved)
    with pytest.raises(TypeError, match="not truth-testable"):
        if approved:
            pass
    with pytest.raises(TypeError, match="not truth-testable"):
        bool(rejected)
    with pytest.raises(TypeError, match="not truth-testable"):
        if rejected:
            pass


def test_pre_trade_gate_and_128bit_precision() -> None:
    gate = risk.PreTradeGate()
    gate.set_limits(1, risk.OrderLimits(max_order_qty=10, max_position_abs=15, max_open_orders=3))

    ok = gate.evaluate(risk.OrderCheckInput(instrument_id=1, side=risk.Side.Buy, qty=5, current_position=5))
    assert ok.is_approved()

    qty_err = gate.evaluate(risk.OrderCheckInput(instrument_id=1, side=risk.Side.Buy, qty=11))
    assert not qty_err.is_approved()
    assert qty_err.reason == risk.RejectReason.OrderQtyExceeded

    pos_err = gate.evaluate(risk.OrderCheckInput(instrument_id=1, side=risk.Side.Buy, qty=8, current_position=10))
    assert pos_err.reason == risk.RejectReason.PositionLimitExceeded

    gate.set_instrument_mode(1, risk.KillSwitchMode.ReduceOnly)
    red_ok = gate.evaluate(risk.OrderCheckInput(instrument_id=1, side=risk.Side.Sell, qty=5, current_position=10))
    assert red_ok.is_approved()
    inc_err = gate.evaluate(risk.OrderCheckInput(instrument_id=1, side=risk.Side.Buy, qty=5, current_position=10))
    assert inc_err.reason == risk.RejectReason.ReduceOnlyRequired

    # 128-bit integer precision preserved cleanly
    big_limit = (1 << 120) + 7
    gate.set_instrument_mode(2, risk.KillSwitchMode.Active)
    gate.set_limits(2, risk.OrderLimits(max_position_abs=big_limit))
    v_big = gate.evaluate(risk.OrderCheckInput(instrument_id=2, side=risk.Side.Buy, qty=7, current_position=(1 << 120)))
    assert v_big.is_approved()


def test_hierarchical_gate_and_reconciliation() -> None:
    hgate = risk.HierarchicalGate()
    hgate.set_scope_limits(
        risk.ScopeKey.global_scope(),
        risk.ScopeLimits(max_order_qty=10, price_band_bps=500, max_md_age_ns=1_000),
    )
    hgate.set_scope_limits(
        risk.ScopeKey.account(7),
        risk.ScopeLimits(
            max_order_qty=20,  # child cannot relax parent limit of 10
            aggregates=risk.ScopeAggregateThresholds(max_open_orders=2),
        ),
    )

    ctx = risk.RiskContext(venue=1, account=7, strategy=3, underlying=9, instrument=100)
    order = risk.NewOrderInput(
        instrument_id=100,
        kind=risk.InstrumentKind.LinearFutureOrPerp,
        side=risk.Side.Buy,
        qty_lots=8,
        limit_price_ticks=10_200,
        mark_price_ticks=10_000,
        index_price_ticks=10_000,
    )
    quote = risk.ReferenceQuote(index_ticks=10_000, timestamp=500, mark_ticks=10_000)
    scope_exp = risk.ScopeExposureSnapshot()
    ledger = risk.ScopeOrderLedger()

    v = hgate.evaluate(ctx, order, 0, 0, scope_exp, ledger, quote=quote, now=1_000)
    assert v.is_approved()

    rule = hgate.compile_rule(ctx)
    v_comp = hgate.evaluate_compiled(rule, ctx, order, 0, 0, scope_exp, ledger, quote=quote, now=1_000)
    assert v_comp.is_approved()

    too_big = risk.NewOrderInput(
        instrument_id=100,
        kind=risk.InstrumentKind.LinearFutureOrPerp,
        side=risk.Side.Buy,
        qty_lots=11,
        limit_price_ticks=10_000,
    )
    assert hgate.evaluate(ctx, too_big, 0, 0, scope_exp, ledger, quote=quote, now=1_000).reason == risk.RejectReason.OrderQtyExceeded

    ledger.record_commit(ctx.scope_chain())
    ledger.reconcile_scope_orders([(risk.ScopeKey.account(7), 1)])
    with pytest.raises(risk.ReconciliationError):
        ledger.reconcile_scope_orders([(risk.ScopeKey.account(7), 2)])


def test_risk_monitor_actions() -> None:
    cfg = risk.RiskMonitorConfig(
        scope=risk.ScopeKey.global_scope(),
        reject_burst_limit=1,
        cancel_increasing_on_loss_trip=True,
    )
    mon = risk.RiskMonitor(cfg, initial_equity=10_000, now=0)
    actions = mon.on_reject(10)
    assert len(actions) == 3
    assert actions[0].kind == "SetKillSwitch"
    assert actions[0].mode == risk.KillSwitchMode.Halted
    assert actions[1].kind == "CancelAllResting"
    assert actions[1].filter == risk.KillSwitchActionFilter.All
    assert actions[2].kind == "EmitAlert"
    assert actions[2].code == "REJECT_BURST"
    assert mon.on_reject(20) == []

    cfg2 = risk.RiskMonitorConfig(
        max_intraday_drawdown_quanta=500,
        loss_trip_mode=risk.KillSwitchMode.ReduceOnly,
        cancel_increasing_on_loss_trip=False,
    )
    mon2 = risk.RiskMonitor(cfg2, initial_equity=10_000, now=0)
    assert mon2.on_equity_update(9_600) == []
    dd_actions = mon2.on_equity_update(9_400)
    assert len(dd_actions) == 2
    assert dd_actions[0].mode == risk.KillSwitchMode.ReduceOnly
    assert dd_actions[1].code == "INTRADAY_DRAWDOWN_BREACH"


def test_rate_limiters_borrow_and_luld() -> None:
    tb = risk.ScaledTokenBucket(capacity=2, rate_per_sec=1, initial_ts=0, exempt_cancels=True)
    assert tb.try_consume(0, cost=1) is True
    assert tb.try_consume(0, cost=1) is True
    assert tb.try_consume(0, cost=1) is False
    assert tb.try_consume(0, cost=1, is_cancel=True) is True
    assert tb.try_consume(1_000_000_000, cost=1) is True

    rw = risk.RingSlidingWindow(max_commands=2, window_ns=100, exempt_cancels=True)
    assert rw.check_and_record(10) is True
    assert rw.check_and_record(20) is True
    assert rw.check_and_record(30) is False
    assert rw.check_and_record(110) is True

    bw = risk.BucketedSlidingWindow(max_commands=2, window_ns=100, num_buckets=10)
    assert bw.check_and_record(10) is True
    assert bw.check_and_record(20) is True
    assert bw.check_and_record(30) is False

    bt = risk.BorrowTracker()
    bt.set_allocated_borrow(1, 2, 50)
    assert bt.check_short_locate(1, 2, 0, 10, 40).is_approved()
    assert bt.check_short_locate(1, 2, 0, 10, 41).reason == risk.RejectReason.ShortLocateInsufficient

    luld = risk.LuldBreaker(threshold_bps=500, window_ns=1_000, cooldown_ns=5_000, initial_price_ticks=10_000, now=0)
    assert luld.observe_price(10_400, 100).is_approved()
    assert luld.observe_price(10_600, 200).reason == risk.RejectReason.CircuitBreakerTripped
    assert luld.is_halted(1_000) is True
    assert luld.is_halted(6_000) is False

    otr = risk.OtrConfig(free_allowance=2, max_ratio=5, exempt_reduce_only=True)
    assert risk.check_otr(6, 1, otr) is True
    assert risk.check_otr(7, 1, otr) is False
