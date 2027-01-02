#ifndef RISK_GO_SHIMS_H
#define RISK_GO_SHIMS_H

#include <stddef.h>
#include <stdint.h>
#include <string.h>
#include "risk.h"

static inline risk_status_t risk_go_capture_err(risk_status_t st, risk_error_detail_t *err_detail) {
    if (st != RISK_STATUS_OK && err_detail != NULL) {
        err_detail->struct_size = (uint32_t)sizeof(risk_error_detail_t);
        risk_last_error_detail(err_detail);
    }
    return st;
}

static inline risk_error_detail_t risk_go_capture_stateless_err(risk_status_t st) {
    risk_error_detail_t detail;
    memset(&detail, 0, sizeof(detail));
    if (st != RISK_STATUS_OK) {
        detail.struct_size = (uint32_t)sizeof(risk_error_detail_t);
        risk_last_error_detail(&detail);
    }
    return detail;
}

typedef struct risk_go_verdict_res_t {
    risk_status_t status;
    risk_verdict_t verdict;
} risk_go_verdict_res_t;

typedef struct risk_go_hold_res_t {
    risk_status_t status;
    risk_hold_result_t result;
} risk_go_hold_res_t;

typedef struct risk_go_actions_res_t {
    risk_status_t status;
    risk_monitor_actions_t actions;
} risk_go_actions_res_t;

typedef struct risk_go_commit_res_t {
    risk_status_t status;
    risk_commit_outcome_t outcome;
} risk_go_commit_res_t;

typedef struct risk_go_u8_res_t {
    risk_status_t status;
    uint8_t value;
} risk_go_u8_res_t;

typedef struct risk_go_u32_res_t {
    risk_status_t status;
    uint32_t value;
} risk_go_u32_res_t;

typedef struct risk_go_u64_res_t {
    risk_status_t status;
    uint64_t value;
} risk_go_u64_res_t;

typedef struct risk_go_usize_res_t {
    risk_status_t status;
    uintptr_t value;
} risk_go_usize_res_t;

typedef struct risk_go_u128_res_t {
    risk_status_t status;
    risk_u128_t value;
} risk_go_u128_res_t;

typedef struct risk_go_i128_res_t {
    risk_status_t status;
    risk_i128_t value;
} risk_go_i128_res_t;

typedef struct risk_go_open_interest_usage_res_t {
    risk_status_t status;
    risk_open_interest_usage_t usage;
} risk_go_open_interest_usage_res_t;

typedef struct risk_go_hold_token_res_t {
    risk_status_t status;
    risk_hold_token_t token;
} risk_go_hold_token_res_t;

typedef struct risk_go_reserved_res_t {
    risk_status_t status;
    risk_i128_t cash;
    risk_u128_t base;
} risk_go_reserved_res_t;

typedef struct risk_go_stateless_u8_res_t {
    risk_status_t status;
    uint8_t value;
    risk_error_detail_t err_detail;
} risk_go_stateless_u8_res_t;

typedef struct risk_go_create_pre_trade_res_t {
    risk_status_t status;
    risk_pre_trade_gate_t *ptr;
    risk_error_detail_t err_detail;
} risk_go_create_pre_trade_res_t;

typedef struct risk_go_create_hierarchical_res_t {
    risk_status_t status;
    risk_hierarchical_gate_t *ptr;
    risk_error_detail_t err_detail;
} risk_go_create_hierarchical_res_t;

typedef struct risk_go_create_admission_res_t {
    risk_status_t status;
    risk_admission_gate_t *gate;
    risk_privileged_cap_t *cap;
    risk_error_detail_t err_detail;
} risk_go_create_admission_res_t;

typedef struct risk_go_create_monitor_res_t {
    risk_status_t status;
    risk_monitor_t *ptr;
    risk_error_detail_t err_detail;
} risk_go_create_monitor_res_t;

typedef struct risk_go_create_scenario_res_t {
    risk_status_t status;
    risk_dense_scenario_cache_t *ptr;
    risk_error_detail_t err_detail;
} risk_go_create_scenario_res_t;

typedef struct risk_go_create_token_bucket_res_t {
    risk_status_t status;
    risk_token_bucket_t *ptr;
    risk_error_detail_t err_detail;
} risk_go_create_token_bucket_res_t;

typedef struct risk_go_create_ring_window_res_t {
    risk_status_t status;
    risk_ring_window_t *ptr;
    risk_error_detail_t err_detail;
} risk_go_create_ring_window_res_t;

typedef struct risk_go_create_bucketed_window_res_t {
    risk_status_t status;
    risk_bucketed_window_t *ptr;
    risk_error_detail_t err_detail;
} risk_go_create_bucketed_window_res_t;

typedef struct risk_go_create_borrow_tracker_res_t {
    risk_status_t status;
    risk_borrow_tracker_t *ptr;
    risk_error_detail_t err_detail;
} risk_go_create_borrow_tracker_res_t;

typedef struct risk_go_create_luld_breaker_res_t {
    risk_status_t status;
    risk_luld_breaker_t *ptr;
    risk_error_detail_t err_detail;
} risk_go_create_luld_breaker_res_t;

/* ---- Stateless helpers ---- */

static inline risk_go_stateless_u8_res_t risk_go_check_otr(
    uint64_t order_messages,
    uint64_t fills,
    risk_otr_config_t cfg,
    uint8_t is_cancel,
    uint8_t is_reduce_only
) {
    risk_go_stateless_u8_res_t res;
    res.value = 0;
    cfg.struct_size = (uint32_t)sizeof(risk_otr_config_t);
    res.status = risk_check_otr(order_messages, fills, &cfg, is_cancel, is_reduce_only, &res.value);
    if (res.status != RISK_STATUS_OK) {
        res.err_detail = risk_go_capture_stateless_err(res.status);
    }
    return res;
}

typedef struct risk_go_stateless_u32_res_t {
    risk_status_t status;
    uint32_t value;
    risk_error_detail_t err_detail;
} risk_go_stateless_u32_res_t;

static inline risk_go_stateless_u32_res_t risk_go_open_order_limit_at(
    uint32_t base,
    risk_u128_t volume_step,
    uint32_t cap,
    risk_u128_t traded_volume
) {
    risk_go_stateless_u32_res_t res;
    res.value = 0;
    res.status = risk_open_order_limit_at(base, volume_step, cap, traded_volume, &res.value);
    if (res.status != RISK_STATUS_OK) {
        res.err_detail = risk_go_capture_stateless_err(res.status);
    }
    return res;
}

static inline risk_go_stateless_u8_res_t risk_go_check_xm3_13b_reducing(
    risk_i128_t order_cost_term,
    risk_i128_t b_before,
    risk_i128_t b_after
) {
    risk_go_stateless_u8_res_t res;
    res.value = 0;
    res.status = risk_dense_scenario_check_xm3_13b_reducing(order_cost_term, b_before, b_after, &res.value);
    if (res.status != RISK_STATUS_OK) {
        res.err_detail = risk_go_capture_stateless_err(res.status);
    }
    return res;
}

/* ---- PreTradeGate ---- */

static inline risk_go_create_pre_trade_res_t risk_go_pre_trade_gate_create(void) {
    risk_go_create_pre_trade_res_t res;
    res.ptr = NULL;
    res.status = risk_pre_trade_gate_create(&res.ptr);
    if (res.status != RISK_STATUS_OK) {
        res.err_detail = risk_go_capture_stateless_err(res.status);
    }
    return res;
}

static inline risk_status_t risk_go_pre_trade_gate_set_global_mode(
    risk_pre_trade_gate_t *gate,
    risk_kill_switch_mode_t mode,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(risk_pre_trade_gate_set_global_mode(gate, mode), err_detail);
}

static inline risk_go_u32_res_t risk_go_pre_trade_gate_global_mode(
    const risk_pre_trade_gate_t *gate,
    risk_error_detail_t *err_detail
) {
    risk_go_u32_res_t res;
    res.value = 0;
    res.status = risk_go_capture_err(risk_pre_trade_gate_global_mode(gate, &res.value), err_detail);
    return res;
}

static inline risk_status_t risk_go_pre_trade_gate_set_instrument_mode(
    risk_pre_trade_gate_t *gate,
    uint64_t instrument_id,
    risk_kill_switch_mode_t mode,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_pre_trade_gate_set_instrument_mode(gate, instrument_id, mode), err_detail);
}

static inline risk_status_t risk_go_pre_trade_gate_set_limits(
    risk_pre_trade_gate_t *gate,
    uint64_t instrument_id,
    risk_order_limits_t limits,
    risk_error_detail_t *err_detail
) {
    limits.struct_size = (uint32_t)sizeof(risk_order_limits_t);
    return risk_go_capture_err(
        risk_pre_trade_gate_set_limits(gate, instrument_id, &limits), err_detail);
}

static inline risk_go_verdict_res_t risk_go_pre_trade_gate_evaluate(
    const risk_pre_trade_gate_t *gate,
    risk_order_check_input_t input,
    risk_error_detail_t *err_detail
) {
    risk_go_verdict_res_t res;
    input.struct_size = (uint32_t)sizeof(risk_order_check_input_t);
    res.verdict.struct_size = (uint32_t)sizeof(risk_verdict_t);
    res.verdict.approved = 0;
    res.verdict.reject_reason = RISK_REJECT_NONE;
    res.status = risk_go_capture_err(
        risk_pre_trade_gate_evaluate(gate, &input, &res.verdict), err_detail);
    return res;
}

/* ---- HierarchicalGate ---- */

static inline risk_go_create_hierarchical_res_t risk_go_hierarchical_gate_create(void) {
    risk_go_create_hierarchical_res_t res;
    res.ptr = NULL;
    res.status = risk_hierarchical_gate_create(&res.ptr);
    if (res.status != RISK_STATUS_OK) {
        res.err_detail = risk_go_capture_stateless_err(res.status);
    }
    return res;
}

static inline risk_status_t risk_go_hierarchical_gate_set_mode(
    risk_hierarchical_gate_t *gate,
    risk_scope_key_t scope,
    risk_kill_switch_mode_t mode,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(risk_hierarchical_gate_set_mode(gate, scope, mode), err_detail);
}

static inline risk_status_t risk_go_hierarchical_gate_set_limits(
    risk_hierarchical_gate_t *gate,
    risk_scope_key_t scope,
    risk_scope_limits_t limits,
    risk_error_detail_t *err_detail
) {
    limits.struct_size = (uint32_t)sizeof(risk_scope_limits_t);
    return risk_go_capture_err(
        risk_hierarchical_gate_set_limits(gate, scope, &limits), err_detail);
}

static inline risk_go_verdict_res_t risk_go_hierarchical_gate_evaluate(
    risk_hierarchical_gate_t *gate,
    risk_context_t ctx,
    risk_new_order_input_t order,
    risk_i128_t current_instrument_position,
    uint64_t resting_reducing,
    const risk_scope_exposure_t *scope_exposures,
    uintptr_t scope_exposures_len,
    uint8_t has_quote,
    risk_reference_quote_t quote,
    uint64_t now_ns,
    risk_error_detail_t *err_detail
) {
    risk_go_verdict_res_t res;
    ctx.struct_size = (uint32_t)sizeof(risk_context_t);
    order.struct_size = (uint32_t)sizeof(risk_new_order_input_t);
    quote.struct_size = (uint32_t)sizeof(risk_reference_quote_t);
    res.verdict.struct_size = (uint32_t)sizeof(risk_verdict_t);
    res.verdict.approved = 0;
    res.verdict.reject_reason = RISK_REJECT_NONE;
    const risk_reference_quote_t *quote_ptr = has_quote ? &quote : NULL;
    res.status = risk_go_capture_err(
        risk_hierarchical_gate_evaluate(
            gate, &ctx, &order, current_instrument_position, resting_reducing,
            scope_exposures, scope_exposures_len, quote_ptr, now_ns, &res.verdict),
        err_detail);
    return res;
}

static inline risk_go_u64_res_t risk_go_hierarchical_gate_config_epoch(
    const risk_hierarchical_gate_t *gate,
    risk_error_detail_t *err_detail
) {
    risk_go_u64_res_t res;
    res.value = 0;
    res.status = risk_go_capture_err(
        risk_hierarchical_gate_config_epoch(gate, &res.value), err_detail);
    return res;
}

/* ---- AdmissionGate & PrivilegedCap ---- */

static inline risk_go_create_admission_res_t risk_go_admission_gate_create(
    risk_admission_gate_config_t cfg,
    const risk_linear_tier_t *tiers,
    uintptr_t tiers_len
) {
    risk_go_create_admission_res_t res;
    res.gate = NULL;
    res.cap = NULL;
    cfg.struct_size = (uint32_t)sizeof(risk_admission_gate_config_t);
    res.status = risk_admission_gate_create(
        &cfg, tiers, tiers_len, &res.gate, cfg.enable_privileged_cap ? &res.cap : NULL);
    if (res.status != RISK_STATUS_OK) {
        res.err_detail = risk_go_capture_stateless_err(res.status);
    }
    return res;
}

static inline risk_go_create_admission_res_t risk_go_admission_gate_create_rational(
    risk_admission_gate_config_t cfg,
    const risk_rational_tier_t *tiers,
    uintptr_t tiers_len
) {
    risk_go_create_admission_res_t res;
    res.gate = NULL;
    res.cap = NULL;
    cfg.struct_size = (uint32_t)sizeof(risk_admission_gate_config_t);
    res.status = risk_admission_gate_create_rational(
        &cfg, tiers, tiers_len, &res.gate, cfg.enable_privileged_cap ? &res.cap : NULL);
    if (res.status != RISK_STATUS_OK) {
        res.err_detail = risk_go_capture_stateless_err(res.status);
    }
    return res;
}

typedef struct {
    risk_status_t status;
    risk_rational_tier_t tier;
    risk_error_detail_t err_detail;
} risk_go_rational_tier_res_t;

static inline risk_go_rational_tier_res_t risk_go_rational_tier_from_leverage(
    risk_u128_t floor_notional,
    uint64_t leverage_num,
    uint64_t leverage_den,
    uint64_t maintenance_fraction_num,
    uint64_t maintenance_fraction_den
) {
    risk_go_rational_tier_res_t res = {0};
    res.status = risk_rational_tier_from_leverage(
        floor_notional, leverage_num, leverage_den,
        maintenance_fraction_num, maintenance_fraction_den, &res.tier);
    if (res.status != RISK_STATUS_OK) {
        res.err_detail = risk_go_capture_stateless_err(res.status);
    }
    return res;
}

static inline risk_go_u64_res_t risk_go_admission_gate_id(
    const risk_admission_gate_t *gate,
    risk_error_detail_t *err_detail
) {
    risk_go_u64_res_t res;
    res.value = 0;
    res.status = risk_go_capture_err(risk_admission_gate_id(gate, &res.value), err_detail);
    return res;
}

static inline risk_go_usize_res_t risk_go_admission_gate_active_holds(
    const risk_admission_gate_t *gate,
    risk_error_detail_t *err_detail
) {
    risk_go_usize_res_t res;
    res.value = 0;
    res.status = risk_go_capture_err(risk_admission_gate_active_holds(gate, &res.value), err_detail);
    return res;
}

static inline risk_status_t risk_go_admission_gate_set_scope_limits(
    risk_admission_gate_t *gate,
    risk_scope_key_t scope,
    risk_scope_limits_t limits,
    risk_error_detail_t *err_detail
) {
    limits.struct_size = (uint32_t)sizeof(risk_scope_limits_t);
    return risk_go_capture_err(
        risk_admission_gate_set_scope_limits(gate, scope, &limits), err_detail);
}

static inline risk_status_t risk_go_admission_gate_set_scope_mode(
    risk_admission_gate_t *gate,
    risk_scope_key_t scope,
    risk_kill_switch_mode_t mode,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_admission_gate_set_scope_mode(gate, scope, mode), err_detail);
}

static inline risk_status_t risk_go_admission_gate_pre_register(
    risk_admission_gate_t *gate,
    risk_context_t ctx,
    risk_error_detail_t *err_detail
) {
    ctx.struct_size = (uint32_t)sizeof(risk_context_t);
    return risk_go_capture_err(risk_admission_gate_pre_register(gate, &ctx), err_detail);
}

static inline risk_status_t risk_go_admission_gate_update_mark(
    risk_admission_gate_t *gate,
    uint64_t instrument_id,
    risk_u128_t mark_price_ticks,
    risk_u128_t index_price_ticks,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_admission_gate_update_mark(gate, instrument_id, mark_price_ticks, index_price_ticks),
        err_detail);
}

static inline risk_go_hold_res_t risk_go_admission_gate_reserve(
    risk_admission_gate_t *gate,
    risk_context_t ctx,
    risk_new_order_input_t order,
    const risk_account_snapshot_t *account_snapshot,
    const risk_scope_exposure_t *scope_exposures,
    uintptr_t scope_exposures_len,
    risk_fee_model_config_t fee_model,
    uint8_t has_quote,
    risk_reference_quote_t quote,
    uint64_t now_ns,
    risk_error_detail_t *err_detail
) {
    risk_go_hold_res_t res;
    memset(&res, 0, sizeof(res));
    ctx.struct_size = (uint32_t)sizeof(risk_context_t);
    order.struct_size = (uint32_t)sizeof(risk_new_order_input_t);
    fee_model.struct_size = (uint32_t)sizeof(risk_fee_model_config_t);
    quote.struct_size = (uint32_t)sizeof(risk_reference_quote_t);
    res.result.struct_size = (uint32_t)sizeof(risk_hold_result_t);
    const risk_reference_quote_t *quote_ptr = has_quote ? &quote : NULL;
    res.status = risk_go_capture_err(
        risk_admission_gate_reserve(
            gate, &ctx, &order, account_snapshot, scope_exposures, scope_exposures_len,
            &fee_model, quote_ptr, now_ns, &res.result),
        err_detail);
    return res;
}

static inline risk_go_hold_res_t risk_go_admission_gate_resize(
    risk_admission_gate_t *gate,
    risk_context_t ctx,
    uint64_t order_id,
    risk_order_shape_t old_shape,
    risk_order_shape_t new_shape,
    const risk_account_snapshot_t *account_snapshot,
    const risk_scope_exposure_t *scope_exposures,
    uintptr_t scope_exposures_len,
    risk_fee_model_config_t fee_model,
    uint8_t has_quote,
    risk_reference_quote_t quote,
    uint64_t now_ns,
    risk_error_detail_t *err_detail
) {
    risk_go_hold_res_t res;
    memset(&res, 0, sizeof(res));
    ctx.struct_size = (uint32_t)sizeof(risk_context_t);
    old_shape.struct_size = (uint32_t)sizeof(risk_order_shape_t);
    new_shape.struct_size = (uint32_t)sizeof(risk_order_shape_t);
    fee_model.struct_size = (uint32_t)sizeof(risk_fee_model_config_t);
    quote.struct_size = (uint32_t)sizeof(risk_reference_quote_t);
    res.result.struct_size = (uint32_t)sizeof(risk_hold_result_t);
    const risk_reference_quote_t *quote_ptr = has_quote ? &quote : NULL;
    res.status = risk_go_capture_err(
        risk_admission_gate_resize(
            gate, &ctx, order_id, &old_shape, &new_shape, account_snapshot,
            scope_exposures, scope_exposures_len, &fee_model, quote_ptr, now_ns, &res.result),
        err_detail);
    return res;
}

static inline risk_go_commit_res_t risk_go_admission_gate_commit(
    risk_admission_gate_t *gate,
    risk_hold_token_t token,
    uint64_t order_id,
    risk_error_detail_t *err_detail
) {
    risk_go_commit_res_t res;
    res.outcome = 0;
    res.status = risk_go_capture_err(
        risk_admission_gate_commit(gate, token, order_id, &res.outcome), err_detail);
    return res;
}

static inline risk_status_t risk_go_admission_gate_rollback(
    risk_admission_gate_t *gate,
    risk_hold_token_t token,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(risk_admission_gate_rollback(gate, token), err_detail);
}

static inline risk_status_t risk_go_admission_gate_rollback_replay_token(
    risk_admission_gate_t *gate,
    risk_replay_token_t token,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_admission_gate_rollback_replay_token(gate, token), err_detail);
}

static inline risk_go_hold_token_res_t risk_go_admission_gate_rebind_replay_token(
    const risk_admission_gate_t *gate,
    risk_replay_token_t replay_token,
    risk_error_detail_t *err_detail
) {
    risk_go_hold_token_res_t res;
    res.token.gate_id = 0;
    res.token.raw_token = 0;
    res.status = risk_go_capture_err(
        risk_admission_gate_rebind_replay_token(gate, replay_token, &res.token), err_detail);
    return res;
}

static inline risk_status_t risk_go_admission_gate_rollback_replayed_token(
    risk_admission_gate_t *gate,
    uint64_t raw_token,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_admission_gate_rollback_replayed_token(gate, raw_token), err_detail);
}

static inline risk_status_t risk_go_admission_gate_mark_pending_cancel(
    risk_admission_gate_t *gate,
    uint64_t order_id,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_admission_gate_mark_pending_cancel(gate, order_id), err_detail);
}

static inline risk_status_t risk_go_admission_gate_on_fill(
    risk_admission_gate_t *gate,
    uint64_t order_id,
    uint64_t filled_lots,
    risk_i128_t fill_cash_quanta,
    risk_i128_t fee_quanta,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_admission_gate_on_fill(gate, order_id, filled_lots, fill_cash_quanta, fee_quanta),
        err_detail);
}

static inline risk_status_t risk_go_admission_gate_on_fill_at(
    risk_admission_gate_t *gate,
    uint64_t order_id,
    uint64_t filled_lots,
    risk_i128_t fill_cash_quanta,
    risk_i128_t fee_quanta,
    uint64_t fill_time_ns,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_admission_gate_on_fill_at(gate, order_id, filled_lots, fill_cash_quanta, fee_quanta,
                                       fill_time_ns),
        err_detail);
}

static inline risk_status_t risk_go_admission_gate_set_open_interest_limit(
    risk_admission_gate_t *gate,
    uint64_t instrument_id,
    uint8_t has_config,
    risk_open_interest_config_t config,
    risk_error_detail_t *err_detail
) {
    config.struct_size = (uint32_t)sizeof(risk_open_interest_config_t);
    return risk_go_capture_err(
        risk_admission_gate_set_open_interest_limit(gate, instrument_id,
                                                    has_config ? &config : NULL),
        err_detail);
}

static inline risk_go_u8_res_t risk_go_admission_gate_update_open_interest(
    risk_admission_gate_t *gate,
    uint64_t instrument_id,
    risk_u128_t open_interest,
    risk_u128_t cap,
    uint64_t timestamp_ns,
    risk_error_detail_t *err_detail
) {
    risk_go_u8_res_t res;
    res.value = 0;
    res.status = risk_go_capture_err(
        risk_admission_gate_update_open_interest(gate, instrument_id, open_interest, cap, timestamp_ns, &res.value),
        err_detail);
    return res;
}

static inline risk_go_u8_res_t risk_go_admission_gate_update_account_open_interest_capacity(
    risk_admission_gate_t *gate,
    uint64_t account_id,
    uint64_t instrument_id,
    risk_u128_t available,
    uint64_t timestamp_ns,
    risk_error_detail_t *err_detail
) {
    risk_go_u8_res_t res;
    res.value = 0;
    res.status = risk_go_capture_err(
        risk_admission_gate_update_account_open_interest_capacity(gate, account_id, instrument_id,
                                                                  available, timestamp_ns, &res.value),
        err_detail);
    return res;
}

static inline risk_status_t risk_go_admission_gate_clear_open_interest_data(
    risk_admission_gate_t *gate,
    uint64_t instrument_id,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_admission_gate_clear_open_interest_data(gate, instrument_id),
        err_detail);
}

static inline risk_status_t risk_go_admission_gate_acknowledge_untimed_open_interest_fills(
    risk_admission_gate_t *gate,
    uint64_t instrument_id,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_admission_gate_acknowledge_untimed_open_interest_fills(gate, instrument_id),
        err_detail);
}

static inline risk_go_open_interest_usage_res_t risk_go_admission_gate_open_interest_usage(
    const risk_admission_gate_t *gate,
    uint64_t instrument_id,
    uint8_t has_account,
    uint64_t account_id,
    risk_error_detail_t *err_detail
) {
    risk_go_open_interest_usage_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = risk_go_capture_err(
        risk_admission_gate_open_interest_usage(gate, instrument_id, has_account, account_id,
                                                &res.usage),
        err_detail);
    return res;
}

static inline risk_status_t risk_go_admission_gate_release(
    risk_admission_gate_t *gate,
    uint64_t order_id,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(risk_admission_gate_release(gate, order_id), err_detail);
}

static inline risk_status_t risk_go_admission_gate_reconcile_scope_orders(
    risk_admission_gate_t *gate,
    const risk_scope_order_count_t *host_counts,
    uintptr_t host_counts_len,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_admission_gate_reconcile_scope_orders(gate, host_counts, host_counts_len),
        err_detail);
}

static inline risk_go_hold_res_t risk_go_admission_gate_evaluate_privileged(
    risk_admission_gate_t *gate,
    const risk_privileged_cap_t *cap,
    risk_privileged_origin_t origin,
    risk_context_t ctx,
    risk_new_order_input_t order,
    const risk_account_snapshot_t *account_snapshot,
    risk_fee_model_config_t fee_model,
    risk_error_detail_t *err_detail
) {
    risk_go_hold_res_t res;
    memset(&res, 0, sizeof(res));
    ctx.struct_size = (uint32_t)sizeof(risk_context_t);
    order.struct_size = (uint32_t)sizeof(risk_new_order_input_t);
    fee_model.struct_size = (uint32_t)sizeof(risk_fee_model_config_t);
    res.result.struct_size = (uint32_t)sizeof(risk_hold_result_t);
    res.status = risk_go_capture_err(
        risk_admission_gate_evaluate_privileged(
            gate, cap, origin, &ctx, &order, account_snapshot, &fee_model, &res.result),
        err_detail);
    return res;
}

static inline risk_go_reserved_res_t risk_go_admission_gate_account_reserved(
    const risk_admission_gate_t *gate,
    uint64_t account_id,
    risk_error_detail_t *err_detail
) {
    risk_go_reserved_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = risk_go_capture_err(
        risk_admission_gate_account_reserved(gate, account_id, &res.cash, &res.base), err_detail);
    return res;
}

static inline risk_status_t risk_go_admission_gate_register_pool(
    risk_admission_gate_t *gate,
    risk_collateral_pool_t pool,
    const risk_linear_tier_t *tiers,
    size_t tiers_len,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_admission_gate_register_pool(gate, &pool, tiers, tiers_len), err_detail);
}

static inline risk_status_t risk_go_admission_gate_register_pool_rational(
    risk_admission_gate_t *gate,
    risk_collateral_pool_t pool,
    const risk_rational_tier_t *tiers,
    size_t tiers_len,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_admission_gate_register_pool_rational(gate, &pool, tiers, tiers_len), err_detail);
}

static inline risk_status_t risk_go_admission_gate_set_default_pool_asset(
    risk_admission_gate_t *gate,
    uint64_t asset_id,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_admission_gate_set_default_pool_asset(gate, asset_id), err_detail);
}

static inline risk_status_t risk_go_admission_gate_assign_instrument_pool(
    risk_admission_gate_t *gate,
    uint64_t instrument_id,
    uint64_t pool_id,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_admission_gate_assign_instrument_pool(gate, instrument_id, pool_id), err_detail);
}

static inline risk_status_t risk_go_admission_gate_change_instrument_pool(
    risk_admission_gate_t *gate,
    uint64_t instrument_id,
    uint64_t pool_id,
    const risk_account_position_t *positions,
    size_t positions_len,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_admission_gate_change_instrument_pool(gate, instrument_id, pool_id, positions, positions_len), err_detail);
}

static inline risk_status_t risk_go_admission_gate_set_pool_valuation(
    risk_admission_gate_t *gate,
    uint64_t pool_id,
    risk_u128_t numerator,
    risk_u128_t denominator,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_admission_gate_set_pool_valuation(gate, pool_id, numerator, denominator), err_detail);
}

static inline risk_status_t risk_go_admission_gate_clear_pool_valuation(
    risk_admission_gate_t *gate,
    uint64_t pool_id,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_admission_gate_clear_pool_valuation(gate, pool_id), err_detail);
}

typedef struct risk_go_instrument_pool_res_t {
    risk_status_t status;
    uint8_t assigned;
    uint64_t pool_id;
} risk_go_instrument_pool_res_t;

static inline risk_go_instrument_pool_res_t risk_go_admission_gate_instrument_pool(
    const risk_admission_gate_t *gate,
    uint64_t instrument_id,
    risk_error_detail_t *err_detail
) {
    risk_go_instrument_pool_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = risk_go_capture_err(
        risk_admission_gate_instrument_pool(gate, instrument_id, &res.assigned, &res.pool_id),
        err_detail);
    return res;
}

static inline risk_go_reserved_res_t risk_go_admission_gate_pool_reserved(
    const risk_admission_gate_t *gate,
    uint64_t account_id,
    uint64_t pool_id,
    risk_error_detail_t *err_detail
) {
    risk_go_reserved_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = risk_go_capture_err(
        risk_admission_gate_pool_reserved(gate, account_id, pool_id, &res.cash, &res.base),
        err_detail);
    return res;
}

static inline risk_go_u32_res_t risk_go_admission_gate_scope_open_orders(
    const risk_admission_gate_t *gate,
    risk_scope_key_t scope,
    risk_error_detail_t *err_detail
) {
    risk_go_u32_res_t res;
    res.value = 0;
    res.status = risk_go_capture_err(
        risk_admission_gate_scope_open_orders(gate, scope, &res.value), err_detail);
    return res;
}

typedef struct risk_go_leverage_res_t {
    risk_status_t status;
    uint8_t has_leverage;
    risk_leverage_t leverage;
} risk_go_leverage_res_t;

typedef struct risk_go_len_res_t {
    risk_status_t status;
    uintptr_t len;
} risk_go_len_res_t;

static inline risk_go_verdict_res_t risk_go_admission_gate_set_leverage(
    risk_admission_gate_t *gate,
    uint64_t account_id,
    uint64_t instrument_id,
    uint8_t has_leverage,
    risk_leverage_t leverage,
    const risk_account_snapshot_t *account_snapshot,
    risk_fee_model_config_t fee_model,
    risk_error_detail_t *err_detail
) {
    risk_go_verdict_res_t res;
    memset(&res, 0, sizeof(res));
    fee_model.struct_size = (uint32_t)sizeof(risk_fee_model_config_t);
    res.verdict.struct_size = (uint32_t)sizeof(risk_verdict_t);
    res.status = risk_go_capture_err(
        risk_admission_gate_set_leverage(
            gate, account_id, instrument_id, has_leverage ? &leverage : NULL, account_snapshot,
            &fee_model, &res.verdict),
        err_detail);
    return res;
}

static inline risk_status_t risk_go_admission_gate_restore_leverage(
    risk_admission_gate_t *gate,
    uint64_t account_id,
    uint64_t instrument_id,
    uint8_t has_leverage,
    risk_leverage_t leverage,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_admission_gate_restore_leverage(
            gate, account_id, instrument_id, has_leverage ? &leverage : NULL),
        err_detail);
}

static inline risk_go_leverage_res_t risk_go_admission_gate_get_leverage(
    const risk_admission_gate_t *gate,
    uint64_t account_id,
    uint64_t instrument_id,
    risk_error_detail_t *err_detail
) {
    risk_go_leverage_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = risk_go_capture_err(
        risk_admission_gate_get_leverage(
            gate, account_id, instrument_id, &res.has_leverage, &res.leverage),
        err_detail);
    return res;
}

static inline risk_go_len_res_t risk_go_admission_gate_leverages(
    const risk_admission_gate_t *gate,
    risk_account_leverage_t *out_entries,
    uintptr_t capacity,
    risk_error_detail_t *err_detail
) {
    risk_go_len_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = risk_go_capture_err(
        risk_admission_gate_leverages(gate, out_entries, capacity, &res.len), err_detail);
    return res;
}

/* ---- Isolated margin ---- */

typedef struct risk_go_margin_bucket_res_t {
    risk_status_t status;
    uint8_t assigned;
    risk_margin_bucket_t kind;
    uint64_t id;
} risk_go_margin_bucket_res_t;

typedef struct risk_go_bucket_margin_res_t {
    risk_status_t status;
    risk_verdict_t verdict;
    risk_bucket_margin_t margin;
} risk_go_bucket_margin_res_t;

typedef struct risk_go_account_margins_res_t {
    risk_status_t status;
    risk_verdict_t verdict;
    uintptr_t len;
} risk_go_account_margins_res_t;

typedef struct risk_go_settlement_res_t {
    risk_status_t status;
    risk_verdict_t verdict;
    risk_isolated_settlement_t settlement;
} risk_go_settlement_res_t;

static inline risk_go_verdict_res_t risk_go_admission_gate_set_margin_mode(
    risk_admission_gate_t *gate,
    uint64_t account_id,
    uint64_t instrument_id,
    risk_margin_mode_t mode,
    const risk_account_snapshot_t *account_snapshot,
    risk_error_detail_t *err_detail
) {
    risk_go_verdict_res_t res;
    memset(&res, 0, sizeof(res));
    res.verdict.struct_size = (uint32_t)sizeof(risk_verdict_t);
    res.status = risk_go_capture_err(
        risk_admission_gate_set_margin_mode(gate, account_id, instrument_id, mode, account_snapshot, &res.verdict), err_detail);
    return res;
}

static inline risk_go_verdict_res_t risk_go_admission_gate_restore_margin_mode(
    risk_admission_gate_t *gate,
    uint64_t account_id,
    uint64_t instrument_id,
    risk_margin_mode_t mode,
    risk_error_detail_t *err_detail
) {
    risk_go_verdict_res_t res;
    memset(&res, 0, sizeof(res));
    res.verdict.struct_size = (uint32_t)sizeof(risk_verdict_t);
    res.status = risk_go_capture_err(
        risk_admission_gate_restore_margin_mode(gate, account_id, instrument_id, mode, &res.verdict), err_detail);
    return res;
}

static inline risk_go_verdict_res_t risk_go_admission_gate_check_isolated_deposit(
    risk_admission_gate_t *gate,
    uint64_t account_id,
    uint64_t instrument_id,
    risk_i128_t amount,
    const risk_account_snapshot_t *account_snapshot,
    risk_fee_model_config_t fee_model,
    risk_error_detail_t *err_detail
) {
    risk_go_verdict_res_t res;
    memset(&res, 0, sizeof(res));
    fee_model.struct_size = (uint32_t)sizeof(risk_fee_model_config_t);
    res.verdict.struct_size = (uint32_t)sizeof(risk_verdict_t);
    res.status = risk_go_capture_err(
        risk_admission_gate_check_isolated_deposit(gate, account_id, instrument_id, amount, account_snapshot, &fee_model, &res.verdict), err_detail);
    return res;
}

static inline risk_go_verdict_res_t risk_go_admission_gate_check_isolated_withdrawal(
    risk_admission_gate_t *gate,
    uint64_t account_id,
    uint64_t instrument_id,
    risk_i128_t amount,
    risk_i128_t transfer_requirement,
    const risk_account_snapshot_t *account_snapshot,
    risk_fee_model_config_t fee_model,
    risk_error_detail_t *err_detail
) {
    risk_go_verdict_res_t res;
    memset(&res, 0, sizeof(res));
    fee_model.struct_size = (uint32_t)sizeof(risk_fee_model_config_t);
    res.verdict.struct_size = (uint32_t)sizeof(risk_verdict_t);
    res.status = risk_go_capture_err(
        risk_admission_gate_check_isolated_withdrawal(gate, account_id, instrument_id, amount, transfer_requirement,
            account_snapshot, &fee_model, &res.verdict), err_detail);
    return res;
}

static inline risk_go_u32_res_t risk_go_admission_gate_get_margin_mode(
    const risk_admission_gate_t *gate,
    uint64_t account_id,
    uint64_t instrument_id,
    risk_error_detail_t *err_detail
) {
    risk_go_u32_res_t res;
    res.value = 0;
    res.status = risk_go_capture_err(
        risk_admission_gate_get_margin_mode(gate, account_id, instrument_id, &res.value),
        err_detail);
    return res;
}

static inline risk_go_len_res_t risk_go_admission_gate_margin_modes(
    const risk_admission_gate_t *gate,
    risk_account_margin_mode_t *out_entries,
    uintptr_t capacity,
    risk_error_detail_t *err_detail
) {
    risk_go_len_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = risk_go_capture_err(
        risk_admission_gate_margin_modes(gate, out_entries, capacity, &res.len), err_detail);
    return res;
}

static inline risk_go_margin_bucket_res_t risk_go_admission_gate_margin_bucket(
    const risk_admission_gate_t *gate,
    uint64_t account_id,
    uint64_t instrument_id,
    risk_error_detail_t *err_detail
) {
    risk_go_margin_bucket_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = risk_go_capture_err(
        risk_admission_gate_margin_bucket(
            gate, account_id, instrument_id, &res.assigned, &res.kind, &res.id),
        err_detail);
    return res;
}

static inline risk_go_reserved_res_t risk_go_admission_gate_isolated_reserved(
    const risk_admission_gate_t *gate,
    uint64_t account_id,
    uint64_t instrument_id,
    risk_error_detail_t *err_detail
) {
    risk_go_reserved_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = risk_go_capture_err(
        risk_admission_gate_isolated_reserved(
            gate, account_id, instrument_id, &res.cash, &res.base),
        err_detail);
    return res;
}

static inline risk_go_bucket_margin_res_t risk_go_admission_gate_bucket_margin(
    risk_admission_gate_t *gate,
    uint64_t account_id,
    risk_margin_bucket_t kind,
    uint64_t id,
    const risk_account_snapshot_t *account_snapshot,
    risk_fee_model_config_t fee_model,
    risk_error_detail_t *err_detail
) {
    risk_go_bucket_margin_res_t res;
    memset(&res, 0, sizeof(res));
    fee_model.struct_size = (uint32_t)sizeof(risk_fee_model_config_t);
    res.verdict.struct_size = (uint32_t)sizeof(risk_verdict_t);
    res.status = risk_go_capture_err(
        risk_admission_gate_bucket_margin(
            gate, account_id, kind, id, account_snapshot, &fee_model, &res.verdict, &res.margin),
        err_detail);
    return res;
}

static inline risk_go_account_margins_res_t risk_go_admission_gate_account_margins(
    risk_admission_gate_t *gate,
    uint64_t account_id,
    const risk_account_snapshot_t *account_snapshot,
    risk_fee_model_config_t fee_model,
    risk_bucket_margin_t *out_entries,
    uintptr_t capacity,
    risk_error_detail_t *err_detail
) {
    risk_go_account_margins_res_t res;
    memset(&res, 0, sizeof(res));
    fee_model.struct_size = (uint32_t)sizeof(risk_fee_model_config_t);
    res.verdict.struct_size = (uint32_t)sizeof(risk_verdict_t);
    res.status = risk_go_capture_err(
        risk_admission_gate_account_margins(
            gate, account_id, account_snapshot, &fee_model, &res.verdict, out_entries, capacity,
            &res.len),
        err_detail);
    return res;
}

static inline risk_go_settlement_res_t risk_go_admission_gate_settle_isolated_fill(
    const risk_admission_gate_t *gate,
    uint64_t account_id,
    risk_isolated_fill_t fill,
    risk_error_detail_t *err_detail
) {
    risk_go_settlement_res_t res;
    memset(&res, 0, sizeof(res));
    fill.struct_size = (uint32_t)sizeof(risk_isolated_fill_t);
    res.verdict.struct_size = (uint32_t)sizeof(risk_verdict_t);
    res.settlement.struct_size = (uint32_t)sizeof(risk_isolated_settlement_t);
    res.status = risk_go_capture_err(
        risk_admission_gate_settle_isolated_fill(
            gate, account_id, &fill, &res.verdict, &res.settlement),
        err_detail);
    return res;
}

/* ---- RiskMonitor ---- */

static inline risk_go_create_monitor_res_t risk_go_monitor_create(
    risk_monitor_config_t cfg,
    risk_i128_t initial_equity,
    uint64_t now_ns
) {
    risk_go_create_monitor_res_t res;
    res.ptr = NULL;
    cfg.struct_size = (uint32_t)sizeof(risk_monitor_config_t);
    res.status = risk_monitor_create(&cfg, initial_equity, now_ns, &res.ptr);
    if (res.status != RISK_STATUS_OK) {
        res.err_detail = risk_go_capture_stateless_err(res.status);
    }
    return res;
}

static inline risk_status_t risk_go_monitor_reserve_reject_window(
    risk_monitor_t *monitor,
    uintptr_t additional,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_monitor_reserve_reject_window(monitor, additional), err_detail);
}

static inline risk_go_u32_res_t risk_go_monitor_current_mode(
    const risk_monitor_t *monitor,
    risk_error_detail_t *err_detail
) {
    risk_go_u32_res_t res;
    res.value = 0;
    res.status = risk_go_capture_err(risk_monitor_current_mode(monitor, &res.value), err_detail);
    return res;
}

static inline risk_go_actions_res_t risk_go_monitor_on_equity_update(
    risk_monitor_t *monitor,
    risk_i128_t equity,
    risk_error_detail_t *err_detail
) {
    risk_go_actions_res_t res;
    memset(&res, 0, sizeof(res));
    res.actions.struct_size = (uint32_t)sizeof(risk_monitor_actions_t);
    res.status = risk_go_capture_err(
        risk_monitor_on_equity_update(monitor, equity, &res.actions), err_detail);
    return res;
}

static inline risk_go_actions_res_t risk_go_monitor_on_trade_pnl(
    risk_monitor_t *monitor,
    risk_i128_t realized_pnl,
    risk_error_detail_t *err_detail
) {
    risk_go_actions_res_t res;
    memset(&res, 0, sizeof(res));
    res.actions.struct_size = (uint32_t)sizeof(risk_monitor_actions_t);
    res.status = risk_go_capture_err(
        risk_monitor_on_trade_pnl(monitor, realized_pnl, &res.actions), err_detail);
    return res;
}

static inline risk_go_actions_res_t risk_go_monitor_on_reject(
    risk_monitor_t *monitor,
    uint64_t now_ns,
    risk_error_detail_t *err_detail
) {
    risk_go_actions_res_t res;
    memset(&res, 0, sizeof(res));
    res.actions.struct_size = (uint32_t)sizeof(risk_monitor_actions_t);
    res.status = risk_go_capture_err(
        risk_monitor_on_reject(monitor, now_ns, &res.actions), err_detail);
    return res;
}

static inline risk_status_t risk_go_monitor_on_heartbeat(
    risk_monitor_t *monitor,
    uint64_t now_ns,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(risk_monitor_on_heartbeat(monitor, now_ns), err_detail);
}

static inline risk_go_actions_res_t risk_go_monitor_check_deadman(
    risk_monitor_t *monitor,
    uint64_t now_ns,
    risk_error_detail_t *err_detail
) {
    risk_go_actions_res_t res;
    memset(&res, 0, sizeof(res));
    res.actions.struct_size = (uint32_t)sizeof(risk_monitor_actions_t);
    res.status = risk_go_capture_err(
        risk_monitor_check_deadman(monitor, now_ns, &res.actions), err_detail);
    return res;
}

/* ---- RateLimiters, BorrowTracker, LuldBreaker ---- */

static inline risk_go_create_token_bucket_res_t risk_go_token_bucket_create(
    uint64_t capacity,
    uint64_t rate_per_sec,
    uint64_t initial_ts_ns,
    uint8_t exempt_cancels
) {
    risk_go_create_token_bucket_res_t res;
    res.ptr = NULL;
    res.status = risk_token_bucket_create(
        capacity, rate_per_sec, initial_ts_ns, exempt_cancels, &res.ptr);
    if (res.status != RISK_STATUS_OK) {
        res.err_detail = risk_go_capture_stateless_err(res.status);
    }
    return res;
}

static inline risk_status_t risk_go_token_bucket_refill(
    risk_token_bucket_t *bucket,
    uint64_t now_ns,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(risk_token_bucket_refill(bucket, now_ns), err_detail);
}

static inline risk_go_u8_res_t risk_go_token_bucket_try_consume(
    risk_token_bucket_t *bucket,
    uint64_t now_ns,
    uint64_t cost,
    uint8_t is_cancel,
    risk_error_detail_t *err_detail
) {
    risk_go_u8_res_t res;
    res.value = 0;
    res.status = risk_go_capture_err(
        risk_token_bucket_try_consume(bucket, now_ns, cost, is_cancel, &res.value), err_detail);
    return res;
}

static inline risk_go_u128_res_t risk_go_token_bucket_scaled_tokens(
    const risk_token_bucket_t *bucket,
    risk_error_detail_t *err_detail
) {
    risk_go_u128_res_t res;
    res.value.lo = 0;
    res.value.hi = 0;
    res.status = risk_go_capture_err(
        risk_token_bucket_scaled_tokens(bucket, &res.value), err_detail);
    return res;
}

static inline risk_go_u64_res_t risk_go_token_bucket_whole_tokens(
    const risk_token_bucket_t *bucket,
    risk_error_detail_t *err_detail
) {
    risk_go_u64_res_t res;
    res.value = 0;
    res.status = risk_go_capture_err(
        risk_token_bucket_whole_tokens(bucket, &res.value), err_detail);
    return res;
}

static inline risk_go_create_ring_window_res_t risk_go_ring_window_create(
    uintptr_t max_commands,
    uint64_t window_ns,
    uint8_t exempt_cancels
) {
    risk_go_create_ring_window_res_t res;
    res.ptr = NULL;
    res.status = risk_ring_window_create(max_commands, window_ns, exempt_cancels, &res.ptr);
    if (res.status != RISK_STATUS_OK) {
        res.err_detail = risk_go_capture_stateless_err(res.status);
    }
    return res;
}

static inline risk_go_u8_res_t risk_go_ring_window_check_and_record(
    risk_ring_window_t *window,
    uint64_t now_ns,
    uint8_t is_cancel,
    risk_error_detail_t *err_detail
) {
    risk_go_u8_res_t res;
    res.value = 0;
    res.status = risk_go_capture_err(
        risk_ring_window_check_and_record(window, now_ns, is_cancel, &res.value), err_detail);
    return res;
}

static inline risk_go_usize_res_t risk_go_ring_window_current_count(
    const risk_ring_window_t *window,
    risk_error_detail_t *err_detail
) {
    risk_go_usize_res_t res;
    res.value = 0;
    res.status = risk_go_capture_err(
        risk_ring_window_current_count(window, &res.value), err_detail);
    return res;
}

static inline risk_go_create_bucketed_window_res_t risk_go_bucketed_window_create(
    uint64_t max_commands,
    uint64_t window_ns,
    uintptr_t num_buckets,
    uint8_t exempt_cancels
) {
    risk_go_create_bucketed_window_res_t res;
    res.ptr = NULL;
    res.status = risk_bucketed_window_create(
        max_commands, window_ns, num_buckets, exempt_cancels, &res.ptr);
    if (res.status != RISK_STATUS_OK) {
        res.err_detail = risk_go_capture_stateless_err(res.status);
    }
    return res;
}

static inline risk_go_u8_res_t risk_go_bucketed_window_check_and_record(
    risk_bucketed_window_t *window,
    uint64_t now_ns,
    uint8_t is_cancel,
    risk_error_detail_t *err_detail
) {
    risk_go_u8_res_t res;
    res.value = 0;
    res.status = risk_go_capture_err(
        risk_bucketed_window_check_and_record(window, now_ns, is_cancel, &res.value), err_detail);
    return res;
}

static inline risk_go_create_borrow_tracker_res_t risk_go_borrow_tracker_create(void) {
    risk_go_create_borrow_tracker_res_t res;
    res.ptr = NULL;
    res.status = risk_borrow_tracker_create(&res.ptr);
    if (res.status != RISK_STATUS_OK) {
        res.err_detail = risk_go_capture_stateless_err(res.status);
    }
    return res;
}

static inline risk_status_t risk_go_borrow_tracker_set_allocated_borrow(
    risk_borrow_tracker_t *tracker,
    uint64_t account_id,
    uint64_t asset_id,
    uint64_t qty,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_borrow_tracker_set_allocated_borrow(tracker, account_id, asset_id, qty),
        err_detail);
}

static inline risk_go_u64_res_t risk_go_borrow_tracker_allocated_borrow(
    const risk_borrow_tracker_t *tracker,
    uint64_t account_id,
    uint64_t asset_id,
    risk_error_detail_t *err_detail
) {
    risk_go_u64_res_t res;
    res.value = 0;
    res.status = risk_go_capture_err(
        risk_borrow_tracker_allocated_borrow(tracker, account_id, asset_id, &res.value),
        err_detail);
    return res;
}

static inline risk_go_verdict_res_t risk_go_borrow_tracker_check_short_locate(
    const risk_borrow_tracker_t *tracker,
    uint64_t account_id,
    uint64_t asset_id,
    risk_i128_t current_position,
    uint64_t resting_short_sells,
    uint64_t sell_qty,
    risk_error_detail_t *err_detail
) {
    risk_go_verdict_res_t res;
    res.verdict.struct_size = (uint32_t)sizeof(risk_verdict_t);
    res.verdict.approved = 0;
    res.verdict.reject_reason = RISK_REJECT_NONE;
    res.status = risk_go_capture_err(
        risk_borrow_tracker_check_short_locate(
            tracker, account_id, asset_id, current_position, resting_short_sells, sell_qty,
            &res.verdict),
        err_detail);
    return res;
}

static inline risk_go_create_luld_breaker_res_t risk_go_luld_breaker_create(
    uint32_t threshold_bps,
    uint64_t window_ns,
    uint64_t cooldown_ns,
    risk_u128_t initial_price_ticks,
    uint64_t now_ns
) {
    risk_go_create_luld_breaker_res_t res;
    res.ptr = NULL;
    res.status = risk_luld_breaker_create(
        threshold_bps, window_ns, cooldown_ns, initial_price_ticks, now_ns, &res.ptr);
    if (res.status != RISK_STATUS_OK) {
        res.err_detail = risk_go_capture_stateless_err(res.status);
    }
    return res;
}

static inline risk_go_u8_res_t risk_go_luld_breaker_is_halted(
    const risk_luld_breaker_t *breaker,
    uint64_t now_ns,
    risk_error_detail_t *err_detail
) {
    risk_go_u8_res_t res;
    res.value = 0;
    res.status = risk_go_capture_err(
        risk_luld_breaker_is_halted(breaker, now_ns, &res.value), err_detail);
    return res;
}

static inline risk_go_verdict_res_t risk_go_luld_breaker_observe_price(
    risk_luld_breaker_t *breaker,
    risk_u128_t price_ticks,
    uint64_t now_ns,
    risk_error_detail_t *err_detail
) {
    risk_go_verdict_res_t res;
    res.verdict.struct_size = (uint32_t)sizeof(risk_verdict_t);
    res.verdict.approved = 0;
    res.verdict.reject_reason = RISK_REJECT_NONE;
    res.status = risk_go_capture_err(
        risk_luld_breaker_observe_price(breaker, price_ticks, now_ns, &res.verdict),
        err_detail);
    return res;
}

/* ---- DenseScenarioCache ---- */

static inline risk_go_create_scenario_res_t risk_go_dense_scenario_cache_create(
    risk_dense_scenario_config_t cfg
) {
    risk_go_create_scenario_res_t res;
    res.ptr = NULL;
    cfg.struct_size = (uint32_t)sizeof(risk_dense_scenario_config_t);
    res.status = risk_dense_scenario_cache_create(&cfg, &res.ptr);
    if (res.status != RISK_STATUS_OK) {
        res.err_detail = risk_go_capture_stateless_err(res.status);
    }
    return res;
}

static inline risk_status_t risk_go_dense_scenario_cache_reset(
    risk_dense_scenario_cache_t *cache,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(risk_dense_scenario_cache_reset(cache), err_detail);
}

static inline risk_go_usize_res_t risk_go_dense_scenario_cache_num_scenarios(
    const risk_dense_scenario_cache_t *cache,
    risk_error_detail_t *err_detail
) {
    risk_go_usize_res_t res;
    res.value = 0;
    res.status = risk_go_capture_err(
        risk_dense_scenario_cache_num_scenarios(cache, &res.value), err_detail);
    return res;
}

static inline risk_status_t risk_go_dense_scenario_cache_apply_leg_delta(
    risk_dense_scenario_cache_t *cache,
    const risk_i128_t *old_leg,
    uintptr_t old_leg_len,
    const risk_i128_t *new_leg,
    uintptr_t new_leg_len,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_dense_scenario_cache_apply_leg_delta(
            cache, old_leg, old_leg_len, new_leg, new_leg_len),
        err_detail);
}

static inline risk_status_t risk_go_dense_scenario_cache_apply_order_delta(
    risk_dense_scenario_cache_t *cache,
    const risk_i128_t *old_order_losses,
    uintptr_t old_order_losses_len,
    risk_i128_t old_d_adm,
    const risk_i128_t *new_order_losses,
    uintptr_t new_order_losses_len,
    risk_i128_t new_d_adm,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_dense_scenario_cache_apply_order_delta(
            cache, old_order_losses, old_order_losses_len, old_d_adm,
            new_order_losses, new_order_losses_len, new_d_adm),
        err_detail);
}

static inline risk_status_t risk_go_dense_scenario_cache_set_floors(
    risk_dense_scenario_cache_t *cache,
    risk_i128_t short_option_floor,
    risk_i128_t linear_floor,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_dense_scenario_cache_set_floors(cache, short_option_floor, linear_floor),
        err_detail);
}

static inline risk_status_t risk_go_dense_scenario_cache_add_floor_deltas(
    risk_dense_scenario_cache_t *cache,
    risk_i128_t short_delta,
    risk_i128_t linear_delta,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_dense_scenario_cache_add_floor_deltas(cache, short_delta, linear_delta),
        err_detail);
}

static inline risk_go_i128_res_t risk_go_dense_scenario_cache_current_b(
    const risk_dense_scenario_cache_t *cache,
    risk_error_detail_t *err_detail
) {
    risk_go_i128_res_t res;
    res.value.lo = 0;
    res.value.hi = 0;
    res.status = risk_go_capture_err(
        risk_dense_scenario_cache_current_b(cache, &res.value), err_detail);
    return res;
}

static inline risk_go_i128_res_t risk_go_dense_scenario_cache_evaluate_candidate_delta(
    risk_dense_scenario_cache_t *cache,
    const risk_i128_t *cand_order_losses,
    uintptr_t cand_order_losses_len,
    risk_i128_t cand_d_adm,
    risk_i128_t cand_short_floor_delta,
    risk_i128_t cand_linear_floor_delta,
    risk_error_detail_t *err_detail
) {
    risk_go_i128_res_t res;
    res.value.lo = 0;
    res.value.hi = 0;
    res.status = risk_go_capture_err(
        risk_dense_scenario_cache_evaluate_candidate_delta(
            cache, cand_order_losses, cand_order_losses_len, cand_d_adm,
            cand_short_floor_delta, cand_linear_floor_delta, &res.value),
        err_detail);
    return res;
}

static inline risk_go_i128_res_t risk_go_dense_scenario_cache_evaluate_portfolio_b(
    risk_dense_scenario_cache_t *cache,
    const risk_i128_t *leg_losses_by_scenario,
    uintptr_t leg_losses_len,
    const risk_i128_t *order_losses_by_scenario,
    uintptr_t order_losses_len,
    const risk_i128_t *order_d_adm_terms,
    uintptr_t order_d_adm_len,
    risk_i128_t short_option_floor,
    risk_i128_t linear_floor,
    risk_error_detail_t *err_detail
) {
    risk_go_i128_res_t res;
    res.value.lo = 0;
    res.value.hi = 0;
    res.status = risk_go_capture_err(
        risk_dense_scenario_cache_evaluate_portfolio_b(
            cache, leg_losses_by_scenario, leg_losses_len,
            order_losses_by_scenario, order_losses_len,
            order_d_adm_terms, order_d_adm_len,
            short_option_floor, linear_floor, &res.value),
        err_detail);
    return res;
}

/* ---- Reduce-only causes and exposure query ---- */

static inline risk_status_t risk_go_hierarchical_gate_set_reduce_only_cause(
    risk_hierarchical_gate_t *gate,
    uint64_t instrument_id,
    risk_reduce_only_cause_t cause,
    uint8_t active,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_hierarchical_gate_set_reduce_only_cause(gate, instrument_id, cause, active), err_detail);
}

static inline risk_status_t risk_go_hierarchical_gate_set_market_rules_expiry(
    risk_hierarchical_gate_t *gate,
    uint64_t instrument_id,
    uint8_t has_expiry,
    uint64_t expires_at_ns,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_hierarchical_gate_set_market_rules_expiry(gate, instrument_id, has_expiry, expires_at_ns),
        err_detail);
}

static inline risk_go_u64_res_t risk_go_hierarchical_gate_reduce_only_causes(
    const risk_hierarchical_gate_t *gate,
    uint64_t instrument_id,
    uint64_t now_ns,
    risk_error_detail_t *err_detail
) {
    risk_go_u64_res_t res;
    risk_reduce_only_cause_t causes = 0;
    res.status = risk_go_capture_err(
        risk_hierarchical_gate_reduce_only_causes(gate, instrument_id, now_ns, &causes), err_detail);
    res.value = causes;
    return res;
}

static inline risk_status_t risk_go_admission_gate_set_reduce_only_cause(
    risk_admission_gate_t *gate,
    uint64_t instrument_id,
    risk_reduce_only_cause_t cause,
    uint8_t active,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_admission_gate_set_reduce_only_cause(gate, instrument_id, cause, active), err_detail);
}

static inline risk_status_t risk_go_admission_gate_set_market_rules_expiry(
    risk_admission_gate_t *gate,
    uint64_t instrument_id,
    uint8_t has_expiry,
    uint64_t expires_at_ns,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_admission_gate_set_market_rules_expiry(gate, instrument_id, has_expiry, expires_at_ns),
        err_detail);
}

static inline risk_go_u64_res_t risk_go_admission_gate_reduce_only_causes(
    const risk_admission_gate_t *gate,
    uint64_t instrument_id,
    uint64_t now_ns,
    risk_error_detail_t *err_detail
) {
    risk_go_u64_res_t res;
    risk_reduce_only_cause_t causes = 0;
    res.status = risk_go_capture_err(
        risk_admission_gate_reduce_only_causes(gate, instrument_id, now_ns, &causes), err_detail);
    res.value = causes;
    return res;
}

static inline risk_go_usize_res_t risk_go_admission_gate_exposure_adding_orders(
    const risk_admission_gate_t *gate,
    uint64_t instrument_id,
    const risk_account_position_t *positions,
    uintptr_t positions_len,
    risk_exposure_adding_order_t *out_orders,
    uintptr_t out_capacity,
    risk_error_detail_t *err_detail
) {
    risk_go_usize_res_t res;
    res.value = 0;
    res.status = risk_go_capture_err(
        risk_admission_gate_exposure_adding_orders(gate, instrument_id, positions, positions_len,
                                                   out_orders, out_capacity, &res.value),
        err_detail);
    return res;
}

#endif /* RISK_GO_SHIMS_H */
