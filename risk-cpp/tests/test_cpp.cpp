#include <cassert>
#include <cstdint>
#include <cstdio>
#include <utility>

#include "risk.hpp"

int main() {
    // 1. Version & U128/I128 helpers
    const auto ver = risk::abi_version();
    assert(ver.major == 0u && ver.minor == 1u);
    assert(risk::crate_version() != nullptr);

    const risk::I128 two_pow_64{0u, 1};
    const risk::I128 neg_two_pow_64 = two_pow_64.wrapping_neg();
    assert((neg_two_pow_64 == risk::I128{0u, -1}));
    assert(two_pow_64.wrapping_add(neg_two_pow_64) == risk::I128::from_i64(0));

    // 2. PreTradeGate RAII + move semantics + Result<T>
    auto pre_res = risk::PreTradeGate::create();
    assert(pre_res.has_value());
    risk::PreTradeGate pre = std::move(pre_res).value();
    assert(static_cast<bool>(pre));

    auto lim = risk::make_sized<risk_order_limits_t>();
    lim.has_max_order_qty = 1;
    lim.max_order_qty = 50;
    assert(pre.set_limits(1, lim).is_ok());

    auto chk = risk::make_sized<risk_order_check_input_t>();
    chk.instrument_id = 1;
    chk.side = RISK_SIDE_BUY;
    chk.qty = 25;
    chk.current_position = risk::I128::from_i64(-10).raw();

    auto v_res = pre.evaluate(chk);
    assert(v_res.has_value() && v_res.value().approved == 1);

    risk::PreTradeGate pre_moved = std::move(pre);
    assert(!static_cast<bool>(pre));
    assert(static_cast<bool>(pre_moved));

    // 3. RiskMonitor RAII + 3-action trip
    auto mcfg = risk::make_sized<risk_monitor_config_t>();
    mcfg.scope = {RISK_SCOPE_GLOBAL, 0, 0};
    mcfg.loss_trip_mode = RISK_KILL_SWITCH_REDUCE_ONLY;
    mcfg.has_reject_burst_limit = 1;
    mcfg.reject_burst_limit = 1;
    mcfg.reject_burst_window_ns = 1000000ULL;
    mcfg.cancel_increasing_on_loss_trip = 1;

    auto mon_res = risk::RiskMonitor::create(mcfg, risk::I128::from_i64(100000), 0);
    assert(mon_res.has_value());
    risk::RiskMonitor mon = std::move(mon_res).value();
    auto trip = mon.on_reject(42);
    assert(trip.has_value() && trip.value().len == 3);
    assert(trip.value().actions[0].kind == RISK_ACTION_SET_KILL_SWITCH);
    assert(trip.value().actions[1].kind == RISK_ACTION_CANCEL_ALL_RESTING);
    assert(trip.value().actions[2].alert_code == RISK_ALERT_REJECT_BURST);

    // 4. AdmissionGate + PrivilegedCap RAII lifecycle
    auto acfg = risk::make_sized<risk_admission_gate_config_t>();
    acfg.fill_subset_semantics = RISK_FILL_SUBSET_WORST_CASE;
    acfg.fee_treatment = RISK_FEE_TREATMENT_RESTING_FEES_INCLUDED;
    acfg.option_buyback_policy = RISK_OPTION_BUYBACK_COLLATERAL_DELTA;
    acfg.strict_cash_default_policy = RISK_STRICT_CASH_ALLOW_PRIVILEGED_ONLY;
    acfg.enable_privileged_cap = 1;
    acfg.has_logical_gate_id = 1;
    acfg.logical_gate_id = 77;
    acfg.cash_quantum = risk::U128::from_u64(1).raw();
    acfg.accounts_capacity = 16;
    acfg.lines_capacity = 16;
    acfg.orders_capacity = 16;
    acfg.pending_holds_capacity = 4;

    const risk_linear_tier_t tier{risk::U128::from_u64(0).raw(), 1000, 500};
    auto pair_res = risk::AdmissionGate::create(acfg, &tier, 1);
    assert(pair_res.has_value());
    auto gate = std::move(pair_res.value().gate);
    auto cap = std::move(pair_res.value().cap);
    assert(static_cast<bool>(gate) && static_cast<bool>(cap));

    auto ctx = risk::make_sized<risk_context_t>();
    ctx.venue_id = 1;
    ctx.account_id = 7;
    ctx.strategy_id = 10;
    ctx.underlying_id = 100;
    ctx.instrument_id = 1;
    assert(gate.pre_register(ctx).is_ok());

    auto order = risk::make_sized<risk_new_order_input_t>();
    order.kind = RISK_INSTRUMENT_LINEAR_FUTURE_OR_PERP;
    order.side = RISK_SIDE_BUY;
    order.instrument_id = 1;
    order.qty_lots = 10;
    order.limit_price_ticks = risk::U128::from_u64(1000).raw();
    order.lot_size = risk::U128::from_u64(1).raw();
    order.contract_num = risk::U128::from_u64(1).raw();
    order.contract_den = risk::U128::from_u64(1).raw();
    order.mark_price_ticks = risk::U128::from_u64(1000).raw();
    order.index_price_ticks = risk::U128::from_u64(1000).raw();
    order.tick_size = risk::U128::from_u64(1).raw();

    auto snap = risk::make_sized<risk_account_snapshot_t>();
    snap.cash_quanta = risk::I128::from_i64(50000).raw();
    snap.collateral_quanta = risk::I128::from_i64(50000).raw();

    auto fee = risk::make_sized<risk_fee_model_config_t>();
    fee.kind = RISK_FEE_ZERO;

    auto hold_res = gate.reserve(ctx, order, snap, nullptr, 0, fee, nullptr, 100);
    assert(hold_res.has_value() && hold_res.value().approved == 1);

    auto commit_res = gate.commit(hold_res.value().hold_token, 4001);
    assert(commit_res.has_value() && commit_res.value() == RISK_COMMIT_COMMITTED);
    assert(gate.mark_pending_cancel(4001).is_ok());
    assert(gate.release(4001).is_ok());

    // Error Result path & typed error detail
    auto missing_st = gate.mark_pending_cancel(999999);
    assert(!missing_st.is_ok() && missing_st.code() == RISK_STATUS_ORDER_NOT_FOUND);
    risk_error_detail_t detail{};
    assert(risk::last_error_detail(detail).is_ok());
    assert(detail.has_order_not_found == 1 && detail.order_not_found_id == 999999);

    // 5. HierarchicalGate, RateLimiters, BorrowTracker, LuldBreaker
    auto hg_res = risk::HierarchicalGate::create();
    assert(hg_res.has_value());
    auto hg = std::move(hg_res).value();
    auto hg_v = hg.evaluate(ctx, order, risk::I128::from_i64(0), 0, nullptr, 0, nullptr, 100);
    assert(hg_v.has_value() && hg_v.value().approved == 1);

    // Reduce-only causes, rule expiry and the query of resting orders that add exposure
    assert(hg.set_reduce_only_cause(1, RISK_REDUCE_ONLY_CAUSE_VENUE_NOTICE, true).is_ok());
    assert(hg.set_market_rules_expiry(1, 100).is_ok());
    assert(hg.reduce_only_causes(1, 99).value() == RISK_REDUCE_ONLY_CAUSE_VENUE_NOTICE);
    assert(hg.reduce_only_causes(1, 100).value() ==
           (RISK_REDUCE_ONLY_CAUSE_VENUE_NOTICE | RISK_REDUCE_ONLY_CAUSE_RULES_EXPIRED));
    hg_v = hg.evaluate(ctx, order, risk::I128::from_i64(0), 0, nullptr, 0, nullptr, 100);
    assert(hg_v.has_value() && hg_v.value().approved == 0 &&
           hg_v.value().reject_reason == RISK_REJECT_REDUCE_ONLY_VENUE_NOTICE);
    assert(hg.set_reduce_only_cause(1, RISK_REDUCE_ONLY_CAUSE_VENUE_NOTICE, false).is_ok());
    hg_v = hg.evaluate(ctx, order, risk::I128::from_i64(0), 0, nullptr, 0, nullptr, 100);
    assert(hg_v.value().reject_reason == RISK_REJECT_REDUCE_ONLY_RULES_EXPIRED);
    assert(hg.clear_market_rules_expiry(1).is_ok());
    hg_v = hg.evaluate(ctx, order, risk::I128::from_i64(0), 0, nullptr, 0, nullptr, 100);
    assert(hg_v.value().approved == 1);

    auto resting = gate.reserve(ctx, order, snap, nullptr, 0, fee, nullptr, 100);
    assert(resting.has_value() && resting.value().approved == 1);
    assert(gate.commit(resting.value().hold_token, 4002).has_value());
    assert(gate.set_reduce_only_cause(1, RISK_REDUCE_ONLY_CAUSE_SESSION_CLOSED, true).is_ok());
    assert(gate.reduce_only_causes(1, 100).value() == RISK_REDUCE_ONLY_CAUSE_SESSION_CLOSED);
    const risk_account_position_t positions[1]{{7, 0}};
    risk_exposure_adding_order_t adding[2]{};
    assert(gate.exposure_adding_orders(1, positions, 1, adding, 2).value() == 1);
    assert(adding[0].order_id == 4002 && adding[0].account_id == 7 &&
           adding[0].remaining_lots == 10 && adding[0].side == RISK_SIDE_BUY);
    assert(gate.set_reduce_only_cause(1, RISK_REDUCE_ONLY_CAUSE_SESSION_CLOSED, false).is_ok());
    assert(gate.release(4002).is_ok());

    auto tb = std::move(risk::TokenBucket::create(5, 10, 0, true)).value();
    assert(tb.try_consume(0, 3, false).value());

    auto rw = std::move(risk::RingWindow::create(2, 1000, true)).value();
    assert(rw.check_and_record(10, false).value());

    auto bw = std::move(risk::BucketedWindow::create(2, 1000, 5, false)).value();
    assert(bw.check_and_record(10, false).value());

    auto bt = std::move(risk::BorrowTracker::create()).value();
    assert(bt.set_allocated_borrow(7, 1, 10).is_ok());
    assert(bt.check_short_locate(7, 1, risk::I128::from_i64(0), 0, 10).value().approved == 1);

    auto lb =
        std::move(risk::LuldBreaker::create(500, 1000, 5000, risk::U128::from_u64(1000), 0)).value();
    assert(lb.observe_price(risk::U128::from_u64(1020), 100).value().approved == 1);

    // 6. DenseScenarioCache RAII + O(S) delta & XM3-13b
    const int32_t grid[3]{-1000, 0, 1000};
    auto sc_cfg = risk::make_sized<risk_dense_scenario_config_t>();
    sc_cfg.cash_dp = 2;
    sc_cfg.product_scale_k = 4;
    sc_cfg.short_option_floor_bps = 500;
    sc_cfg.linear_floor_bps = 200;
    sc_cfg.fee_treatment = RISK_FEE_TREATMENT_ADR0014;
    sc_cfg.num_scenarios = 3;
    sc_cfg.grid_moves_bps = grid;
    sc_cfg.grid_moves_len = 3;

    auto sc_res = risk::DenseScenarioCache::create(sc_cfg);
    assert(sc_res.has_value());
    auto sc = std::move(sc_res).value();
    assert(sc.num_scenarios().value() == 3);
    const ::risk_i128_t leg[3]{
        risk::I128::from_i64(-5000).raw(),
        risk::I128::from_i64(0).raw(),
        risk::I128::from_i64(5000).raw(),
    };
    assert(sc.apply_leg_delta(nullptr, 0, leg, 3).is_ok());
    const ::risk_i128_t cand_losses[3]{
        risk::I128::from_i64(1000).raw(),
        risk::I128::from_i64(500).raw(),
        risk::I128::from_i64(200).raw(),
    };
    const auto cand_b = sc.evaluate_candidate_delta(
        cand_losses, 3, risk::I128::from_i64(500), risk::I128::from_i64(100),
        risk::I128::from_i64(50));
    assert(cand_b.has_value() && cand_b.value() == risk::I128::from_i64(5350));
    assert(risk::DenseScenarioCache::check_xm3_13b_reducing(
               risk::I128::from_i64(50), risk::I128::from_i64(500), risk::I128::from_i64(450))
               .value());

    std::printf("test_cpp: all C++20 (-fno-exceptions -fno-rtti) checks passed\n");
    return 0;
}
