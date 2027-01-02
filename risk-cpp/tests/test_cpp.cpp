#include <cassert>
#include <cstdint>
#include <cstdio>
#include <utility>

#include "risk.hpp"

static void test_adl_monitor() {
    ::risk_adl_monitor_config_t cfg{};
    cfg.formula = RISK_ADL_FORMULA_MARK_TO_ENTRY;
    cfg.thresholds = {4, 1, 2, 1};
    assert(!risk::AdlMonitor::create(cfg).has_value());
    cfg.max_raised = 4;
    auto monitor = std::move(risk::AdlMonitor::create(cfg)).value();

    // 10 lots from 100 to 200: the index is 4000 / account value.
    ::risk_adl_exposure_t exposure{};
    exposure.account_id = 1;
    exposure.position.instrument_id = 7;
    exposure.position.kind = RISK_INSTRUMENT_LINEAR_FUTURE_OR_PERP;
    exposure.position.position_lots = 10;
    exposure.position.basis_quanta = risk::I128::from_i64(1000).raw();
    exposure.position.mark_price_ticks = risk::U128::from_u64(200).raw();
    exposure.position.lot_size = risk::U128::from_u64(1).raw();
    exposure.position.contract_num = exposure.position.lot_size;
    exposure.position.contract_den = exposure.position.lot_size;
    exposure.account_value_quanta = risk::I128::from_i64(1000).raw();

    const auto stateless = risk::adl_indicator(RISK_ADL_FORMULA_PROFIT_TO_ENTRY, exposure.position,
                                               risk::I128::from_i64(1000));
    assert(stateless.value().kind == RISK_ADL_INDEX && stateless.value().leverage_num.lo == 2);

    const auto first = monitor.observe(exposure).value();
    assert(first.alert == 1 && first.raised == 1 && first.indicator.price_num.lo == 2);
    assert(monitor.observe(exposure).value().alert == 0);
    assert(monitor.is_raised(1, 0, 7).value() && !monitor.is_raised(1, 0, 8).value());
    assert(monitor.raised_len().value() == 1);
    const auto saved = monitor.raised_at(0).value();
    assert(saved.instrument_id == 7 && saved.side == RISK_SIDE_BUY);
    assert(!monitor.raised_at(1).has_value());
    assert(monitor.reset(1, 0, 7).value() && !monitor.reset(1, 0, 7).value());
    assert(monitor.restore(saved).is_ok());
    assert(monitor.observe(exposure).value().alert == 0);

    const ::risk_adl_thresholds_t own{40, 1, 20, 1};
    assert(monitor.observe(exposure, &own).value().raised == 0);
}

static void test_isolated_margin() {
    auto cfg = risk::make_sized<risk_admission_gate_config_t>();
    cfg.cash_quantum = risk::U128::from_u64(1).raw();
    cfg.pending_holds_capacity = 4;
    const risk_linear_tier_t tier{risk::U128::from_u64(0).raw(), 1000, 500};
    auto created = risk::AdmissionGate::create(cfg, &tier, 1);
    assert(created.has_value());
    auto gate = std::move(created.value().gate);

    auto snap = risk::make_sized<risk_account_snapshot_t>();
    snap.cash_quanta = risk::I128::from_i64(10000).raw();
    snap.collateral_quanta = snap.cash_quanta;
    auto fee = risk::make_sized<risk_fee_model_config_t>();
    fee.kind = RISK_FEE_ZERO;
    assert(gate.set_margin_mode(1, 1, RISK_MARGIN_MODE_ISOLATED, snap).value().approved == 1);
    assert(gate.margin_mode(1, 1).value() == RISK_MARGIN_MODE_ISOLATED);
    const auto bucket = gate.margin_bucket(1, 1).value();
    assert(bucket.first && bucket.second.first == RISK_MARGIN_BUCKET_ISOLATED);
    assert(bucket.second.second == 1);

    auto fill = risk::make_sized<risk_isolated_fill_t>();
    fill.side = RISK_SIDE_BUY;
    fill.instrument_id = 1;
    fill.qty_lots = 10;
    fill.price_ticks = risk::U128::from_u64(100).raw();
    fill.mark_price_ticks = fill.price_ticks;
    fill.lot_size = risk::U128::from_u64(1).raw();
    fill.contract_num = fill.lot_size;
    fill.contract_den = fill.lot_size;
    const auto settled = gate.settle_isolated_fill(1, fill).value();
    assert(settled.first.approved == 1 && settled.second.from_pool_quanta.lo == 100);

    risk_isolated_margin_t row{};
    row.instrument_id = 1;
    row.has_position = 1;
    row.collateral_quanta = risk::I128::from_i64(120).raw();
    row.position.instrument_id = 1;
    row.position.kind = RISK_INSTRUMENT_LINEAR_FUTURE_OR_PERP;
    row.position.position_lots = 10;
    row.position.mark_price_ticks = fill.mark_price_ticks;
    row.position.index_price_ticks = fill.mark_price_ticks;
    row.position.lot_size = fill.lot_size;
    row.position.contract_num = fill.lot_size;
    row.position.contract_den = fill.lot_size;
    row.position.tick_size = fill.lot_size;
    snap.isolated = &row;
    snap.isolated_len = 1;
    const auto zero = risk::I128::from_i64(0);
    assert(gate.check_isolated_deposit(1, 1, risk::I128::from_i64(50), snap, fee)
               .value()
               .approved == 1);
    assert(gate.check_isolated_withdrawal(1, 1, risk::I128::from_i64(20), zero, snap, fee)
               .value()
               .approved == 1);
    assert(gate.check_isolated_withdrawal(1, 1, risk::I128::from_i64(21), zero, snap, fee)
               .value()
               .reject_reason == RISK_REJECT_ISOLATED_MARGIN_INSUFFICIENT);
    assert(gate.set_margin_mode(1, 1, RISK_MARGIN_MODE_CROSS, snap).value().reject_reason ==
           RISK_REJECT_MARGIN_MODE_IN_USE);
    const auto own = gate.bucket_margin(1, RISK_MARGIN_BUCKET_ISOLATED, 1, snap, fee).value();
    assert(own.first.approved == 1 && own.second.free_quanta.lo == 20);
    risk_bucket_margin_t all[2]{};
    const auto margins = gate.account_margins(1, snap, fee, all, 2).value();
    assert(margins.first.approved == 1 && margins.second == 2);
    assert(all[1].kind == RISK_MARGIN_BUCKET_POOL);
    assert(gate.isolated_reserved(1, 1).value().first.lo == 0);

    risk_account_margin_mode_t saved[1]{};
    assert(gate.margin_modes(saved, 1).value() == 1 && saved[0].instrument_id == 1);
    assert(gate.restore_margin_mode(1, 2, RISK_MARGIN_MODE_ISOLATED_NO_WITHDRAWAL)
               .value()
               .approved == 1);
    assert(gate.check_isolated_withdrawal(1, 2, risk::I128::from_i64(1), zero, snap, fee)
               .value()
               .reject_reason == RISK_REJECT_ISOLATED_WITHDRAWAL_NOT_ALLOWED);
}

static void test_liquidation_distance() {
    auto cfg = risk::make_sized<risk_admission_gate_config_t>();
    cfg.cash_quantum = risk::U128::from_u64(1).raw();
    cfg.pending_holds_capacity = 4;
    const risk_linear_tier_t tier{risk::U128::from_u64(0).raw(), 1000, 500};
    auto created = risk::AdmissionGate::create(cfg, &tier, 1);
    assert(created.has_value());
    auto gate = std::move(created.value().gate);
    auto limits = risk::make_sized<risk_scope_limits_t>();
    limits.has_min_liquidation_distance_bps = 1;
    limits.min_liquidation_distance_bps = 1000;
    assert(gate.set_scope_limits(risk_scope_key_t{RISK_SCOPE_GLOBAL, 0, 0}, limits).is_ok());

    auto snap = risk::make_sized<risk_account_snapshot_t>();
    snap.cash_quanta = risk::I128::from_i64(10000).raw();
    snap.collateral_quanta = snap.cash_quanta;
    auto fee = risk::make_sized<risk_fee_model_config_t>();
    fee.kind = RISK_FEE_ZERO;
    auto ctx = risk::make_sized<risk_context_t>();
    ctx.account_id = 1;
    ctx.instrument_id = 1;
    auto order = risk::make_sized<risk_new_order_input_t>();
    order.instrument_id = 1;
    order.kind = RISK_INSTRUMENT_LINEAR_FUTURE_OR_PERP;
    order.side = RISK_SIDE_BUY;
    order.qty_lots = 10;
    order.limit_price_ticks = risk::U128::from_u64(100).raw();
    order.mark_price_ticks = order.limit_price_ticks;
    order.index_price_ticks = order.limit_price_ticks;
    order.lot_size = risk::U128::from_u64(1).raw();
    order.contract_num = order.lot_size;
    order.contract_den = order.lot_size;
    order.tick_size = order.lot_size;

    uint64_t price = 90;
    int64_t lots = 0;
    auto source = [&](const risk_liquidation_query_t &query,
                      risk_u128_t &out) noexcept -> risk_liquidation_answer_t {
        lots = query.positions[query.target].position_lots;
        out = risk::U128::from_u64(price).raw();
        return RISK_LIQUIDATION_AT_PRICE;
    };
    const auto reserve = [&] {
        return gate.reserve(ctx, order, snap, nullptr, 0, fee, nullptr, 1).value();
    };
    assert(reserve().reject_reason == RISK_REJECT_LIQUIDATION_PRICE_UNKNOWN);
    risk::set_liquidation_source(snap, source);
    const auto held = reserve();
    assert(held.approved == 1 && lots == 10);
    assert(gate.rollback(held.hold_token).is_ok());
    price = 91;
    assert(reserve().reject_reason == RISK_REJECT_LIQUIDATION_TOO_CLOSE);
}

static void test_funding() {
    auto cfg = risk::make_sized<risk_admission_gate_config_t>();
    cfg.cash_quantum = risk::U128::from_u64(1).raw();
    cfg.pending_holds_capacity = 4;
    const risk_linear_tier_t tier{risk::U128::from_u64(0).raw(), 1000, 500};
    auto created = risk::AdmissionGate::create(cfg, &tier, 1);
    assert(created.has_value());
    auto gate = std::move(created.value().gate);

    auto data = risk::make_sized<risk_funding_data_t>();
    data.rate = {-1, 100};
    data.timestamp_ns = 1000;
    data.next_payment_ns = 1100;
    data.index_timestamp_ns = 1000;
    data.index_price_ticks = risk::U128::from_u64(2000).raw();
    auto funding = risk::make_sized<risk_funding_config_t>();
    funding.reserve_payments = 3;
    assert(!gate.set_funding(1, funding, data).is_ok());
    funding.payment_interval_ns = 100;
    funding.max_rate_age_ns = 50;
    funding.max_index_age_ns = 50;
    funding.has_max_rate = 1;
    funding.max_rate = {1, 50};
    assert(!gate.update_funding(1, data).has_value());
    assert(gate.set_funding(1, funding, data).is_ok());
    assert(gate.reserve_funding_positions(2).is_ok());

    const risk_funding_payment_t payment{7, 1100, -10, risk::I128::from_i64(200).raw()};
    assert(gate.record_funding_payment(1, 1, payment).value());
    assert(!gate.record_funding_payment(1, 1, payment).value());
    assert(gate.funding_paid(1, 1).value().paid_quanta.lo == 200);
    assert(gate.funding_terms(1, 1).value().payments == 2);
    assert(gate.funding_terms(2, 1).value().payments == 3);
    assert(!gate.funding_terms(1, 2).has_value());
    assert(gate.restart_funding_counters(1, 1).value());
    data.timestamp_ns = 999;
    assert(!gate.update_funding(1, data).value());

    // The short side pays two per cent: the limit.
    data.timestamp_ns = 1001;
    data.rate = {-2, 100};
    assert(gate.update_funding(1, data).value());
    auto ctx = risk::make_sized<risk_context_t>();
    ctx.venue_id = 1;
    ctx.account_id = 1;
    ctx.strategy_id = 1;
    ctx.underlying_id = 1;
    ctx.instrument_id = 1;
    auto order = risk::make_sized<risk_new_order_input_t>();
    order.instrument_id = 1;
    order.kind = RISK_INSTRUMENT_LINEAR_FUTURE_OR_PERP;
    order.side = RISK_SIDE_SELL;
    order.qty_lots = 1;
    order.limit_price_ticks = risk::U128::from_u64(1000).raw();
    order.mark_price_ticks = order.limit_price_ticks;
    order.index_price_ticks = order.limit_price_ticks;
    order.lot_size = risk::U128::from_u64(1).raw();
    order.contract_num = order.lot_size;
    order.contract_den = order.lot_size;
    order.tick_size = order.lot_size;
    auto snap = risk::make_sized<risk_account_snapshot_t>();
    snap.cash_quanta = risk::I128::from_i64(10000).raw();
    snap.collateral_quanta = snap.cash_quanta;
    auto fee = risk::make_sized<risk_fee_model_config_t>();
    fee.kind = RISK_FEE_ZERO;
    auto rejected = gate.reserve(ctx, order, snap, nullptr, 0, fee, nullptr, 1001).value();
    assert(rejected.reject_reason == RISK_REJECT_FUNDING_RATE_EXCEEDED);
    assert(gate.clear_funding(1).value());
    assert(!gate.clear_funding(1).value());
}

int main() {
    test_funding();
    test_isolated_margin();
    test_liquidation_distance();
    test_adl_monitor();
    // 1. Version & U128/I128 helpers
    const auto ver = risk::abi_version();
    assert(ver.major == 0u && ver.minor == 2u);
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

    const auto volume_limit = risk::open_order_limit_at(
        1000u, risk::U128::from_u64(5000000).raw(), 5000u, risk::U128::from_u64(5000000).raw());
    assert(volume_limit.has_value() && volume_limit.value() == 1001u);
    assert(!risk::open_order_limit_at(1u, risk::U128::from_u64(0).raw(), 1u,
                                      risk::U128::from_u64(0).raw())
                .has_value());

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

    // Session operations (#281)
    assert(mon.start_session(risk::I128::from_i64(90000)).is_ok());
    assert(mon.current_mode().value() == RISK_KILL_SWITCH_HALTED);
    auto rearmed = mon.rearm();
    assert(rearmed.has_value() && rearmed.value().len == 1);
    assert(rearmed.value().actions[0].kind == RISK_ACTION_SET_KILL_SWITCH);
    assert(rearmed.value().actions[0].mode == RISK_KILL_SWITCH_ACTIVE);
    assert(mon.rearm().value().len == 0);
    assert(mon.apply_cash_flow(risk::I128::from_i64(-10000)).is_ok());
    assert(!mon.apply_cash_flow(risk::I128{UINT64_MAX, INT64_MAX}).is_ok());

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
    const auto exact_tier =
        risk::rational_tier_from_leverage(risk::U128::from_u64(0), 15, 1, 1, 2);
    assert(exact_tier.has_value());
    assert(exact_tier.value().im_den == 15 && exact_tier.value().mm_den == 30);
    assert(risk::AdmissionGate::create_rational(acfg, &exact_tier.value(), 1).has_value());
    assert(!risk::rational_tier_from_leverage(risk::U128::from_u64(0), 0, 1, 1, 2).has_value());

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

    // Chosen leverage: 10 lots at 1000 and 2.5x need 4000
    const risk_leverage_t chosen{5, 2};
    const auto accepted = gate.set_leverage(7, 1, &chosen, snap, fee);
    assert(accepted.has_value() && accepted.value().approved == 1);
    const risk_leverage_t above{11, 1};
    const auto rejected = gate.set_leverage(7, 1, &above, snap, fee);
    assert(rejected.has_value() && rejected.value().approved == 0);
    assert(rejected.value().reject_reason == RISK_REJECT_LEVERAGE_ABOVE_MAXIMUM);
    assert(gate.leverage(7, 1).value().num == 5 && gate.leverage(7, 1).value().den == 2);
    assert(gate.leverage(7, 2).value().den == 0);
    auto tight = snap;
    tight.cash_quanta = risk::I128::from_i64(3999).raw();
    tight.collateral_quanta = tight.cash_quanta;
    const auto short_res = gate.reserve(ctx, order, tight, nullptr, 0, fee, nullptr, 100);
    assert(short_res.has_value() && short_res.value().approved == 0);
    risk_account_leverage_t saved[1]{};
    assert(gate.leverages(saved, 1).value() == 1 && saved[0].account_id == 7);
    assert(gate.restore_leverage(7, 1, nullptr).is_ok());
    assert(gate.leverages(nullptr, 0).value() == 0);

    // Collateral pools
    auto alt = risk::make_sized<risk_collateral_pool_t>();
    alt.pool_id = 7;
    alt.asset_id = 9;
    alt.cash_quantum = risk::U128::from_u64(1).raw();
    risk_linear_tier_t alt_tier{};
    alt_tier.im_bps = 1000;
    alt_tier.mm_bps = 500;
    assert(gate.register_pool(alt, &alt_tier, 1).is_ok());
    assert(!gate.register_pool(alt, &alt_tier, 1).is_ok());
    auto unassigned = gate.reserve(ctx, order, snap, nullptr, 0, fee, nullptr, 100);
    assert(unassigned.has_value() && unassigned.value().approved == 0);
    assert(unassigned.value().reject_reason == RISK_REJECT_INSTRUMENT_POOL_UNASSIGNED);
    assert(gate.assign_instrument_pool(1, 0).is_ok());
    const risk_account_position_t flat{ctx.account_id, 0};
    assert(!gate.change_instrument_pool(1, 7, nullptr, 0).is_ok());
    assert(gate.change_instrument_pool(1, 7, &flat, 1).is_ok());
    auto inst_pool = gate.instrument_pool(1);
    assert(inst_pool.has_value() && inst_pool.value().first && inst_pool.value().second == 7);
    assert(gate.set_pool_valuation(7, risk::U128::from_u64(3), risk::U128::from_u64(2)).is_ok());
    assert(gate.clear_pool_valuation(7).is_ok());
    assert(!gate.set_default_pool_asset(9).is_ok() || gate.set_default_pool_asset(0).is_ok());
    snap.pool_id = 7;
    order.limit_price_ticks = risk::U128::from_u64(1100).raw();
    auto alt_hold = gate.reserve(ctx, order, snap, nullptr, 0, fee, nullptr, 100);
    assert(alt_hold.has_value() && alt_hold.value().approved == 1);
    auto alt_reserved = gate.pool_reserved(ctx.account_id, 7);
    assert(alt_reserved.has_value());
    assert(alt_reserved.value().first.lo == alt_hold.value().reserved_cash.lo);
    assert(alt_reserved.value().first.lo != 0);
    assert(gate.rollback(alt_hold.value().hold_token).is_ok());
    // The leverage of an instrument needs the snapshot of its pool.
    auto main_snap = snap;
    main_snap.pool_id = 0;
    const auto other_pool = gate.set_leverage(ctx.account_id, 1, &chosen, main_snap, fee);
    assert(other_pool.has_value() && other_pool.value().approved == 0);
    assert(other_pool.value().reject_reason == RISK_REJECT_INVALID_STATE);
    const auto own_pool = gate.set_leverage(ctx.account_id, 1, &chosen, snap, fee);
    assert(own_pool.has_value() && own_pool.value().approved == 1);

    // Open interest limit: 8 of a cap of 10 lots are open, so 10 more do not fit
    auto oi = risk::make_sized<risk_open_interest_config_t>();
    oi.unit = RISK_OPEN_INTEREST_UNIT_LOTS;
    oi.source = RISK_OPEN_INTEREST_SOURCE_CONSERVATIVE_ESTIMATE;
    oi.max_data_age_ns = 1000;
    assert(gate.set_open_interest_limit(1, &oi).is_ok());
    assert(gate.update_open_interest(1, risk::U128::from_u64(8), risk::U128::from_u64(10), 100)
               .value());
    auto oi_rej = gate.reserve(ctx, order, snap, nullptr, 0, fee, nullptr, 100);
    assert(oi_rej.has_value() && oi_rej.value().approved == 0 &&
           oi_rej.value().reject_reason == RISK_REJECT_OPEN_INTEREST_CAP_EXCEEDED);
    assert(!gate.update_open_interest(1, risk::U128::from_u64(0), risk::U128::from_u64(10), 99)
                .value());
    assert(gate.update_open_interest(1, risk::U128::from_u64(0), risk::U128::from_u64(10), 101)
               .value());
    auto oi_hold = gate.reserve(ctx, order, snap, nullptr, 0, fee, nullptr, 101);
    assert(oi_hold.has_value() && oi_hold.value().approved == 1);
    assert(gate.commit(oi_hold.value().hold_token, 4002).has_value());
    assert(gate.on_fill_at(4002, 4, risk::I128::from_i64(0), risk::I128::from_i64(0), 102)
               .is_ok());
    auto oi_use = gate.open_interest_usage(1);
    assert(oi_use.has_value() && oi_use.value().resting_lots.lo == 6 &&
           oi_use.value().unconfirmed_fill_lots.lo == 4);
    assert(gate.open_interest_usage(1, 999).value().resting_lots.lo == 0);
    assert(gate.release(4002).is_ok());
    assert(gate.acknowledge_untimed_open_interest_fills(1).is_ok());
    assert(gate.clear_open_interest_data(1).is_ok());
    assert(gate.set_open_interest_limit(1, nullptr).is_ok());
    assert(!gate.open_interest_usage(1).has_value());

    // Pool with exact rates 1/15 and 1/30: 66667 for a notional of 1000000, as in Rust
    {
        auto exact_gate_res = risk::AdmissionGate::create(acfg, &tier, 1);
        assert(exact_gate_res.has_value());
        auto exact_gate = std::move(exact_gate_res.value().gate);
        assert(exact_gate.register_pool_rational(alt, &exact_tier.value(), 1).is_ok());
        assert(!exact_gate.register_pool_rational(alt, &exact_tier.value(), 1).is_ok());
        assert(exact_gate.assign_instrument_pool(1, 7).is_ok());
        auto big = order;
        big.qty_lots = 1000;
        big.limit_price_ticks = risk::U128::from_u64(1000).raw();
        auto funds = snap;
        funds.cash_quanta = risk::I128::from_i64(66666).raw();
        funds.collateral_quanta = funds.cash_quanta;
        const auto below = exact_gate.reserve(ctx, big, funds, nullptr, 0, fee, nullptr, 100);
        assert(below.has_value() && below.value().approved == 0);
        assert(below.value().reject_reason == RISK_REJECT_INSUFFICIENT_COLLATERAL);
        funds.cash_quanta = risk::I128::from_i64(66667).raw();
        funds.collateral_quanta = funds.cash_quanta;
        const auto enough = exact_gate.reserve(ctx, big, funds, nullptr, 0, fee, nullptr, 100);
        assert(enough.has_value() && enough.value().approved == 1);
        assert(exact_gate.rollback(enough.value().hold_token).is_ok());
    }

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

    ::risk_action_quota_config_t quota_cfg{};
    quota_cfg.initial_allowance = 100;
    quota_cfg.credit_actions = 1;
    quota_cfg.credit_notional = risk::U128::from_u64(10).raw();
    quota_cfg.cancel_extra = 50;
    quota_cfg.cancel_multiplier = 2;
    auto quota = std::move(risk::ActionQuota::create(quota_cfg, 0)).value();
    const ::risk_quota_action_t quota_batch{RISK_QUOTA_CLASS_ORDINARY, 0u, 100u};
    const ::risk_quota_action_t quota_order{RISK_QUOTA_CLASS_ORDINARY, 0u, 1u};
    assert(quota.check(1, &quota_batch, 1).value().approved == 1u);
    assert(quota.try_consume(1, &quota_batch, 1).value().approved == 1u);
    assert(quota.try_consume(2, &quota_order, 1).value().reject_reason ==
           RISK_REJECT_ACTION_QUOTA_EXCEEDED);
    assert(quota.record_fill(3, 3, risk::U128::from_u64(10)).value());
    assert(quota.try_consume(4, &quota_order, 1).value().approved == 1u);
    ::risk_action_quota_report_t quota_report{};
    quota_report.timestamp_ns = 5;
    quota_report.used = 7;
    assert(quota.resync(5, quota_report).value());
    assert(!quota.resync(5, quota_report).value());
    assert(quota.status().value().used == 7u);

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
