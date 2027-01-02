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
        "LeverageAboveMaximum",
        "InstrumentPoolUnassigned",
        "PoolValuationMissing",
        "CollateralPoolMismatch",
        "ActionQuotaExceeded",
        "OpenOrderLimitExceeded",
        "ProtectiveOrderLimitExceeded",
        "OraclePriceMissing",
        "MarkPriceMissing",
        "LookAheadOraclePrice",
        "LookAheadMarkPrice",
        "StaleOraclePrice",
        "StaleMarkPrice",
        "MarkOracleBandExceeded",
        "OracleBandExceeded",
        "MarkBandExceeded",
        "ReduceOnlySessionClosed",
        "ReduceOnlyVenueNotice",
        "ReduceOnlyRulesExpired",
        "ReduceOnlyHostDefined",
        "OpenInterestCapExceeded",
        "OpenInterestDataUnavailable",
        "OpenInterestDataFromFuture",
        "MarginModeInUse",
        "MarginModeUnsupported",
        "IsolatedWithdrawalNotAllowed",
        "IsolatedMarginInsufficient",
        "LiquidationTooClose",
        "LiquidationPriceUnknown",
        "BeyondLiquidationPrice",
        "FundingRateExceeded",
        "FundingPaidExceeded",
        "StaleFundingRate",
        "LookAheadFundingRate",
    ]
    reasons = {getattr(risk.RejectReason, name) for name in reject_names}
    assert len(reasons) == len(reject_names)
    assert risk.RejectReason.LeverageAboveMaximum == 27
    assert risk.RejectReason.InstrumentPoolUnassigned == 29
    assert risk.RejectReason.PoolValuationMissing == 30
    assert risk.RejectReason.CollateralPoolMismatch == 31
    assert risk.RejectReason.ActionQuotaExceeded == 35
    assert risk.RejectReason.OpenOrderLimitExceeded == 36
    assert risk.RejectReason.ProtectiveOrderLimitExceeded == 37
    assert risk.RejectReason.OraclePriceMissing == 38
    assert risk.RejectReason.MarkPriceMissing == 39
    assert risk.RejectReason.LookAheadOraclePrice == 40
    assert risk.RejectReason.LookAheadMarkPrice == 41
    assert risk.RejectReason.StaleOraclePrice == 42
    assert risk.RejectReason.StaleMarkPrice == 43
    assert risk.RejectReason.MarkOracleBandExceeded == 44
    assert risk.RejectReason.OracleBandExceeded == 45
    assert risk.RejectReason.MarkBandExceeded == 46
    assert risk.RejectReason.ReduceOnlySessionClosed == 48
    assert risk.RejectReason.ReduceOnlyVenueNotice == 49
    assert risk.RejectReason.ReduceOnlyRulesExpired == 50
    assert risk.RejectReason.ReduceOnlyHostDefined == 51
    assert risk.RejectReason.OpenInterestCapExceeded == 54
    assert risk.RejectReason.OpenInterestDataUnavailable == 55
    assert risk.RejectReason.OpenInterestDataFromFuture == 56
    assert risk.RejectReason.MarginModeInUse == 57
    assert risk.RejectReason.MarginModeUnsupported == 58
    assert risk.RejectReason.IsolatedWithdrawalNotAllowed == 59
    assert risk.RejectReason.IsolatedMarginInsufficient == 60
    assert risk.RejectReason.LiquidationTooClose == 61
    assert risk.RejectReason.LiquidationPriceUnknown == 62
    assert risk.RejectReason.BeyondLiquidationPrice == 63
    assert risk.RejectReason.FundingRateExceeded == 64
    assert risk.RejectReason.FundingPaidExceeded == 65
    assert risk.RejectReason.StaleFundingRate == 66
    assert risk.RejectReason.LookAheadFundingRate == 67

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


def test_hierarchical_gate_scope_exposure_fail_closed_and_duplicates() -> None:
    acct = risk.ScopeKey.account(7)
    wrong_acct = risk.ScopeKey.account(999)

    hgate = risk.HierarchicalGate()
    hgate.set_scope_limits(
        acct,
        risk.ScopeLimits(
            max_order_qty=100,
            aggregates=risk.ScopeAggregateThresholds(max_gross_notional=50_000),
        ),
    )

    ctx = risk.RiskContext(venue=1, account=7, strategy=3, underlying=9, instrument=100)
    order = risk.NewOrderInput(
        instrument_id=100,
        kind=risk.InstrumentKind.LinearFutureOrPerp,
        side=risk.Side.Buy,
        qty_lots=25,
        limit_price_ticks=1_020,
        mark_price_ticks=1_000,
        index_price_ticks=1_000,
    )
    ledger = risk.ScopeOrderLedger()
    rule = hgate.compile_rule(ctx)

    # Missing exposure must fail closed with InvalidState on both evaluate and evaluate_compiled
    empty = risk.ScopeExposureSnapshot()
    v_missing = hgate.evaluate(ctx, order, 0, 0, empty, ledger)
    assert not v_missing.is_approved()
    assert v_missing.reason == risk.RejectReason.InvalidState

    v_missing_comp = hgate.evaluate_compiled(rule, ctx, order, 0, 0, empty, ledger)
    assert not v_missing_comp.is_approved()
    assert v_missing_comp.reason == risk.RejectReason.InvalidState

    # Wrong scope key must also fail closed with InvalidState
    wrong = risk.ScopeExposureSnapshot(
        positions={(wrong_acct, 100): 0},
        gross_notionals={wrong_acct: 0},
    )
    assert hgate.evaluate(ctx, order, 0, 0, wrong, ledger).reason == risk.RejectReason.InvalidState
    assert (
        hgate.evaluate_compiled(rule, ctx, order, 0, 0, wrong, ledger).reason
        == risk.RejectReason.InvalidState
    )

    # Gross notional = 49,000 + order 25,500 > 50,000 -> GrossNotionalExceeded
    near_limit = risk.ScopeExposureSnapshot(
        positions={(acct, 100): 0},
        gross_notionals={acct: 49_000},
    )
    v_exceeded = hgate.evaluate(ctx, order, 0, 0, near_limit, ledger)
    assert not v_exceeded.is_approved()
    assert v_exceeded.reason == risk.RejectReason.GrossNotionalExceeded

    v_exceeded_comp = hgate.evaluate_compiled(rule, ctx, order, 0, 0, near_limit, ledger)
    assert not v_exceeded_comp.is_approved()
    assert v_exceeded_comp.reason == risk.RejectReason.GrossNotionalExceeded

    # Gross notional = 49,000 without position entry must fail closed (InvalidState)
    partial = risk.ScopeExposureSnapshot(gross_notionals={acct: 49_000})
    assert hgate.evaluate(ctx, order, 0, 0, partial, ledger).reason == risk.RejectReason.InvalidState

    # Explicit zero for flat account -> Approved
    flat = risk.ScopeExposureSnapshot(
        positions={(acct, 100): 0},
        gross_notionals={acct: 0},
    )
    assert hgate.evaluate(ctx, order, 0, 0, flat, ledger).is_approved()
    assert hgate.evaluate_compiled(rule, ctx, order, 0, 0, flat, ledger).is_approved()

    # Position, net notional, and equity also fail closed when missing
    hgate_all = risk.HierarchicalGate()
    hgate_all.set_scope_limits(
        acct,
        risk.ScopeLimits(
            max_order_qty=100,
            aggregates=risk.ScopeAggregateThresholds(
                max_position_abs=40,
                max_gross_notional=50_000,
                max_net_notional=50_000,
                max_leverage_bps=20_000,
            ),
        ),
    )
    rule_all = hgate_all.compile_rule(ctx)

    # Missing position
    assert (
        hgate_all.evaluate(
            ctx,
            order,
            0,
            0,
            risk.ScopeExposureSnapshot(
                gross_notionals={acct: 0},
                net_notionals={acct: 0},
                equities={acct: 100_000},
            ),
            ledger,
        ).reason
        == risk.RejectReason.InvalidState
    )
    # Missing net notional
    assert (
        hgate_all.evaluate(
            ctx,
            order,
            0,
            0,
            risk.ScopeExposureSnapshot(
                positions={(acct, 100): 0},
                gross_notionals={acct: 0},
                equities={acct: 100_000},
            ),
            ledger,
        ).reason
        == risk.RejectReason.InvalidState
    )
    # Missing equity
    assert (
        hgate_all.evaluate(
            ctx,
            order,
            0,
            0,
            risk.ScopeExposureSnapshot(
                positions={(acct, 100): 0},
                gross_notionals={acct: 0},
                net_notionals={acct: 0},
            ),
            ledger,
        ).reason
        == risk.RejectReason.InvalidState
    )
    # Explicit None equity -> LeverageExceeded
    assert (
        hgate_all.evaluate(
            ctx,
            order,
            0,
            0,
            risk.ScopeExposureSnapshot(
                positions={(acct, 100): 0},
                gross_notionals={acct: 0},
                net_notionals={acct: 0},
                equities={acct: None},
            ),
            ledger,
        ).reason
        == risk.RejectReason.LeverageExceeded
    )
    # Explicit flat/valid exposure -> Approved on both evaluate and evaluate_compiled
    full_flat = risk.ScopeExposureSnapshot(
        positions={(acct, 100): 0},
        gross_notionals={acct: 0},
        net_notionals={acct: 0},
        equities={acct: 100_000},
    )
    assert hgate_all.evaluate(ctx, order, 0, 0, full_flat, ledger).is_approved()
    assert hgate_all.evaluate_compiled(rule_all, ctx, order, 0, 0, full_flat, ledger).is_approved()

    # Duplicate ScopeKey entries rejected with InvalidInputError
    with pytest.raises(risk.InvalidInputError):
        risk.ScopeExposureSnapshot(gross_notionals=[(acct, 0), (acct, 49_000)])
    with pytest.raises(risk.InvalidInputError):
        risk.ScopeExposureSnapshot(net_notionals=[(acct, 0), (acct, 10_000)])
    with pytest.raises(risk.InvalidInputError):
        risk.ScopeExposureSnapshot(positions=[((acct, 100), 0), ((acct, 100), 5)])
    with pytest.raises(risk.InvalidInputError):
        risk.ScopeExposureSnapshot(equities=[(acct, 100_000), (acct, 200_000)])
    with pytest.raises(risk.InvalidInputError):
        ledger.reconcile_scope_orders([(acct, 0), (acct, 0)])


def test_extreme_capacities_raise_value_error_not_panic() -> None:
    extreme_values = [2**62, 2**63 - 1, 2**64 - 1]
    for cap in extreme_values:
        with pytest.raises(ValueError):
            risk.ScopeOrderLedger.with_capacity(cap, 1)
        with pytest.raises(ValueError):
            risk.ScopeOrderLedger.with_capacity(1, cap)
        with pytest.raises(ValueError):
            risk.HierarchicalGate.with_sparse_capacities(cap, 0, 0, 0, 0)
        with pytest.raises(ValueError):
            risk.HierarchicalGate.with_sparse_capacities(0, cap, 0, 0, 0)
        with pytest.raises(ValueError):
            risk.HierarchicalGate.with_sparse_capacities(0, 0, cap, 0, 0)
        with pytest.raises(ValueError):
            risk.HierarchicalGate.with_sparse_capacities(0, 0, 0, cap, 0)
        with pytest.raises(ValueError):
            risk.HierarchicalGate.with_sparse_capacities(0, 0, 0, 0, cap)

        cfg = risk.RiskMonitorConfig(reject_burst_limit=10, reject_burst_window_ns=1_000)
        with pytest.raises(ValueError):
            risk.RiskMonitor.with_preallocated_reject_window(cfg, 10_000, 0, cap)
        mon = risk.RiskMonitor(cfg, initial_equity=10_000, now=0)
        with pytest.raises(ValueError):
            mon.reserve_reject_window(cap)

        with pytest.raises(ValueError):
            risk.RingSlidingWindow(max_commands=cap, window_ns=1_000)
        with pytest.raises(ValueError):
            risk.BucketedSlidingWindow(max_commands=10, window_ns=cap, num_buckets=cap)
