import copy
import gc
import warnings

import pytest
import risk_rs as risk


def _make_gate(
    pending_holds: int = 4,
    enable_privileged_cap: bool = True,
    logical_gate_id: int | None = None,
) -> tuple[risk.AdmissionGate, risk.PrivilegedCap | None]:
    cfg = risk.AdmissionGateConfig(
        enable_privileged_cap=enable_privileged_cap,
        initial_order_capacity=16,
        logical_gate_id=logical_gate_id,
    )
    tiers = risk.LinearTierTable.flat(im_bps=1_000, mm_bps=500, cash_quantum=1)
    return risk.AdmissionGate.create(cfg, tiers, pending_holds=pending_holds)


def _sample_order(qty_lots: int = 2, price: int = 10_000, side: risk.Side = risk.Side.Buy) -> risk.NewOrderInput:
    return risk.NewOrderInput(
        instrument_id=100,
        kind=risk.InstrumentKind.LinearFutureOrPerp,
        side=side,
        qty_lots=qty_lots,
        limit_price_ticks=price,
        mark_price_ticks=price,
        index_price_ticks=price,
    )


def _ctx() -> risk.RiskContext:
    return risk.RiskContext(venue=1, account=1, strategy=1, underlying=1, instrument=100)


def test_privileged_cap_cannot_be_constructed_or_copied() -> None:
    with pytest.raises(TypeError):
        risk.PrivilegedCap()  # type: ignore[call-arg]

    gate1, cap1 = _make_gate(enable_privileged_cap=True)
    gate2, cap2 = _make_gate(enable_privileged_cap=True)
    assert cap1 is not None and cap2 is not None
    assert cap1.gate_id == gate1.gate_id

    with pytest.raises(TypeError):
        copy.copy(cap1)
    with pytest.raises(TypeError):
        copy.deepcopy(cap1)

    _, no_cap = _make_gate(enable_privileged_cap=False)
    assert no_cap is None

    acct = risk.AccountSnapshot(cash_quanta=0, collateral_quanta=0)
    with pytest.raises(risk.PrivilegedCapError):
        gate1.evaluate_privileged(
            cap2,
            risk.PrivilegedOrigin.LiquidationCloseout,
            _ctx(),
            _sample_order(),
            acct,
            risk.ZeroFeeModel(),
        )


def test_hold_commit_outcomes_and_table_full() -> None:
    gate, _ = _make_gate(pending_holds=1)
    acct = risk.AccountSnapshot(cash_quanta=100_000, collateral_quanta=100_000)
    scope = risk.ScopeExposureSnapshot()
    fee = risk.ZeroFeeModel()
    ctx = _ctx()

    # HoldTableFullError on reserve
    h1 = gate.reserve(ctx, _sample_order(qty_lots=2), acct, scope, fee)
    assert isinstance(h1, risk.Hold)
    with pytest.raises(risk.HoldTableFullError):
        gate.reserve(ctx, _sample_order(qty_lots=1), acct, scope, fee)

    assert h1.commit(101) == risk.CommitOutcome.Committed
    assert h1.is_settled is True
    with pytest.raises(risk.HoldError):
        h1.commit(101)

    # DuplicateOrderId outcome
    h2 = gate.reserve(ctx, _sample_order(qty_lots=1), acct, scope, fee)
    assert isinstance(h2, risk.Hold)
    assert h2.commit(101) == risk.CommitOutcome.RolledBackDuplicateOrderId

    # HoldTableFullError on resize leaves original live order untouched
    h3 = gate.reserve(ctx, _sample_order(qty_lots=1), acct, scope, fee)
    assert isinstance(h3, risk.Hold)
    with pytest.raises(risk.HoldTableFullError):
        gate.resize(
            ctx,
            101,
            risk.OrderShape(risk.Side.Buy, 2, 10_000),
            risk.OrderShape(risk.Side.Buy, 3, 10_000),
            acct,
            scope,
            fee,
        )
    h3.rollback()

    # RolledBackResizeTargetMissing when live order is released before resize hold commits
    r_hold = gate.resize(
        ctx,
        101,
        risk.OrderShape(risk.Side.Buy, 2, 10_000),
        risk.OrderShape(risk.Side.Buy, 3, 10_000),
        acct,
        scope,
        fee,
    )
    assert isinstance(r_hold, risk.Hold)
    gate.release(101)
    assert r_hold.commit(101) == risk.CommitOutcome.RolledBackResizeTargetMissing


def test_rejection_returns_risk_verdict_not_exception() -> None:
    gate, _ = _make_gate(pending_holds=2)
    acct = risk.AccountSnapshot(cash_quanta=10, collateral_quanta=10)
    scope = risk.ScopeExposureSnapshot()
    fee = risk.ZeroFeeModel()

    res = gate.reserve(_ctx(), _sample_order(qty_lots=5, price=10_000), acct, scope, fee)
    assert isinstance(res, risk.RiskVerdict)
    assert res.approved is False
    assert res.reason == risk.RejectReason.InsufficientCollateral
    with pytest.raises(TypeError):
        if res:
            pass


def test_context_manager_and_exception_rollback() -> None:
    gate, _ = _make_gate(pending_holds=2)
    acct = risk.AccountSnapshot(cash_quanta=100_000, collateral_quanta=100_000)
    scope = risk.ScopeExposureSnapshot()
    fee = risk.ZeroFeeModel()
    spot_buy = risk.NewOrderInput(
        instrument_id=100,
        kind=risk.InstrumentKind.Spot,
        side=risk.Side.Buy,
        qty_lots=2,
        limit_price_ticks=10_000,
        mark_price_ticks=10_000,
        index_price_ticks=10_000,
    )

    with pytest.raises(RuntimeError, match="boom"):
        h_ctx = gate.reserve(_ctx(), spot_buy, acct, scope, fee)
        assert isinstance(h_ctx, risk.Hold)
        with h_ctx as hold:
            assert gate.account_reserved(1) == (20_000, 0)
            raise RuntimeError("boom")
    assert gate.account_reserved(1) == (0, 0)
    assert gate.pending_hold_count == 0

    with gate.reserve(_ctx(), _sample_order(), acct, scope, fee) as hold2:  # type: ignore[union-attr]
        assert isinstance(hold2, risk.Hold)
        assert hold2.commit(201) == risk.CommitOutcome.Committed
    assert gate.order_booking_stats(201) is not None
    gate.mark_pending_cancel(201)
    gate.on_fill(201, filled_lots=1, fill_cash_quanta=-10_000, fee_quanta=0)
    gate.release(201)
    assert gate.account_reserved(1) == (0, 0)

    with pytest.raises(risk.OrderNotFoundError):
        gate.mark_pending_cancel(999_999)


def test_hold_keeps_gate_alive_and_direct_unsettled_gc_warns() -> None:
    gate, _ = _make_gate(pending_holds=2)
    acct = risk.AccountSnapshot(cash_quanta=100_000, collateral_quanta=100_000)
    scope = risk.ScopeExposureSnapshot()
    fee = risk.ZeroFeeModel()
    spot_buy = risk.NewOrderInput(
        instrument_id=100,
        kind=risk.InstrumentKind.Spot,
        side=risk.Side.Buy,
        qty_lots=1,
        limit_price_ticks=10_000,
        mark_price_ticks=10_000,
        index_price_ticks=10_000,
    )

    # Unsettled Hold GC directly triggers rollback + ResourceWarning
    h_leak = gate.reserve(_ctx(), spot_buy, acct, scope, fee)
    assert isinstance(h_leak, risk.Hold)
    assert gate.account_reserved(1) == (10_000, 0)
    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always", ResourceWarning)
        del h_leak
        gc.collect()
    assert any(issubclass(w.category, ResourceWarning) for w in caught)
    assert gate.account_reserved(1) == (0, 0)
    assert gate.pending_hold_count == 0

    # Hold holds strong ref to AdmissionGate even after caller deletes gate
    h_keep = gate.reserve(_ctx(), spot_buy, acct, scope, fee)
    assert isinstance(h_keep, risk.Hold)
    del gate
    gc.collect()
    assert h_keep.commit(701) == risk.CommitOutcome.Committed


def test_replay_rollback_invalidates_hold_and_no_gc_warning() -> None:
    gate, _ = _make_gate(pending_holds=1, logical_gate_id=77)
    acct = risk.AccountSnapshot(cash_quanta=100_000, collateral_quanta=100_000)
    scope = risk.ScopeExposureSnapshot()
    fee = risk.ZeroFeeModel()

    hold = gate.reserve(_ctx(), _sample_order(), acct, scope, fee)
    assert isinstance(hold, risk.Hold)
    rtok = hold.replay_token
    assert rtok.logical_gate_id == 77
    assert gate.rebind_replay_token(rtok) == hold.token

    # Unbound raw rollback must be rejected when logical_gate_id is configured
    assert gate.rollback_replayed_token(hold.raw_token) is False
    assert gate.rollback_replay_token(rtok) is True
    assert hold.is_settled is True
    assert gate.pending_hold_count == 0
    assert gate.account_reserved(1) == (0, 0)

    with pytest.raises(risk.HoldError):
        hold.commit(301)

    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always", ResourceWarning)
        del hold
        gc.collect()
    assert not [w for w in caught if issubclass(w.category, ResourceWarning)]


def test_gc_while_gate_mutably_borrowed_and_double_close() -> None:
    gate, _ = _make_gate(pending_holds=4)
    acct = risk.AccountSnapshot(cash_quanta=100_000, collateral_quanta=100_000)
    scope = risk.ScopeExposureSnapshot()
    fee = risk.ZeroFeeModel()
    spot_buy_2 = risk.NewOrderInput(
        instrument_id=100,
        kind=risk.InstrumentKind.Spot,
        side=risk.Side.Buy,
        qty_lots=2,
        limit_price_ticks=10_000,
        mark_price_ticks=10_000,
        index_price_ticks=10_000,
    )
    spot_buy_1 = risk.NewOrderInput(
        instrument_id=100,
        kind=risk.InstrumentKind.Spot,
        side=risk.Side.Buy,
        qty_lots=1,
        limit_price_ticks=10_000,
        mark_price_ticks=10_000,
        index_price_ticks=10_000,
    )

    h_unsettled = gate.reserve(_ctx(), spot_buy_2, acct, scope, fee)
    assert isinstance(h_unsettled, risk.Hold)
    assert gate.account_reserved(1) == (20_000, 0)

    # Create a reference cycle around h_unsettled so only gc.collect() finalizes it
    cycle: list[object] = []
    cycle.append(cycle)
    cycle.append(h_unsettled)
    del cycle
    del h_unsettled

    class CallbackAccountView:
        def cash_quanta(self, account: int) -> int:
            # Trigger gc.collect() while AdmissionGate is mutably borrowed!
            gc.collect()
            return 100_000

        def collateral_quanta(self, account: int) -> int:
            return 100_000

        def base_quanta(self, account: int, asset: int) -> int:
            return 0

        def position_lots(self, account: int, instrument: int) -> int:
            return 0

        def basis_quanta(self, account: int, instrument: int) -> int:
            return 0

        def open_positions(self, account: int) -> list[risk.PositionEntry]:
            return []

    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always", ResourceWarning)
        h2 = gate.reserve(_ctx(), spot_buy_1, CallbackAccountView(), scope, fee)
    assert isinstance(h2, risk.Hold)
    assert any(issubclass(w.category, ResourceWarning) for w in caught)

    # Next gate call automatically drains PendingRollbackQueue, leaving only h2's 10_000 reservation
    assert gate.pending_hold_count == 1
    assert gate.account_reserved(1) == (10_000, 0)
    h2.rollback()
    assert gate.account_reserved(1) == (0, 0)

    # Double close is idempotent
    gate.close()
    gate.close()
    assert gate.is_closed is True


def test_admission_with_margin_rs_oracle() -> None:
    assert risk.HAS_MARGIN_ORACLE is True
    tiers = [risk.LinearMarginTier(floor_notional=0, im_bps=1_000, mm_bps=500)]
    oracle = risk.MarginRsOracle(tiers, cash_dp=0, semantics=risk.FillSubsetSemantics.WorstCaseFillSubset)
    gate, _ = _make_gate(pending_holds=2)
    acct = risk.AccountSnapshot(cash_quanta=50_000, collateral_quanta=50_000)
    scope = risk.ScopeExposureSnapshot()
    fee = risk.ProportionalFeeModel(max_rate_bps=10)

    hold = gate.reserve(_ctx(), _sample_order(), acct, scope, fee, oracle=oracle)
    assert isinstance(hold, risk.Hold)
    assert hold.commit(501) == risk.CommitOutcome.Committed


def test_admission_gate_scope_exposure_fail_closed_and_duplicates() -> None:
    acct_scope = risk.ScopeKey.account(1)
    wrong_scope = risk.ScopeKey.account(999)
    gate, _ = _make_gate(pending_holds=4)
    gate.hierarchy_set_scope_limits(
        acct_scope,
        risk.ScopeLimits(
            max_order_qty=100,
            aggregates=risk.ScopeAggregateThresholds(
                max_position_abs=40,
                max_gross_notional=50_000,
                max_net_notional=50_000,
            ),
        ),
    )

    ctx = _ctx()
    order = _sample_order(qty_lots=25, price=1_020)  # notional = 25,500
    acct = risk.AccountSnapshot(cash_quanta=100_000, collateral_quanta=100_000)
    fee = risk.ZeroFeeModel()

    # Empty ScopeExposureSnapshot fails closed with InvalidState
    res_empty = gate.reserve(ctx, order, acct, risk.ScopeExposureSnapshot(), fee)
    assert isinstance(res_empty, risk.RiskVerdict)
    assert res_empty.approved is False
    assert res_empty.reason == risk.RejectReason.InvalidState

    # Wrong scope key fails closed with InvalidState
    wrong_snap = risk.ScopeExposureSnapshot(
        positions={(wrong_scope, 100): 0},
        gross_notionals={wrong_scope: 0},
        net_notionals={wrong_scope: 0},
    )
    res_wrong = gate.reserve(ctx, order, acct, wrong_snap, fee)
    assert isinstance(res_wrong, risk.RiskVerdict)
    assert res_wrong.approved is False
    assert res_wrong.reason == risk.RejectReason.InvalidState

    # Gross notional 49,000 + 25,500 > 50,000 -> GrossNotionalExceeded
    gross_high = risk.ScopeExposureSnapshot(
        positions={(acct_scope, 100): 0},
        gross_notionals={acct_scope: 49_000},
        net_notionals={acct_scope: 0},
    )
    res_gross = gate.reserve(ctx, order, acct, gross_high, fee)
    assert isinstance(res_gross, risk.RiskVerdict)
    assert res_gross.approved is False
    assert res_gross.reason == risk.RejectReason.GrossNotionalExceeded

    # Net notional 49,000 + 25,500 > 50,000 -> NetNotionalExceeded
    net_high = risk.ScopeExposureSnapshot(
        positions={(acct_scope, 100): 0},
        gross_notionals={acct_scope: 0},
        net_notionals={acct_scope: 49_000},
    )
    res_net = gate.reserve(ctx, order, acct, net_high, fee)
    assert isinstance(res_net, risk.RiskVerdict)
    assert res_net.approved is False
    assert res_net.reason == risk.RejectReason.NetNotionalExceeded

    # Position 20 + 25 > 40 -> PositionLimitExceeded
    pos_high = risk.ScopeExposureSnapshot(
        positions={(acct_scope, 100): 20},
        gross_notionals={acct_scope: 0},
        net_notionals={acct_scope: 0},
    )
    res_pos = gate.reserve(ctx, order, acct, pos_high, fee)
    assert isinstance(res_pos, risk.RiskVerdict)
    assert res_pos.approved is False
    assert res_pos.reason == risk.RejectReason.PositionLimitExceeded

    # Explicit zero approves and commits, and resize fails closed on missing snapshot
    flat_snap = risk.ScopeExposureSnapshot(
        positions={(acct_scope, 100): 0},
        gross_notionals={acct_scope: 0},
        net_notionals={acct_scope: 0},
    )
    hold = gate.reserve(ctx, order, acct, flat_snap, fee)
    assert isinstance(hold, risk.Hold)
    assert hold.commit(801) == risk.CommitOutcome.Committed

    res_resize_empty = gate.resize(
        ctx,
        801,
        risk.OrderShape(risk.Side.Buy, 25, 1_020),
        risk.OrderShape(risk.Side.Buy, 26, 1_020),
        acct,
        risk.ScopeExposureSnapshot(),
        fee,
    )
    assert isinstance(res_resize_empty, risk.RiskVerdict)
    assert res_resize_empty.approved is False
    assert res_resize_empty.reason == risk.RejectReason.InvalidState

    # Duplicate ScopeKey entries rejected with InvalidInputError
    with pytest.raises(risk.InvalidInputError):
        risk.ScopeExposureSnapshot(gross_notionals=[(acct_scope, 0), (acct_scope, 49_000)])
    with pytest.raises(risk.InvalidInputError):
        gate.reconcile_scope_orders([(acct_scope, 1), (acct_scope, 1)])


def test_admission_gate_extreme_capacities_raise_value_error_not_panic() -> None:
    tiers = risk.LinearTierTable.flat(im_bps=1_000, mm_bps=500, cash_quantum=1)
    cfg = risk.AdmissionGateConfig()
    for cap in (2**62, 2**63 - 1, 2**64 - 1):
        with pytest.raises(ValueError):
            risk.AdmissionGateConfig(initial_order_capacity=cap)
        with pytest.raises(ValueError):
            risk.AdmissionGate.create(cfg, tiers, pending_holds=cap)
        with pytest.raises(ValueError):
            risk.AdmissionGate.create(cfg, tiers, pending_holds=4, accounts=cap)
        with pytest.raises(ValueError):
            risk.AdmissionGate.create(cfg, tiers, pending_holds=4, lines=cap)
        with pytest.raises(ValueError):
            risk.AdmissionGate.create(cfg, tiers, pending_holds=4, orders=cap)
