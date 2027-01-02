#include <assert.h>
#include <limits.h>
#include <stdalign.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#include "risk.h"

/* ---- Compile-time ABI layout canaries ---- */
_Static_assert(sizeof(risk_u128_t) == 16 && alignof(risk_u128_t) == 8, "risk_u128_t layout");
_Static_assert(offsetof(risk_u128_t, lo) == 0 && offsetof(risk_u128_t, hi) == 8,
               "risk_u128_t offsets");

_Static_assert(sizeof(risk_i128_t) == 16 && alignof(risk_i128_t) == 8, "risk_i128_t layout");
_Static_assert(offsetof(risk_i128_t, lo) == 0 && offsetof(risk_i128_t, hi) == 8,
               "risk_i128_t offsets");

_Static_assert(sizeof(risk_hold_token_t) == 16 && alignof(risk_hold_token_t) == 8,
               "risk_hold_token_t layout");
_Static_assert(offsetof(risk_hold_token_t, gate_id) == 0 &&
                   offsetof(risk_hold_token_t, raw_token) == 8,
               "risk_hold_token_t offsets");

_Static_assert(sizeof(risk_replay_token_t) == 24 && alignof(risk_replay_token_t) == 8,
               "risk_replay_token_t layout");
_Static_assert(offsetof(risk_replay_token_t, has_logical_gate_id) == 0 &&
                   offsetof(risk_replay_token_t, logical_gate_id) == 8 &&
                   offsetof(risk_replay_token_t, raw_token) == 16,
               "risk_replay_token_t offsets");

_Static_assert(sizeof(risk_action_t) == 32 && alignof(risk_action_t) == 8, "risk_action_t layout");
_Static_assert(sizeof(risk_monitor_actions_t) == 104 && alignof(risk_monitor_actions_t) == 8,
               "risk_monitor_actions_t layout");
_Static_assert(offsetof(risk_monitor_actions_t, struct_size) == 0 &&
                   offsetof(risk_monitor_actions_t, len) == 4 &&
                   offsetof(risk_monitor_actions_t, actions) == 8,
               "risk_monitor_actions_t offsets");

_Static_assert(sizeof(risk_error_detail_t) == 304 && alignof(risk_error_detail_t) == 8,
               "risk_error_detail_t layout");
_Static_assert(sizeof(risk_dense_scenario_config_t) == 24u + 3u * sizeof(size_t) &&
                   alignof(risk_dense_scenario_config_t) == alignof(size_t),
               "risk_dense_scenario_config_t layout");

/* ---- Safe C11 128-bit helpers using unsigned uint64_t arithmetic only ---- */
static risk_u128_t u128_from_u64(uint64_t v) {
    risk_u128_t out = {v, 0};
    return out;
}

static risk_i128_t i128_from_i64(int64_t v) {
    risk_i128_t out = {(uint64_t)v, v < 0 ? (int64_t)-1 : (int64_t)0};
    return out;
}

static risk_i128_t i128_from_parts(uint64_t lo, int64_t hi) {
    risk_i128_t out = {lo, hi};
    return out;
}

static risk_u128_t u128_from_parts(uint64_t lo, uint64_t hi) {
    risk_u128_t out = {lo, hi};
    return out;
}

static bool u128_eq(risk_u128_t a, risk_u128_t b) { return a.lo == b.lo && a.hi == b.hi; }

static bool i128_eq(risk_i128_t a, risk_i128_t b) { return a.lo == b.lo && a.hi == b.hi; }

static risk_verdict_t init_verdict(void) {
    risk_verdict_t v;
    memset(&v, 0, sizeof(v));
    v.struct_size = (uint32_t)sizeof(v);
    return v;
}

static risk_monitor_actions_t init_actions(void) {
    risk_monitor_actions_t a;
    memset(&a, 0, sizeof(a));
    a.struct_size = (uint32_t)sizeof(a);
    return a;
}

static risk_hold_result_t init_hold_result(void) {
    risk_hold_result_t r;
    memset(&r, 0, sizeof(r));
    r.struct_size = (uint32_t)sizeof(r);
    return r;
}

static risk_context_t make_ctx(uint64_t account_id, uint64_t instrument_id) {
    risk_context_t c;
    memset(&c, 0, sizeof(c));
    c.struct_size = (uint32_t)sizeof(c);
    c.venue_id = 1;
    c.account_id = account_id;
    c.strategy_id = 10;
    c.underlying_id = 100;
    c.instrument_id = instrument_id;
    return c;
}

static risk_new_order_input_t make_perp_order(uint64_t inst_id, risk_side_t side, uint64_t qty,
                                              uint64_t limit_px, uint64_t mark_px) {
    risk_new_order_input_t o;
    memset(&o, 0, sizeof(o));
    o.struct_size = (uint32_t)sizeof(o);
    o.kind = RISK_INSTRUMENT_LINEAR_FUTURE_OR_PERP;
    o.side = side;
    o.is_cancel = 0;
    o.instrument_id = inst_id;
    o.qty_lots = qty;
    o.limit_price_ticks = u128_from_u64(limit_px);
    o.lot_size = u128_from_u64(1);
    o.contract_num = u128_from_u64(1);
    o.contract_den = u128_from_u64(1);
    o.mark_price_ticks = u128_from_u64(mark_px);
    o.index_price_ticks = u128_from_u64(mark_px);
    o.tick_size = u128_from_u64(1);
    return o;
}

static void test_version_and_validation_edges(void) {
    risk_abi_version_t ver = risk_abi_version();
    assert(ver.major == RISK_ABI_MAJOR);
    assert(ver.minor == RISK_ABI_MINOR);
    assert(ver.major == 0u && ver.minor == 2u);
    assert(ver.feature_flags == 0u);
    assert(risk_crate_version() != NULL);
    assert(strlen(risk_crate_version()) > 0);
    assert(strcmp(risk_status_str(RISK_STATUS_OK), "OK") == 0);
    assert(strcmp(risk_reject_reason_str(RISK_REJECT_NONE), "NONE") == 0);

    /* Null pointer checks */
    assert(risk_pre_trade_gate_create(NULL) == RISK_STATUS_NULL_POINTER);
    risk_pre_trade_gate_destroy(NULL);
    risk_hierarchical_gate_destroy(NULL);
    risk_admission_gate_destroy(NULL);
    risk_privileged_cap_destroy(NULL);
    risk_monitor_destroy(NULL);
    risk_token_bucket_destroy(NULL);
    risk_ring_window_destroy(NULL);
    risk_bucketed_window_destroy(NULL);
    risk_borrow_tracker_destroy(NULL);
    risk_luld_breaker_destroy(NULL);
    risk_dense_scenario_cache_destroy(NULL);

    /* Invalid struct_size & enum validation */
    risk_pre_trade_gate_t *pre = NULL;
    assert(risk_pre_trade_gate_create(&pre) == RISK_STATUS_OK);
    assert(risk_pre_trade_gate_set_global_mode(pre, 99u) == RISK_STATUS_INVALID_ENUM);

    risk_order_limits_t bad_lim;
    memset(&bad_lim, 0, sizeof(bad_lim));
    bad_lim.struct_size = 4u;
    assert(risk_pre_trade_gate_set_limits(pre, 1, &bad_lim) == RISK_STATUS_INVALID_STRUCT_SIZE);

    bad_lim.struct_size = (uint32_t)sizeof(bad_lim);
    bad_lim.has_max_order_qty = 2u; /* non-{0,1} boolean */
    assert(risk_pre_trade_gate_set_limits(pre, 1, &bad_lim) == RISK_STATUS_INVALID_ENUM);

    risk_order_check_input_t inp;
    memset(&inp, 0, sizeof(inp));
    inp.struct_size = (uint32_t)sizeof(inp);
    inp.side = RISK_SIDE_BUY;
    inp.instrument_id = 1;
    inp.qty = 5;
    risk_verdict_t v_bad = init_verdict();
    v_bad.struct_size = 0u;
    assert(risk_pre_trade_gate_evaluate(pre, &inp, &v_bad) == RISK_STATUS_INVALID_STRUCT_SIZE);

    /* Misaligned pointer test */
    uint8_t raw_buf[sizeof(risk_verdict_t) + 8];
    risk_verdict_t *misaligned = (risk_verdict_t *)(raw_buf + 1);
    assert(risk_pre_trade_gate_evaluate(pre, &inp, misaligned) == RISK_STATUS_INVALID_ALIGNMENT);

    risk_pre_trade_gate_destroy(pre);
}

static void test_i128_and_pre_trade_gate(void) {
    risk_pre_trade_gate_t *gate = NULL;
    assert(risk_pre_trade_gate_create(&gate) == RISK_STATUS_OK);

    risk_order_limits_t lim;
    memset(&lim, 0, sizeof(lim));
    lim.struct_size = (uint32_t)sizeof(lim);
    lim.has_max_order_qty = 1;
    lim.max_order_qty = 100;
    lim.has_max_position_abs = 1;
    /* 2^64 boundary: lo = 0, hi = 1 */
    lim.max_position_abs = i128_from_parts(0u, 1);
    lim.has_max_open_orders = 1;
    lim.max_open_orders = 4;
    assert(risk_pre_trade_gate_set_limits(gate, 7, &lim) == RISK_STATUS_OK);

    /* Test position near -2^64 (lo = 1, hi = -1 -> -2^64 + 1) + Buy 1 -> -2^64 + 2 */
    risk_order_check_input_t inp;
    memset(&inp, 0, sizeof(inp));
    inp.struct_size = (uint32_t)sizeof(inp);
    inp.side = RISK_SIDE_BUY;
    inp.instrument_id = 7;
    inp.qty = 1;
    inp.current_position = i128_from_parts(1u, -1);
    inp.open_orders = 0;

    risk_verdict_t verdict = init_verdict();
    assert(risk_pre_trade_gate_evaluate(gate, &inp, &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 1 && verdict.reject_reason == RISK_REJECT_NONE);

    /* Sell 2 from -2^64 + 1 -> -2^64 - 1, magnitude exceeds max_position_abs (2^64) */
    inp.side = RISK_SIDE_SELL;
    inp.qty = 2;
    assert(risk_pre_trade_gate_evaluate(gate, &inp, &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 0 && verdict.reject_reason == RISK_REJECT_POSITION_LIMIT_EXCEEDED);

    /* i128::MAX + Buy 1 -> ArithmeticOverflow */
    inp.side = RISK_SIDE_BUY;
    inp.qty = 1;
    inp.current_position = i128_from_parts(UINT64_MAX, INT64_MAX);
    assert(risk_pre_trade_gate_evaluate(gate, &inp, &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 0 && verdict.reject_reason == RISK_REJECT_ARITHMETIC_OVERFLOW);

    /* i128::MIN + Sell 1 -> ArithmeticOverflow */
    inp.side = RISK_SIDE_SELL;
    inp.qty = 1;
    inp.current_position = i128_from_parts(0u, INT64_MIN);
    assert(risk_pre_trade_gate_evaluate(gate, &inp, &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 0 && verdict.reject_reason == RISK_REJECT_ARITHMETIC_OVERFLOW);

    /* ReduceOnly mode */
    assert(risk_pre_trade_gate_set_instrument_mode(gate, 7, RISK_KILL_SWITCH_REDUCE_ONLY) ==
           RISK_STATUS_OK);
    inp.side = RISK_SIDE_BUY;
    inp.qty = 10;
    inp.current_position = i128_from_i64(-20);
    assert(risk_pre_trade_gate_evaluate(gate, &inp, &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 1);

    inp.side = RISK_SIDE_SELL;
    assert(risk_pre_trade_gate_evaluate(gate, &inp, &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 0 && verdict.reject_reason == RISK_REJECT_REDUCE_ONLY_REQUIRED);

    /* Global mode Halted */
    assert(risk_pre_trade_gate_set_global_mode(gate, RISK_KILL_SWITCH_HALTED) == RISK_STATUS_OK);
    risk_kill_switch_mode_t gmode = RISK_KILL_SWITCH_ACTIVE;
    assert(risk_pre_trade_gate_global_mode(gate, &gmode) == RISK_STATUS_OK);
    assert(gmode == RISK_KILL_SWITCH_HALTED);
    inp.side = RISK_SIDE_BUY;
    assert(risk_pre_trade_gate_evaluate(gate, &inp, &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 0 && verdict.reject_reason == RISK_REJECT_KILL_SWITCH_HALTED);

    risk_pre_trade_gate_destroy(gate);
}

static void test_reference_price_limits(void) {
    assert(RISK_REJECT_ORACLE_PRICE_MISSING == 38 && RISK_REJECT_MARK_BAND_EXCEEDED == 46);
    assert(strcmp(risk_reject_reason_str(RISK_REJECT_STALE_ORACLE_PRICE), "STALE_ORACLE_PRICE") == 0);

    risk_hierarchical_gate_t *gate = NULL;
    assert(risk_hierarchical_gate_create(&gate) == RISK_STATUS_OK);
    risk_scope_limits_t lim;
    memset(&lim, 0, sizeof(lim));
    lim.struct_size = (uint32_t)sizeof(lim);
    lim.reference_prices.has_oracle_adverse_bps = 1;
    lim.reference_prices.oracle_adverse_bps = 500;
    lim.reference_prices.has_oracle_passive_bps = 1;
    lim.reference_prices.oracle_passive_bps = 1000;
    lim.reference_prices.has_max_oracle_age_ns = 1;
    lim.reference_prices.max_oracle_age_ns = 100;
    risk_scope_key_t scope = {RISK_SCOPE_GLOBAL, 0, 0};
    assert(risk_hierarchical_gate_set_limits(gate, scope, &lim) == RISK_STATUS_OK);

    risk_context_t ctx = make_ctx(1, 1);
    risk_new_order_input_t order = make_perp_order(1, RISK_SIDE_BUY, 1, 900, 1000);
    risk_reference_quote_t quote;
    memset(&quote, 0, sizeof(quote));
    quote.struct_size = (uint32_t)sizeof(quote);
    quote.index_ticks = u128_from_u64(1000);
    quote.timestamp_ns = 1000;
    risk_i128_t flat;
    memset(&flat, 0, sizeof(flat));
    risk_verdict_t verdict;
    memset(&verdict, 0, sizeof(verdict));
    verdict.struct_size = (uint32_t)sizeof(verdict);

#define EVAL_REFERENCE()                                                                          \
    assert(risk_hierarchical_gate_evaluate(gate, &ctx, &order, flat, 0, NULL, 0, &quote, 1000,     \
                                           &verdict) == RISK_STATUS_OK)
    EVAL_REFERENCE();
    assert(verdict.reject_reason == RISK_REJECT_ORACLE_PRICE_MISSING);
    quote.oracle_price.is_present = 1;
    quote.oracle_price.timestamp_ns = 900;
    quote.oracle_price.price_ticks = u128_from_u64(1000);
    EVAL_REFERENCE();
    assert(verdict.approved == 1);
    order.limit_price_ticks = u128_from_u64(899);
    EVAL_REFERENCE();
    assert(verdict.reject_reason == RISK_REJECT_ORACLE_BAND_EXCEEDED);
    quote.oracle_price.timestamp_ns = 899;
    EVAL_REFERENCE();
    assert(verdict.reject_reason == RISK_REJECT_STALE_ORACLE_PRICE);
    quote.oracle_price.is_present = 2;
    assert(risk_hierarchical_gate_evaluate(gate, &ctx, &order, flat, 0, NULL, 0, &quote, 1000,
                                           &verdict) == RISK_STATUS_INVALID_ENUM);
#undef EVAL_REFERENCE

    lim.reference_prices.oracle_adverse_bps = 10000;
    assert(risk_hierarchical_gate_set_limits(gate, scope, &lim) != RISK_STATUS_OK);
    risk_hierarchical_gate_destroy(gate);
}

static void test_hierarchical_gate(void) {
    risk_hierarchical_gate_t *hgate = NULL;
    assert(risk_hierarchical_gate_create(&hgate) == RISK_STATUS_OK);

    risk_scope_limits_t global_lim;
    memset(&global_lim, 0, sizeof(global_lim));
    global_lim.struct_size = (uint32_t)sizeof(global_lim);
    global_lim.kill_switch = RISK_KILL_SWITCH_ACTIVE;
    global_lim.has_max_order_qty = 1;
    global_lim.max_order_qty = 40;
    global_lim.has_price_band_bps = 1;
    global_lim.price_band_bps = 500;
    global_lim.has_max_md_age_ns = 1;
    global_lim.max_md_age_ns = 2000000000ULL;

    risk_scope_key_t global_scope = {RISK_SCOPE_GLOBAL, 0, 0};
    assert(risk_hierarchical_gate_set_limits(hgate, global_scope, &global_lim) == RISK_STATUS_OK);

    /* Child cannot relax Global max_order_qty = 40 */
    risk_scope_limits_t acct_lim;
    memset(&acct_lim, 0, sizeof(acct_lim));
    acct_lim.struct_size = (uint32_t)sizeof(acct_lim);
    acct_lim.kill_switch = RISK_KILL_SWITCH_ACTIVE;
    acct_lim.has_max_order_qty = 1;
    acct_lim.max_order_qty = 100;
    acct_lim.aggregates.has_max_gross_notional = 1;
    acct_lim.aggregates.max_gross_notional = u128_from_u64(50000);
    risk_scope_key_t acct_scope = {RISK_SCOPE_ACCOUNT, 0, 1};
    assert(risk_hierarchical_gate_set_limits(hgate, acct_scope, &acct_lim) == RISK_STATUS_OK);

    risk_context_t ctx = make_ctx(1, 1);
    risk_new_order_input_t order = make_perp_order(1, RISK_SIDE_BUY, 25, 1020, 1000);

    risk_reference_quote_t quote;
    memset(&quote, 0, sizeof(quote));
    quote.struct_size = (uint32_t)sizeof(quote);
    quote.has_mark_ticks = 1;
    quote.index_ticks = u128_from_u64(1000);
    quote.mark_ticks = u128_from_u64(1000);
    quote.timestamp_ns = 9500000000ULL;

    risk_scope_exposure_t scope_exp;
    memset(&scope_exp, 0, sizeof(scope_exp));
    scope_exp.scope = acct_scope;
    scope_exp.gross_notional = i128_from_i64(1000);

    risk_verdict_t verdict = init_verdict();
    assert(risk_hierarchical_gate_evaluate(hgate, &ctx, &order, i128_from_i64(0), 0, &scope_exp, 1,
                                           &quote, 10000000000ULL, &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 1);

    /* Codex P1 regression checks on HierarchicalGate:
     * Limit = 50,000; order = buy 25 @ 1,020 (notional = 25,500):
     * - gross_notional = 49,000 -> rejected (GROSS_NOTIONAL_EXCEEDED = 9)
     * - missing exposure (NULL, 0) -> fail closed (INVALID_STATE), NEVER approved
     * - wrong scope key -> fail closed (INVALID_STATE)
     * - explicit 0 row -> approved
     * - duplicate scope keys -> RISK_STATUS_INVALID_INPUT */
    scope_exp.gross_notional = i128_from_i64(49000);
    assert(risk_hierarchical_gate_evaluate(hgate, &ctx, &order, i128_from_i64(0), 0, &scope_exp, 1,
                                           &quote, 10000000000ULL, &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 0 && verdict.reject_reason == RISK_REJECT_GROSS_NOTIONAL_EXCEEDED);

    assert(risk_hierarchical_gate_evaluate(hgate, &ctx, &order, i128_from_i64(0), 0, NULL, 0,
                                           &quote, 10000000000ULL, &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 0 && verdict.reject_reason == RISK_REJECT_INVALID_STATE);

    risk_scope_exposure_t wrong_scope = scope_exp;
    wrong_scope.scope = (risk_scope_key_t){RISK_SCOPE_ACCOUNT, 0, 999};
    wrong_scope.gross_notional = i128_from_i64(0);
    assert(risk_hierarchical_gate_evaluate(hgate, &ctx, &order, i128_from_i64(0), 0, &wrong_scope, 1,
                                           &quote, 10000000000ULL, &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 0 && verdict.reject_reason == RISK_REJECT_INVALID_STATE);

    scope_exp.gross_notional = i128_from_i64(0);
    assert(risk_hierarchical_gate_evaluate(hgate, &ctx, &order, i128_from_i64(0), 0, &scope_exp, 1,
                                           &quote, 10000000000ULL, &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 1);

    risk_scope_exposure_t dup_scopes[2] = {scope_exp, scope_exp};
    assert(risk_hierarchical_gate_evaluate(hgate, &ctx, &order, i128_from_i64(0), 0, dup_scopes, 2,
                                           &quote, 10000000000ULL,
                                           &verdict) == RISK_STATUS_INVALID_INPUT);

    /* Also verify position_abs and net_notional fail closed when missing and reject duplicates */
    risk_hierarchical_gate_t *hgate_pn = NULL;
    assert(risk_hierarchical_gate_create(&hgate_pn) == RISK_STATUS_OK);
    risk_scope_limits_t pn_lim;
    memset(&pn_lim, 0, sizeof(pn_lim));
    pn_lim.struct_size = (uint32_t)sizeof(pn_lim);
    pn_lim.kill_switch = RISK_KILL_SWITCH_ACTIVE;
    pn_lim.aggregates.has_max_position_abs = 1;
    pn_lim.aggregates.max_position_abs = i128_from_i64(30);
    pn_lim.aggregates.has_max_net_notional = 1;
    pn_lim.aggregates.max_net_notional = u128_from_u64(30000);
    assert(risk_hierarchical_gate_set_limits(hgate_pn, acct_scope, &pn_lim) == RISK_STATUS_OK);
    assert(risk_hierarchical_gate_evaluate(hgate_pn, &ctx, &order, i128_from_i64(0), 0, NULL, 0,
                                           &quote, 10000000000ULL, &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 0 && verdict.reject_reason == RISK_REJECT_INVALID_STATE);
    scope_exp.position_lots = 0;
    scope_exp.gross_notional = i128_from_i64(0);
    scope_exp.net_notional = i128_from_i64(0);
    assert(risk_hierarchical_gate_evaluate(hgate_pn, &ctx, &order, i128_from_i64(0), 0, &scope_exp,
                                           1, &quote, 10000000000ULL, &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 1);
    scope_exp.position_lots = 10;
    assert(risk_hierarchical_gate_evaluate(hgate_pn, &ctx, &order, i128_from_i64(0), 0, &scope_exp,
                                           1, &quote, 10000000000ULL, &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 0 && verdict.reject_reason == RISK_REJECT_POSITION_LIMIT_EXCEEDED);
    scope_exp.position_lots = 0;
    scope_exp.net_notional = i128_from_i64(10000);
    assert(risk_hierarchical_gate_evaluate(hgate_pn, &ctx, &order, i128_from_i64(0), 0, &scope_exp,
                                           1, &quote, 10000000000ULL, &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 0 && verdict.reject_reason == RISK_REJECT_NET_NOTIONAL_EXCEEDED);
    risk_hierarchical_gate_destroy(hgate_pn);

    /* (NULL, 0) allowed when empty */
    risk_new_order_input_t big_order = make_perp_order(1, RISK_SIDE_BUY, 45, 1000, 1000);
    assert(risk_hierarchical_gate_evaluate(hgate, &ctx, &big_order, i128_from_i64(0), 0, NULL, 0,
                                           &quote, 10000000000ULL, &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 0 && verdict.reject_reason == RISK_REJECT_ORDER_QTY_EXCEEDED);

    /* (NULL, 1) rejected with NULL_POINTER */
    assert(risk_hierarchical_gate_evaluate(hgate, &ctx, &big_order, i128_from_i64(0), 0, NULL, 1,
                                           &quote, 10000000000ULL,
                                           &verdict) == RISK_STATUS_NULL_POINTER);

    /* Price band breach */
    risk_new_order_input_t band_order = make_perp_order(1, RISK_SIDE_BUY, 10, 1060, 1000);
    assert(risk_hierarchical_gate_evaluate(hgate, &ctx, &band_order, i128_from_i64(0), 0, NULL, 0,
                                           &quote, 10000000000ULL, &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 0 && verdict.reject_reason == RISK_REJECT_PRICE_BAND_EXCEEDED);

    /* u128::MAX test via HierarchicalGate max_order_notional */
    risk_scope_limits_t umax_lim;
    memset(&umax_lim, 0, sizeof(umax_lim));
    umax_lim.struct_size = (uint32_t)sizeof(umax_lim);
    umax_lim.kill_switch = RISK_KILL_SWITCH_ACTIVE;
    umax_lim.has_max_order_notional = 1;
    umax_lim.max_order_notional = u128_from_parts(UINT64_MAX, UINT64_MAX);
    assert(risk_hierarchical_gate_set_limits(hgate, (risk_scope_key_t){RISK_SCOPE_VENUE, 0, 1},
                                             &umax_lim) == RISK_STATUS_OK);

    /* set_mode preserves limits */
    assert(risk_hierarchical_gate_set_mode(hgate, acct_scope, RISK_KILL_SWITCH_HALTED) ==
           RISK_STATUS_OK);
    assert(risk_hierarchical_gate_evaluate(hgate, &ctx, &order, i128_from_i64(0), 0, NULL, 0,
                                           &quote, 10000000000ULL, &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 0 && verdict.reject_reason == RISK_REJECT_KILL_SWITCH_HALTED);

    uint64_t epoch = 0;
    assert(risk_hierarchical_gate_config_epoch(hgate, &epoch) == RISK_STATUS_OK);
    assert(epoch > 0);

    risk_hierarchical_gate_destroy(hgate);
}

static void test_rate_limiters_and_limits(void) {
    /* Token bucket */
    risk_token_bucket_t *tb = NULL;
    assert(risk_token_bucket_create(5, 10, 0, 1, &tb) == RISK_STATUS_OK);
    uint8_t allowed = 0;
    assert(risk_token_bucket_try_consume(tb, 0, 5, 0, &allowed) == RISK_STATUS_OK);
    assert(allowed == 1);
    assert(risk_token_bucket_try_consume(tb, 0, 1, 0, &allowed) == RISK_STATUS_OK);
    assert(allowed == 0);
    assert(risk_token_bucket_try_consume(tb, 0, 1, 1, &allowed) == RISK_STATUS_OK);
    assert(allowed == 1); /* cancel exempt */
    assert(risk_token_bucket_refill(tb, 500000000ULL) == RISK_STATUS_OK);
    uint64_t whole = 0;
    assert(risk_token_bucket_whole_tokens(tb, &whole) == RISK_STATUS_OK);
    assert(whole == 5);
    risk_u128_t scaled = u128_from_u64(0);
    assert(risk_token_bucket_scaled_tokens(tb, &scaled) == RISK_STATUS_OK);
    assert(u128_eq(scaled, u128_from_u64(5000000000ULL)));
    risk_token_bucket_destroy(tb);

    /* Ring window */
    risk_ring_window_t *rw = NULL;
    assert(risk_ring_window_create(2, 1000, 1, &rw) == RISK_STATUS_OK);
    assert(risk_ring_window_check_and_record(rw, 100, 0, &allowed) == RISK_STATUS_OK && allowed);
    assert(risk_ring_window_check_and_record(rw, 200, 0, &allowed) == RISK_STATUS_OK && allowed);
    assert(risk_ring_window_check_and_record(rw, 300, 0, &allowed) == RISK_STATUS_OK && !allowed);
    assert(risk_ring_window_check_and_record(rw, 1100, 0, &allowed) == RISK_STATUS_OK && allowed);
    size_t cnt = 0;
    assert(risk_ring_window_current_count(rw, &cnt) == RISK_STATUS_OK && cnt == 2);
    risk_ring_window_destroy(rw);

    /* Bucketed window */
    risk_bucketed_window_t *bw = NULL;
    assert(risk_bucketed_window_create(2, 1000, 10, 0, &bw) == RISK_STATUS_OK);
    assert(risk_bucketed_window_check_and_record(bw, 100, 0, &allowed) == RISK_STATUS_OK &&
           allowed);
    assert(risk_bucketed_window_check_and_record(bw, 150, 0, &allowed) == RISK_STATUS_OK &&
           allowed);
    assert(risk_bucketed_window_check_and_record(bw, 200, 0, &allowed) == RISK_STATUS_OK &&
           !allowed);
    risk_bucketed_window_destroy(bw);

    /* OTR */
    risk_otr_config_t otr;
    memset(&otr, 0, sizeof(otr));
    otr.struct_size = (uint32_t)sizeof(otr);
    otr.free_allowance = 2;
    otr.max_ratio = 3;
    otr.exempt_reduce_only = 1;
    assert(risk_check_otr(4, 1, &otr, 0, 0, &allowed) == RISK_STATUS_OK && allowed == 1);
    assert(risk_check_otr(5, 1, &otr, 0, 0, &allowed) == RISK_STATUS_OK && allowed == 0);
    assert(risk_check_otr(5, 1, &otr, 0, 1, &allowed) == RISK_STATUS_OK && allowed == 1);

    /* BorrowTracker */
    risk_borrow_tracker_t *bt = NULL;
    assert(risk_borrow_tracker_create(&bt) == RISK_STATUS_OK);
    assert(risk_borrow_tracker_set_allocated_borrow(bt, 1, 9, 50) == RISK_STATUS_OK);
    uint64_t borrow_qty = 0;
    assert(risk_borrow_tracker_allocated_borrow(bt, 1, 9, &borrow_qty) == RISK_STATUS_OK &&
           borrow_qty == 50);
    risk_verdict_t verdict = init_verdict();
    assert(risk_borrow_tracker_check_short_locate(bt, 1, 9, i128_from_i64(-10), 20, 20,
                                                  &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 1);
    assert(risk_borrow_tracker_check_short_locate(bt, 1, 9, i128_from_i64(-10), 20, 21,
                                                  &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 0 && verdict.reject_reason == RISK_REJECT_SHORT_LOCATE_INSUFFICIENT);
    risk_borrow_tracker_destroy(bt);

    /* LuldBreaker */
    risk_luld_breaker_t *lb = NULL;
    assert(risk_luld_breaker_create(500, 1000, 5000, u128_from_u64(1000), 100, &lb) ==
           RISK_STATUS_OK);
    assert(risk_luld_breaker_observe_price(lb, u128_from_u64(1040), 200, &verdict) ==
           RISK_STATUS_OK);
    assert(verdict.approved == 1);
    assert(risk_luld_breaker_observe_price(lb, u128_from_u64(1060), 300, &verdict) ==
           RISK_STATUS_OK);
    assert(verdict.approved == 0 && verdict.reject_reason == RISK_REJECT_CIRCUIT_BREAKER_TRIPPED);
    uint8_t halted = 0;
    assert(risk_luld_breaker_is_halted(lb, 1000, &halted) == RISK_STATUS_OK && halted == 1);
    assert(risk_luld_breaker_is_halted(lb, 5300, &halted) == RISK_STATUS_OK && halted == 0);
    risk_luld_breaker_destroy(lb);
}

static void test_action_quota(void) {
    risk_action_quota_config_t cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.struct_size = (uint32_t)sizeof(cfg);
    cfg.initial_allowance = 100;
    cfg.credit_actions = 1;
    cfg.credit_notional = u128_from_u64(10);
    cfg.cancel_extra = 50;
    cfg.cancel_multiplier = 2;
    cfg.reserve = 10;
    cfg.recovery_interval_ns = 1000;
    cfg.has_recovery_interval_ns = 1;

    risk_action_quota_t *quota = NULL;
    risk_action_quota_destroy(NULL);
    assert(risk_action_quota_create(NULL, 0, &quota) == RISK_STATUS_NULL_POINTER);
    cfg.cancel_multiplier = 0;
    assert(risk_action_quota_create(&cfg, 0, &quota) == RISK_STATUS_INVALID_CONFIG);
    cfg.cancel_multiplier = 2;
    assert(risk_action_quota_create(&cfg, 0, &quota) == RISK_STATUS_OK);

    risk_quota_action_t batch[3];
    memset(batch, 0, sizeof(batch));
    batch[0].class_ = RISK_QUOTA_CLASS_ORDINARY;
    batch[0].weight = 90;
    batch[1].class_ = RISK_QUOTA_CLASS_RISK_REDUCING;
    batch[1].weight = 10;
    batch[2].class_ = RISK_QUOTA_CLASS_CANCEL;
    batch[2].weight = 51;
    risk_verdict_t verdict = init_verdict();
    assert(risk_action_quota_try_consume(quota, 1, batch, 3, &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 0 && verdict.reject_reason == RISK_REJECT_ACTION_QUOTA_EXCEEDED);
    assert(RISK_REJECT_ACTION_QUOTA_EXCEEDED == 35);
    batch[2].weight = 50;
    assert(risk_action_quota_check(quota, 1, batch, 3, &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 1);

    /* A call that fails uses nothing */
    risk_verdict_t bad_verdict = init_verdict();
    bad_verdict.struct_size = 1;
    assert(risk_action_quota_try_consume(quota, 1, batch, 3, &bad_verdict) ==
           RISK_STATUS_INVALID_STRUCT_SIZE);
    assert(risk_action_quota_try_consume(quota, 1, batch, 0, &verdict) ==
           RISK_STATUS_INVALID_INPUT);
    batch[0].class_ = 9;
    assert(risk_action_quota_try_consume(quota, 1, batch, 3, &verdict) ==
           RISK_STATUS_INVALID_ENUM);
    batch[0].class_ = RISK_QUOTA_CLASS_ORDINARY;
    risk_action_quota_status_t status;
    memset(&status, 0, sizeof(status));
    status.struct_size = (uint32_t)sizeof(status);
    assert(risk_action_quota_status(quota, &status) == RISK_STATUS_OK);
    assert(status.used == 0 && status.limit == 100 && status.remaining_ordinary == 90 &&
           status.remaining_risk_reducing == 100 && status.remaining_cancel == 150 &&
           status.has_recovery_at_ns == 1 && status.recovery_at_ns == 1000);

    assert(risk_action_quota_try_consume(quota, 1, batch, 3, &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 1);

    uint8_t flag = 0;
    assert(risk_action_quota_record_fill(quota, 2, 2, u128_from_u64(25), &flag) ==
           RISK_STATUS_OK);
    assert(flag == 1);
    risk_action_quota_report_t report;
    memset(&report, 0, sizeof(report));
    report.struct_size = (uint32_t)sizeof(report);
    report.credit_kind = RISK_QUOTA_CREDIT_TRADED_NOTIONAL;
    report.timestamp_ns = 5;
    report.used = 40;
    report.credit = u128_from_u64(200);
    assert(risk_action_quota_resync(quota, 6, &report, &flag) == RISK_STATUS_OK && flag == 1);
    assert(risk_action_quota_resync(quota, 6, &report, &flag) == RISK_STATUS_OK && flag == 0);
    assert(risk_action_quota_status(quota, &status) == RISK_STATUS_OK);
    assert(status.used == 40 && status.limit == 120);
    report.credit_kind = RISK_QUOTA_CREDIT_LIMIT;
    report.timestamp_ns = 6;
    assert(risk_action_quota_resync(quota, 6, &report, &flag) == RISK_STATUS_OK && flag == 1);
    assert(risk_action_quota_status(quota, &status) == RISK_STATUS_OK);
    assert(status.limit == 200);
    risk_action_quota_destroy(quota);
}

static void test_risk_monitor(void) {
    /* 1. 3-action trip: Active + reject_burst_limit=1 + cancel_increasing_on_loss_trip=true */
    risk_monitor_config_t cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.struct_size = (uint32_t)sizeof(cfg);
    cfg.scope.kind = RISK_SCOPE_GLOBAL;
    cfg.loss_trip_mode = RISK_KILL_SWITCH_REDUCE_ONLY;
    cfg.has_reject_burst_limit = 1;
    cfg.reject_burst_limit = 1;
    cfg.reject_burst_window_ns = 1000000ULL;
    cfg.cancel_increasing_on_loss_trip = 1;

    risk_monitor_t *mon = NULL;
    assert(risk_monitor_create(&cfg, i128_from_i64(100000), 0, &mon) == RISK_STATUS_OK);

    risk_monitor_actions_t actions = init_actions();
    assert(risk_monitor_on_reject(mon, 10, &actions) == RISK_STATUS_OK);
    assert(actions.len == 3);
    assert(actions.actions[0].kind == RISK_ACTION_SET_KILL_SWITCH);
    assert(actions.actions[0].mode == RISK_KILL_SWITCH_HALTED);
    assert(actions.actions[1].kind == RISK_ACTION_CANCEL_ALL_RESTING);
    assert(actions.actions[1].filter == RISK_ACTION_FILTER_ALL);
    assert(actions.actions[2].kind == RISK_ACTION_EMIT_ALERT);
    assert(actions.actions[2].alert_code == RISK_ALERT_REJECT_BURST);
    assert(strcmp(risk_alert_code_str(actions.actions[2].alert_code), "REJECT_BURST") == 0);

    /* 2nd reject emits 0 actions */
    assert(risk_monitor_on_reject(mon, 20, &actions) == RISK_STATUS_OK);
    assert(actions.len == 0);
    risk_monitor_destroy(mon);

    /* 2. 2-action trip without cancel */
    cfg.cancel_increasing_on_loss_trip = 0;
    assert(risk_monitor_create(&cfg, i128_from_i64(100000), 0, &mon) == RISK_STATUS_OK);
    assert(risk_monitor_on_reject(mon, 10, &actions) == RISK_STATUS_OK);
    assert(actions.len == 2);
    assert(actions.actions[0].kind == RISK_ACTION_SET_KILL_SWITCH);
    assert(actions.actions[1].kind == RISK_ACTION_EMIT_ALERT);
    assert(actions.actions[1].alert_code == RISK_ALERT_REJECT_BURST);
    risk_monitor_destroy(mon);

    /* 3. ReduceOnly drawdown -> RiskIncreasingOnly, then Deadman -> Halted */
    memset(&cfg, 0, sizeof(cfg));
    cfg.struct_size = (uint32_t)sizeof(cfg);
    cfg.scope.kind = RISK_SCOPE_ACCOUNT;
    cfg.scope.id = 42;
    cfg.loss_trip_mode = RISK_KILL_SWITCH_REDUCE_ONLY;
    cfg.cancel_increasing_on_loss_trip = 1;
    cfg.has_max_intraday_drawdown_quanta = 1;
    cfg.max_intraday_drawdown_quanta = i128_from_i64(500);
    cfg.has_deadman_timeout_ns = 1;
    cfg.deadman_timeout_ns = 1000;
    cfg.has_reject_burst_limit = 1;
    cfg.reject_burst_limit = 8;
    cfg.reject_burst_window_ns = 5000;
    cfg.prealloc_reject_window_runs = 8;

    assert(risk_monitor_create(&cfg, i128_from_i64(10000), 0, &mon) == RISK_STATUS_OK);
    assert(risk_monitor_on_equity_update(mon, i128_from_i64(9400), &actions) == RISK_STATUS_OK);
    assert(actions.len == 3);
    assert(actions.actions[0].mode == RISK_KILL_SWITCH_REDUCE_ONLY);
    assert(actions.actions[1].filter == RISK_ACTION_FILTER_RISK_INCREASING_ONLY);
    assert(actions.actions[2].alert_code == RISK_ALERT_INTRADAY_DRAWDOWN_BREACH);

    assert(risk_monitor_on_heartbeat(mon, 500) == RISK_STATUS_OK);
    assert(risk_monitor_check_deadman(mon, 1500, &actions) == RISK_STATUS_OK);
    assert(actions.len == 0);
    assert(risk_monitor_check_deadman(mon, 1501, &actions) == RISK_STATUS_OK);
    assert(actions.len == 3);
    assert(actions.actions[0].mode == RISK_KILL_SWITCH_HALTED);
    assert(actions.actions[1].filter == RISK_ACTION_FILTER_ALL);
    assert(actions.actions[2].alert_code == RISK_ALERT_DEADMAN_TIMEOUT);
    risk_monitor_destroy(mon);
}

static void test_rational_tiers(void) {
    risk_rational_tier_t tiers[2];
    memset(tiers, 0, sizeof(tiers));
    assert(risk_rational_tier_from_leverage(u128_from_u64(0), 25, 1, 1, 2, &tiers[0]) ==
           RISK_STATUS_OK);
    assert(risk_rational_tier_from_leverage(u128_from_u64(100000000), 15, 1, 1, 2, &tiers[1]) ==
           RISK_STATUS_OK);
    assert(tiers[1].im_num == 1 && tiers[1].im_den == 15);
    assert(tiers[1].mm_num == 1 && tiers[1].mm_den == 30);
    assert(risk_rational_tier_from_leverage(u128_from_u64(0), 0, 1, 1, 2, &tiers[0]) ==
           RISK_STATUS_INVALID_CONFIG);
    assert(risk_rational_tier_from_leverage(u128_from_u64(0), 25, 1, 1, 2, NULL) ==
           RISK_STATUS_NULL_POINTER);

    risk_admission_gate_config_t cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.struct_size = (uint32_t)sizeof(cfg);
    cfg.fill_subset_semantics = RISK_FILL_SUBSET_WORST_CASE;
    cfg.fee_treatment = RISK_FEE_TREATMENT_RESTING_FEES_INCLUDED;
    cfg.option_buyback_policy = RISK_OPTION_BUYBACK_COLLATERAL_DELTA;
    cfg.strict_cash_default_policy = RISK_STRICT_CASH_ALLOW_PRIVILEGED_ONLY;
    cfg.cash_quantum = u128_from_u64(1);
    cfg.accounts_capacity = 1;
    cfg.lines_capacity = 1;
    cfg.orders_capacity = 1;
    cfg.pending_holds_capacity = 1;

    risk_admission_gate_t *gate = NULL;
    assert(risk_admission_gate_create_rational(&cfg, tiers, 2, &gate, NULL) == RISK_STATUS_OK);
    assert(gate != NULL);
    risk_admission_gate_destroy(gate);

    gate = NULL;
    tiers[1].im_den = 0;
    assert(risk_admission_gate_create_rational(&cfg, tiers, 2, &gate, NULL) ==
           RISK_STATUS_INVALID_CONFIG);
    /* Coprime denominators beyond the bound. */
    tiers[1].im_den = 1000000007;
    tiers[1].im_num = 1000000000;
    tiers[1].mm_num = 1000000000;
    tiers[1].mm_den = 1000000009;
    assert(risk_admission_gate_create_rational(&cfg, tiers, 2, &gate, NULL) ==
           RISK_STATUS_INVALID_CONFIG);
    assert(gate == NULL);
}

/* The margin of a pool with rates 1/15 and 1/30 is the one of the Rust table: 66667 for a notional
 * of 1000000, where basis points would give 66700. */
static void test_rational_collateral_pool(void) {
    risk_admission_gate_config_t cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.struct_size = (uint32_t)sizeof(cfg);
    cfg.fill_subset_semantics = RISK_FILL_SUBSET_WORST_CASE;
    cfg.fee_treatment = RISK_FEE_TREATMENT_RESTING_FEES_INCLUDED;
    cfg.option_buyback_policy = RISK_OPTION_BUYBACK_COLLATERAL_DELTA;
    cfg.strict_cash_default_policy = RISK_STRICT_CASH_ALLOW_PRIVILEGED_ONLY;
    cfg.cash_quantum = u128_from_u64(1);
    cfg.accounts_capacity = 2;
    cfg.lines_capacity = 2;
    cfg.orders_capacity = 2;
    cfg.pending_holds_capacity = 2;
    risk_linear_tier_t tier = {u128_from_u64(0), 1000, 500};
    risk_admission_gate_t *gate = NULL;
    assert(risk_admission_gate_create(&cfg, &tier, 1, &gate, NULL) == RISK_STATUS_OK);

    risk_collateral_pool_t pool;
    memset(&pool, 0, sizeof(pool));
    pool.struct_size = (uint32_t)sizeof(pool);
    pool.pool_id = 7;
    pool.asset_id = 9;
    pool.cash_quantum = u128_from_u64(1);
    risk_rational_tier_t exact = {u128_from_u64(0), 1, 15, 1, 30};
    risk_rational_tier_t invalid = exact;
    invalid.im_den = 0;
    assert(risk_admission_gate_register_pool_rational(NULL, &pool, &exact, 1) ==
           RISK_STATUS_NULL_POINTER);
    assert(risk_admission_gate_register_pool_rational(gate, NULL, &exact, 1) ==
           RISK_STATUS_NULL_POINTER);
    assert(risk_admission_gate_register_pool_rational(gate, &pool, NULL, 1) ==
           RISK_STATUS_NULL_POINTER);
    assert(risk_admission_gate_register_pool_rational(gate, &pool, &invalid, 1) ==
           RISK_STATUS_INVALID_CONFIG);
    assert(risk_admission_gate_register_pool_rational(gate, &pool, &exact, 1) == RISK_STATUS_OK);
    assert(risk_admission_gate_assign_instrument_pool(gate, 1, 7) == RISK_STATUS_OK);

    risk_context_t ctx = make_ctx(7, 1);
    risk_new_order_input_t order = make_perp_order(1, RISK_SIDE_BUY, 1000, 1000, 1000);
    risk_fee_model_config_t fee;
    memset(&fee, 0, sizeof(fee));
    fee.struct_size = (uint32_t)sizeof(fee);
    fee.kind = RISK_FEE_ZERO;
    risk_account_snapshot_t snap;
    memset(&snap, 0, sizeof(snap));
    snap.struct_size = (uint32_t)sizeof(snap);
    snap.pool_id = 7;
    risk_hold_result_t res = init_hold_result();
    snap.cash_quanta = i128_from_i64(66666);
    snap.collateral_quanta = snap.cash_quanta;
    assert(risk_admission_gate_reserve(gate, &ctx, &order, &snap, NULL, 0, &fee, NULL, 1, &res) ==
           RISK_STATUS_OK);
    assert(res.approved == 0 && res.reject_reason == RISK_REJECT_INSUFFICIENT_COLLATERAL);
    snap.cash_quanta = i128_from_i64(66667);
    snap.collateral_quanta = snap.cash_quanta;
    assert(risk_admission_gate_reserve(gate, &ctx, &order, &snap, NULL, 0, &fee, NULL, 2, &res) ==
           RISK_STATUS_OK);
    assert(res.approved == 1);
    assert(risk_admission_gate_rollback(gate, res.hold_token) == RISK_STATUS_OK);

    /* An isolated position of the pool uses the same exact rate */
    risk_verdict_t verdict = init_verdict();
    assert(risk_admission_gate_set_margin_mode(gate, 7, 1, RISK_MARGIN_MODE_ISOLATED, &snap,
                                               &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 1);
    risk_isolated_margin_t row;
    memset(&row, 0, sizeof(row));
    row.instrument_id = 1;
    snap.isolated = &row;
    snap.isolated_len = 1;
    snap.cash_quanta = i128_from_i64(66666);
    snap.collateral_quanta = snap.cash_quanta;
    assert(risk_admission_gate_reserve(gate, &ctx, &order, &snap, NULL, 0, &fee, NULL, 3, &res) ==
           RISK_STATUS_OK);
    assert(res.approved == 0 && res.reject_reason == RISK_REJECT_INSUFFICIENT_COLLATERAL);
    snap.cash_quanta = i128_from_i64(66667);
    snap.collateral_quanta = snap.cash_quanta;
    assert(risk_admission_gate_reserve(gate, &ctx, &order, &snap, NULL, 0, &fee, NULL, 4, &res) ==
           RISK_STATUS_OK);
    assert(res.approved == 1);
    assert(risk_admission_gate_rollback(gate, res.hold_token) == RISK_STATUS_OK);

    row.has_position = 1;
    row.collateral_quanta = i128_from_i64(66666);
    row.position.instrument_id = 1;
    row.position.kind = RISK_INSTRUMENT_LINEAR_FUTURE_OR_PERP;
    row.position.position_lots = 1000;
    row.position.mark_price_ticks = u128_from_u64(1000);
    row.position.index_price_ticks = u128_from_u64(1000);
    row.position.lot_size = u128_from_u64(1);
    row.position.contract_num = u128_from_u64(1);
    row.position.contract_den = u128_from_u64(1);
    row.position.tick_size = u128_from_u64(1);
    risk_bucket_margin_t bucket;
    assert(risk_admission_gate_bucket_margin(gate, 7, RISK_MARGIN_BUCKET_ISOLATED, 1, &snap, &fee,
                                             &verdict, &bucket) == RISK_STATUS_OK);
    assert(verdict.approved == 1);
    assert(i128_eq(bucket.initial_margin_positions_only, i128_from_i64(66667)));
    assert(i128_eq(bucket.maintenance_margin, i128_from_i64(33334)));
    assert(i128_eq(bucket.free_quanta, i128_from_i64(-1)));

    /* The rows of a pool change have no isolated balance: the mode returns to cross first */
    const risk_account_position_t flat = {7, 0};
    assert(risk_admission_gate_change_instrument_pool(gate, 1, 0, &flat, 1) ==
           RISK_STATUS_INVALID_INPUT);
    assert(risk_admission_gate_restore_margin_mode(gate, 7, 1, RISK_MARGIN_MODE_CROSS, &verdict) ==
           RISK_STATUS_OK);
    assert(verdict.approved == 1);
    assert(risk_admission_gate_change_instrument_pool(gate, 1, 0, &flat, 1) == RISK_STATUS_OK);
    risk_admission_gate_destroy(gate);
}

static void test_position_leverage(void) {
    risk_admission_gate_config_t cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.struct_size = (uint32_t)sizeof(cfg);
    cfg.fill_subset_semantics = RISK_FILL_SUBSET_WORST_CASE;
    cfg.fee_treatment = RISK_FEE_TREATMENT_RESTING_FEES_INCLUDED;
    cfg.option_buyback_policy = RISK_OPTION_BUYBACK_COLLATERAL_DELTA;
    cfg.strict_cash_default_policy = RISK_STRICT_CASH_ALLOW_PRIVILEGED_ONLY;
    cfg.cash_quantum = u128_from_u64(1);
    cfg.accounts_capacity = 2;
    cfg.lines_capacity = 2;
    cfg.orders_capacity = 2;
    cfg.pending_holds_capacity = 2;
    risk_linear_tier_t tier = {u128_from_u64(0), 1000, 500}; /* 10x */
    risk_admission_gate_t *gate = NULL;
    assert(risk_admission_gate_create(&cfg, &tier, 1, &gate, NULL) == RISK_STATUS_OK);

    risk_account_snapshot_t snap;
    memset(&snap, 0, sizeof(snap));
    snap.struct_size = (uint32_t)sizeof(snap);
    snap.cash_quanta = i128_from_i64(4000);
    snap.collateral_quanta = i128_from_i64(4000);
    risk_fee_model_config_t fee;
    memset(&fee, 0, sizeof(fee));
    fee.struct_size = (uint32_t)sizeof(fee);
    fee.kind = RISK_FEE_ZERO;

    risk_verdict_t verdict = init_verdict();
    risk_leverage_t lev = {11, 1};
    assert(risk_admission_gate_set_leverage(gate, 7, 1, &lev, &snap, &fee, &verdict) ==
           RISK_STATUS_OK);
    assert(verdict.approved == 0);
    assert(verdict.reject_reason == RISK_REJECT_LEVERAGE_ABOVE_MAXIMUM);
    lev.num = 0;
    assert(risk_admission_gate_set_leverage(gate, 7, 1, &lev, &snap, &fee, &verdict) !=
           RISK_STATUS_OK);
    lev.num = 5;
    lev.den = 2;
    assert(risk_admission_gate_set_leverage(gate, 7, 1, &lev, &snap, &fee, NULL) ==
           RISK_STATUS_NULL_POINTER);
    assert(risk_admission_gate_set_leverage(gate, 7, 1, &lev, &snap, &fee, &verdict) ==
           RISK_STATUS_OK);
    assert(verdict.approved == 1);

    /* 10 lots at 1000 and 2.5x need 4000. */
    risk_context_t ctx = make_ctx(7, 1);
    risk_new_order_input_t order = make_perp_order(1, RISK_SIDE_BUY, 10, 1000, 1000);
    risk_hold_result_t res = init_hold_result();
    assert(risk_admission_gate_reserve(gate, &ctx, &order, &snap, NULL, 0, &fee, NULL, 1, &res) ==
           RISK_STATUS_OK);
    assert(res.approved == 1);
    risk_commit_outcome_t outcome = RISK_COMMIT_COMMITTED;
    assert(risk_admission_gate_commit(gate, res.hold_token, 1, &outcome) == RISK_STATUS_OK);

    lev.num = 2;
    lev.den = 1;
    assert(risk_admission_gate_set_leverage(gate, 7, 1, &lev, &snap, &fee, &verdict) ==
           RISK_STATUS_OK);
    assert(verdict.approved == 0);
    assert(verdict.reject_reason == RISK_REJECT_INSUFFICIENT_COLLATERAL);

    uint8_t has = 0;
    risk_leverage_t got = {0, 0};
    assert(risk_admission_gate_get_leverage(gate, 7, 1, &has, &got) == RISK_STATUS_OK);
    assert(has == 1 && got.num == 5 && got.den == 2);
    assert(risk_admission_gate_get_leverage(gate, 7, 2, &has, &got) == RISK_STATUS_OK);
    assert(has == 0);

    risk_account_leverage_t all[2];
    memset(all, 0, sizeof(all));
    uintptr_t len = 0;
    assert(risk_admission_gate_restore_leverage(gate, 7, 2, &lev) == RISK_STATUS_OK);
    assert(risk_admission_gate_leverages(gate, NULL, 0, &len) == RISK_STATUS_OK && len == 2);
    assert(risk_admission_gate_leverages(gate, all, 1, &len) == RISK_STATUS_OK && len == 2);
    assert(all[0].account_id == 7 && all[0].instrument_id == 1 && all[1].account_id == 0);
    assert(risk_admission_gate_leverages(gate, all, 2, &len) == RISK_STATUS_OK && len == 2);
    assert(all[1].instrument_id == 2 && all[1].leverage.num == 2);

    /* NULL returns to the tier table. */
    assert(risk_admission_gate_set_leverage(gate, 7, 1, NULL, &snap, &fee, &verdict) ==
           RISK_STATUS_OK);
    assert(verdict.approved == 1);
    assert(risk_admission_gate_get_leverage(gate, 7, 1, &has, &got) == RISK_STATUS_OK && has == 0);
    risk_admission_gate_destroy(gate);
}

static void test_risk_monitor_session(void) {
    risk_monitor_config_t cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.struct_size = (uint32_t)sizeof(cfg);
    cfg.scope.kind = RISK_SCOPE_GLOBAL;
    cfg.loss_trip_mode = RISK_KILL_SWITCH_REDUCE_ONLY;
    cfg.has_max_intraday_drawdown_quanta = 1;
    cfg.max_intraday_drawdown_quanta = i128_from_i64(500);
    risk_monitor_t *mon = NULL;
    assert(risk_monitor_create(&cfg, i128_from_i64(10000), 0, &mon) == RISK_STATUS_OK);

    /* A withdrawal is not a loss, a real loss trips. */
    risk_monitor_actions_t actions = init_actions();
    assert(risk_monitor_apply_cash_flow(mon, i128_from_i64(-4000)) == RISK_STATUS_OK);
    assert(risk_monitor_on_equity_update(mon, i128_from_i64(6000), &actions) == RISK_STATUS_OK);
    assert(actions.len == 0);
    assert(risk_monitor_on_equity_update(mon, i128_from_i64(5499), &actions) == RISK_STATUS_OK);
    assert(actions.len == 2);

    /* A new session keeps the mode; a rejected rearm must not lose the action. */
    risk_kill_switch_mode_t mode = RISK_KILL_SWITCH_ACTIVE;
    assert(risk_monitor_start_session(mon, i128_from_i64(5499)) == RISK_STATUS_OK);
    assert(risk_monitor_rearm(mon, NULL) == RISK_STATUS_NULL_POINTER);
    actions.struct_size = 4;
    assert(risk_monitor_rearm(mon, &actions) == RISK_STATUS_INVALID_STRUCT_SIZE);
    assert(risk_monitor_current_mode(mon, &mode) == RISK_STATUS_OK);
    assert(mode == RISK_KILL_SWITCH_REDUCE_ONLY);

    actions = init_actions();
    assert(risk_monitor_rearm(mon, &actions) == RISK_STATUS_OK);
    assert(actions.len == 1);
    assert(actions.actions[0].kind == RISK_ACTION_SET_KILL_SWITCH);
    assert(actions.actions[0].mode == RISK_KILL_SWITCH_ACTIVE);
    assert(risk_monitor_rearm(mon, &actions) == RISK_STATUS_OK);
    assert(actions.len == 0);
    assert(risk_monitor_on_equity_update(mon, i128_from_i64(5499), &actions) == RISK_STATUS_OK);
    assert(actions.len == 0);

    assert(risk_monitor_start_session(NULL, i128_from_i64(0)) == RISK_STATUS_NULL_POINTER);
    assert(risk_monitor_rearm(NULL, &actions) == RISK_STATUS_NULL_POINTER);
    assert(risk_monitor_apply_cash_flow(NULL, i128_from_i64(0)) == RISK_STATUS_NULL_POINTER);
    risk_monitor_destroy(mon);
}

static void test_admission_gate_lifecycle_and_replay(void) {
    risk_linear_tier_t bad_tiers[2] = {
        {u128_from_u64(0), 1000, 500},
        {u128_from_u64(1000), 800, 400}, /* non-convex: im_bps decreased */
    };
    risk_admission_gate_config_t cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.struct_size = (uint32_t)sizeof(cfg);
    cfg.fill_subset_semantics = RISK_FILL_SUBSET_WORST_CASE;
    cfg.fee_treatment = RISK_FEE_TREATMENT_RESTING_FEES_INCLUDED;
    cfg.option_buyback_policy = RISK_OPTION_BUYBACK_COLLATERAL_DELTA;
    cfg.strict_cash_default_policy = RISK_STRICT_CASH_ALLOW_PRIVILEGED_ONLY;
    cfg.enable_privileged_cap = 1;
    cfg.has_logical_gate_id = 1;
    cfg.logical_gate_id = 42;
    cfg.cash_quantum = u128_from_u64(1);
    cfg.accounts_capacity = 16;
    cfg.lines_capacity = 16;
    cfg.orders_capacity = 16;
    cfg.pending_holds_capacity = 1; /* Exact capacity 1 */

    risk_admission_gate_t *gate_a = NULL;
    risk_privileged_cap_t *cap_a = NULL;
    assert(risk_admission_gate_create(&cfg, bad_tiers, 2, &gate_a, &cap_a) ==
           RISK_STATUS_INVALID_CONFIG);
    assert(gate_a == NULL && cap_a == NULL);

    risk_linear_tier_t tier = {u128_from_u64(0), 1000, 500};
    assert(risk_admission_gate_create(&cfg, &tier, 1, &gate_a, &cap_a) == RISK_STATUS_OK);
    assert(gate_a != NULL && cap_a != NULL);

    /* Create gate_b with different gate_id & logical_gate_id */
    cfg.logical_gate_id = 99;
    risk_admission_gate_t *gate_b = NULL;
    risk_privileged_cap_t *cap_b = NULL;
    assert(risk_admission_gate_create(&cfg, &tier, 1, &gate_b, &cap_b) == RISK_STATUS_OK);

    risk_context_t ctx = make_ctx(7, 1);
    assert(risk_admission_gate_pre_register(gate_a, &ctx) == RISK_STATUS_OK);

    risk_account_snapshot_t snap;
    memset(&snap, 0, sizeof(snap));
    snap.struct_size = (uint32_t)sizeof(snap);
    snap.cash_quanta = i128_from_i64(50000);
    snap.collateral_quanta = i128_from_i64(50000);

    risk_fee_model_config_t fee_zero;
    memset(&fee_zero, 0, sizeof(fee_zero));
    fee_zero.struct_size = (uint32_t)sizeof(fee_zero);
    fee_zero.kind = RISK_FEE_ZERO;

    risk_fee_model_config_t fee_prop;
    memset(&fee_prop, 0, sizeof(fee_prop));
    fee_prop.struct_size = (uint32_t)sizeof(fee_prop);
    fee_prop.kind = RISK_FEE_PROPORTIONAL;
    fee_prop.rate_bps = 10;
    fee_prop.lot_size = u128_from_u64(1);
    fee_prop.contract_num = u128_from_u64(1);
    fee_prop.contract_den = u128_from_u64(1);
    fee_prop.cash_quantum = u128_from_u64(1);

    risk_new_order_input_t order = make_perp_order(1, RISK_SIDE_BUY, 10, 1000, 1000);
    risk_hold_result_t res_a = init_hold_result();

    /* 1. Capacity-1 replay rollback test */
    assert(risk_admission_gate_reserve(gate_a, &ctx, &order, &snap, NULL, 0, &fee_prop, NULL,
                                       100, &res_a) == RISK_STATUS_OK);
    assert(res_a.approved == 1);
    size_t active_holds = 99;
    assert(risk_admission_gate_active_holds(gate_a, &active_holds) == RISK_STATUS_OK &&
           active_holds == 1);
    risk_i128_t res_cash = i128_from_i64(0);
    risk_u128_t res_base = u128_from_u64(0);
    assert(risk_admission_gate_account_reserved(gate_a, 7, &res_cash, &res_base) == RISK_STATUS_OK);
    assert(!i128_eq(res_cash, i128_from_i64(0))); /* fee_prop reserves fee cash */

    /* Table is full -> HOLD_TABLE_FULL with zero side effects */
    risk_hold_result_t res_full = init_hold_result();
    assert(risk_admission_gate_reserve(gate_a, &ctx, &order, &snap, NULL, 0, &fee_prop, NULL,
                                       101, &res_full) == RISK_STATUS_HOLD_TABLE_FULL);

    /* Cross-gate token & cap rejection */
    risk_commit_outcome_t outcome = RISK_COMMIT_COMMITTED;
    assert(risk_admission_gate_commit(gate_b, res_a.hold_token, 1, &outcome) ==
           RISK_STATUS_HOLD_EXPIRED_OR_INVALID);
    assert(risk_admission_gate_rollback(gate_b, res_a.hold_token) ==
           RISK_STATUS_HOLD_EXPIRED_OR_INVALID);
    assert(risk_admission_gate_evaluate_privileged(gate_b, cap_a,
                                                   RISK_PRIVILEGED_LIQUIDATION_CLOSEOUT, &ctx,
                                                   &order, &snap, &fee_zero,
                                                   &res_full) == RISK_STATUS_PRIVILEGED_CAP_INVALID);

    /* Wrong logical_gate_id replay fails */
    risk_replay_token_t wrong_replay = res_a.replay_token;
    wrong_replay.logical_gate_id = 999;
    assert(risk_admission_gate_rollback_replay_token(gate_a, wrong_replay) ==
           RISK_STATUS_HOLD_EXPIRED_OR_INVALID);
    risk_hold_token_t rebound = {0, 0};
    assert(risk_admission_gate_rebind_replay_token(gate_a, wrong_replay, &rebound) ==
           RISK_STATUS_HOLD_EXPIRED_OR_INVALID);

    /* Rollback A via replay token, then reserve B immediately */
    assert(risk_admission_gate_rollback_replay_token(gate_a, res_a.replay_token) == RISK_STATUS_OK);
    assert(risk_admission_gate_active_holds(gate_a, &active_holds) == RISK_STATUS_OK &&
           active_holds == 0);

    risk_hold_result_t res_b = init_hold_result();
    assert(risk_admission_gate_reserve(gate_a, &ctx, &order, &snap, NULL, 0, &fee_zero, NULL,
                                       102, &res_b) == RISK_STATUS_OK);
    assert(res_b.approved == 1);
    assert(risk_admission_gate_active_holds(gate_a, &active_holds) == RISK_STATUS_OK &&
           active_holds == 1);

    /* Late commit/rollback/replay of A must fail and leave B intact! */
    assert(risk_admission_gate_commit(gate_a, res_a.hold_token, 500, &outcome) ==
           RISK_STATUS_HOLD_EXPIRED_OR_INVALID);
    assert(risk_admission_gate_rollback(gate_a, res_a.hold_token) ==
           RISK_STATUS_HOLD_EXPIRED_OR_INVALID);
    assert(risk_admission_gate_rollback_replay_token(gate_a, res_a.replay_token) ==
           RISK_STATUS_HOLD_EXPIRED_OR_INVALID);
    assert(risk_admission_gate_active_holds(gate_a, &active_holds) == RISK_STATUS_OK &&
           active_holds == 1);

    /* Commit B under order_id = 1001, verify scope_open_orders & on_fill */
    assert(risk_admission_gate_commit(gate_a, res_b.hold_token, 1001, &outcome) == RISK_STATUS_OK);
    assert(outcome == RISK_COMMIT_COMMITTED);
    assert(risk_admission_gate_active_holds(gate_a, &active_holds) == RISK_STATUS_OK &&
           active_holds == 0);
    uint32_t open_orders = 0;
    assert(risk_admission_gate_scope_open_orders(gate_a, (risk_scope_key_t){RISK_SCOPE_ACCOUNT, 0, 7},
                                                 &open_orders) == RISK_STATUS_OK &&
           open_orders == 1);
    assert(risk_admission_gate_on_fill(gate_a, 1001, 2, i128_from_i64(-2000), i128_from_i64(0)) ==
           RISK_STATUS_OK);

    /* 2. Duplicate order_id -> ROLLED_BACK_DUPLICATE_ORDER_ID */
    risk_hold_result_t res_dup = init_hold_result();
    assert(risk_admission_gate_reserve(gate_a, &ctx, &order, &snap, NULL, 0, &fee_zero, NULL,
                                       103, &res_dup) == RISK_STATUS_OK);
    assert(res_dup.approved == 1);
    assert(risk_admission_gate_commit(gate_a, res_dup.hold_token, 1001, &outcome) == RISK_STATUS_OK);
    assert(outcome == RISK_COMMIT_ROLLED_BACK_DUPLICATE_ORDER_ID);

    /* 3. Resize -> HOLD_TABLE_FULL check + resize -> cancel -> late commit */
    risk_order_shape_t old_shape = {(uint32_t)sizeof(old_shape), RISK_SIDE_BUY, 8,
                                    u128_from_u64(1000), 0, 0, {0}};
    risk_order_shape_t new_shape = {(uint32_t)sizeof(new_shape), RISK_SIDE_BUY, 15,
                                    u128_from_u64(1000), 0, 0, {0}};

    /* Fill capacity-1 table first, then verify resize returns HOLD_TABLE_FULL without touching 1001 */
    risk_hold_result_t res_fill = init_hold_result();
    assert(risk_admission_gate_reserve(gate_a, &ctx, &order, &snap, NULL, 0, &fee_zero, NULL,
                                       104, &res_fill) == RISK_STATUS_OK);
    risk_hold_result_t res_resize = init_hold_result();
    assert(risk_admission_gate_resize(gate_a, &ctx, 1001, &old_shape, &new_shape, &snap, NULL, 0,
                                      &fee_zero, NULL, 105,
                                      &res_resize) == RISK_STATUS_HOLD_TABLE_FULL);
    assert(risk_admission_gate_rollback(gate_a, res_fill.hold_token) == RISK_STATUS_OK);

    /* Now resize order 1001, then release order 1001, then late commit -> RESIZE_TARGET_MISSING */
    assert(risk_admission_gate_resize(gate_a, &ctx, 1001, &old_shape, &new_shape, &snap, NULL, 0,
                                      &fee_zero, NULL, 106, &res_resize) == RISK_STATUS_OK);
    assert(res_resize.approved == 1 && res_resize.is_resize == 1);
    assert(risk_admission_gate_mark_pending_cancel(gate_a, 1001) == RISK_STATUS_OK);
    assert(risk_admission_gate_release(gate_a, 1001) == RISK_STATUS_OK);
    assert(risk_admission_gate_account_reserved(gate_a, 7, &res_cash, &res_base) == RISK_STATUS_OK);
    assert(risk_admission_gate_commit(gate_a, res_resize.hold_token, 1001, &outcome) ==
           RISK_STATUS_OK);
    assert(outcome == RISK_COMMIT_ROLLED_BACK_RESIZE_TARGET_MISSING);
    assert(risk_admission_gate_account_reserved(gate_a, 7, &res_cash, &res_base) == RISK_STATUS_OK);
    assert(i128_eq(res_cash, i128_from_i64(0)));

    /* Also exercise UnderlyingCappedFeeModel and positions[] snapshot */
    risk_fee_model_config_t fee_opt;
    memset(&fee_opt, 0, sizeof(fee_opt));
    fee_opt.struct_size = (uint32_t)sizeof(fee_opt);
    fee_opt.kind = RISK_FEE_UNDERLYING_CAPPED;
    fee_opt.rate_bps = 3;
    fee_opt.cap_bps = 1250;
    fee_opt.lot_size = u128_from_u64(1);
    fee_opt.contract_num = u128_from_u64(1);
    fee_opt.contract_den = u128_from_u64(1);
    fee_opt.cash_quantum = u128_from_u64(1);
    risk_position_entry_t pos_entry;
    memset(&pos_entry, 0, sizeof(pos_entry));
    pos_entry.instrument_id = 1;
    pos_entry.kind = RISK_INSTRUMENT_OPTION;
    pos_entry.position_lots = 0;
    pos_entry.mark_price_ticks = u128_from_u64(100);
    pos_entry.index_price_ticks = u128_from_u64(10000);
    pos_entry.lot_size = u128_from_u64(1);
    pos_entry.contract_num = u128_from_u64(1);
    pos_entry.contract_den = u128_from_u64(1);
    pos_entry.tick_size = u128_from_u64(1);
    risk_account_snapshot_t snap_opt = snap;
    snap_opt.positions = &pos_entry;
    snap_opt.positions_len = 1;
    risk_new_order_input_t opt_ord = make_perp_order(1, RISK_SIDE_BUY, 5, 100, 100);
    opt_ord.kind = RISK_INSTRUMENT_OPTION;
    opt_ord.index_price_ticks = u128_from_u64(10000);
    risk_hold_result_t res_opt = init_hold_result();
    assert(risk_admission_gate_reserve(gate_a, &ctx, &opt_ord, &snap_opt, NULL, 0, &fee_opt, NULL,
                                       107, &res_opt) == RISK_STATUS_OK);
    assert(res_opt.approved == 1);
    assert(risk_admission_gate_rollback(gate_a, res_opt.hold_token) == RISK_STATUS_OK);

    /* Open interest limit: argument validation and the reject codes */
    risk_open_interest_config_t oi_cfg;
    memset(&oi_cfg, 0, sizeof(oi_cfg));
    uint8_t accepted = 9;
    assert(risk_admission_gate_update_open_interest(gate_a, 1, u128_from_u64(0), u128_from_u64(1), 1,
                                                    &accepted) == RISK_STATUS_INVALID_INPUT);
    assert(accepted == 9);
    assert(risk_admission_gate_set_open_interest_limit(gate_a, 1, &oi_cfg) ==
           RISK_STATUS_INVALID_STRUCT_SIZE);
    oi_cfg.struct_size = (uint32_t)sizeof(oi_cfg);
    oi_cfg.source = 2;
    assert(risk_admission_gate_set_open_interest_limit(gate_a, 1, &oi_cfg) ==
           RISK_STATUS_INVALID_ENUM);
    oi_cfg.source = RISK_OPEN_INTEREST_SOURCE_CONSERVATIVE_ESTIMATE;
    oi_cfg.max_data_age_ns = 10;
    assert(risk_admission_gate_set_open_interest_limit(gate_a, 1, &oi_cfg) == RISK_STATUS_OK);
    assert(risk_admission_gate_update_open_interest(gate_a, 1, u128_from_u64(1), u128_from_u64(10),
                                                    100, NULL) == RISK_STATUS_NULL_POINTER);
    assert(risk_admission_gate_update_open_interest(gate_a, 1, u128_from_u64(1), u128_from_u64(10),
                                                    100, &accepted) == RISK_STATUS_OK);
    assert(accepted == 1);
    assert(risk_admission_gate_open_interest_usage(gate_a, 1, 0, 0, NULL) ==
           RISK_STATUS_NULL_POINTER);
    static const struct {
        uint64_t now_ns;
        uint32_t reason;
    } oi_cases[] = {
        {100, 54}, /* 1 open + 10 new > 10 */
        {111, 55}, /* older than 10 ns */
        {99, 56},  /* from the future */
    };
    for (size_t i = 0; i < sizeof(oi_cases) / sizeof(oi_cases[0]); i++) {
        risk_hold_result_t res_oi = init_hold_result();
        assert(risk_admission_gate_reserve(gate_a, &ctx, &order, &snap, NULL, 0, &fee_zero, NULL,
                                           oi_cases[i].now_ns, &res_oi) == RISK_STATUS_OK);
        assert(res_oi.approved == 0 && res_oi.reject_reason == oi_cases[i].reason);
        assert(strcmp(risk_reject_reason_str(res_oi.reject_reason), "UNKNOWN") != 0);
    }
    assert(risk_admission_gate_set_open_interest_limit(gate_a, 1, NULL) == RISK_STATUS_OK);

    /* 4. Reconciliation mismatch + OrderNotFound typed error details */
    assert(risk_admission_gate_mark_pending_cancel(gate_a, 999999) == RISK_STATUS_ORDER_NOT_FOUND);
    risk_error_detail_t detail;
    memset(&detail, 0, sizeof(detail));
    detail.struct_size = (uint32_t)sizeof(detail);
    assert(risk_last_error_detail(&detail) == RISK_STATUS_OK);
    assert(detail.status == RISK_STATUS_ORDER_NOT_FOUND);
    assert(detail.has_order_not_found == 1);
    assert(detail.order_not_found_id == 999999);

    risk_scope_order_count_t recon[1] = {
        {{RISK_SCOPE_ACCOUNT, 0, 7}, 3, 0},
    };
    assert(risk_admission_gate_reconcile_scope_orders(gate_a, recon, 1) ==
           RISK_STATUS_RECONCILIATION_MISMATCH);
    assert(risk_last_error_detail(&detail) == RISK_STATUS_OK);
    assert(detail.status == RISK_STATUS_RECONCILIATION_MISMATCH);
    assert(detail.has_reconciliation_mismatch == 1);
    assert(detail.reconciliation_scope_kind == RISK_SCOPE_ACCOUNT);
    assert(detail.reconciliation_scope_id == 7);
    assert(detail.reconciliation_ledger == 0);
    assert(detail.reconciliation_host == 3);

    /* 5. Privileged closeout + destroy with active hold */
    risk_hold_result_t res_priv = init_hold_result();
    assert(risk_admission_gate_evaluate_privileged(gate_a, cap_a,
                                                   RISK_PRIVILEGED_LIQUIDATION_CLOSEOUT, &ctx,
                                                   &order, &snap, &fee_zero,
                                                   &res_priv) == RISK_STATUS_OK);
    assert(res_priv.approved == 1);

    /* Destroy gate_a while res_priv hold is still active (must roll back cleanly) */
    risk_admission_gate_destroy(gate_a);
    risk_privileged_cap_destroy(cap_a);
    risk_admission_gate_destroy(gate_b);
    risk_privileged_cap_destroy(cap_b);

    /* 6. Unbound gate raw replay route + rebind_replay_token */
    cfg.has_logical_gate_id = 0;
    cfg.logical_gate_id = 0;
    cfg.enable_privileged_cap = 0;
    risk_admission_gate_t *unbound = NULL;
    assert(risk_admission_gate_create(&cfg, &tier, 1, &unbound, NULL) == RISK_STATUS_OK);
    assert(risk_admission_gate_reserve(unbound, &ctx, &order, &snap, NULL, 0, &fee_zero, NULL,
                                       200, &res_a) == RISK_STATUS_OK);
    assert(risk_admission_gate_rollback_replayed_token(unbound, res_a.hold_token.raw_token) ==
           RISK_STATUS_OK);
    assert(risk_admission_gate_reserve(unbound, &ctx, &order, &snap, NULL, 0, &fee_zero, NULL,
                                       201, &res_b) == RISK_STATUS_OK);
    assert(risk_admission_gate_rollback_replayed_token(unbound, res_a.hold_token.raw_token) ==
           RISK_STATUS_HOLD_EXPIRED_OR_INVALID);
    assert(risk_admission_gate_rebind_replay_token(unbound, res_b.replay_token, &rebound) ==
           RISK_STATUS_OK);
    assert(risk_admission_gate_rollback(unbound, rebound) == RISK_STATUS_OK);
    risk_admission_gate_destroy(unbound);

    /* 7. Codex P1 regression checks on AdmissionGate (gross, position, net, duplicates) */
    cfg.pending_holds_capacity = 4;
    risk_admission_gate_t *ag_scope = NULL;
    assert(risk_admission_gate_create(&cfg, &tier, 1, &ag_scope, NULL) == RISK_STATUS_OK);
    risk_context_t ag_ctx = make_ctx(1, 1);
    assert(risk_admission_gate_pre_register(ag_scope, &ag_ctx) == RISK_STATUS_OK);
    risk_scope_key_t ag_acct = {RISK_SCOPE_ACCOUNT, 0, 1};
    risk_scope_limits_t ag_lim;
    memset(&ag_lim, 0, sizeof(ag_lim));
    ag_lim.struct_size = (uint32_t)sizeof(ag_lim);
    ag_lim.kill_switch = RISK_KILL_SWITCH_ACTIVE;
    ag_lim.aggregates.has_max_gross_notional = 1;
    ag_lim.aggregates.max_gross_notional = u128_from_u64(50000);
    ag_lim.aggregates.has_max_position_abs = 1;
    ag_lim.aggregates.max_position_abs = i128_from_i64(40);
    ag_lim.aggregates.has_max_net_notional = 1;
    ag_lim.aggregates.max_net_notional = u128_from_u64(50000);
    assert(risk_admission_gate_set_scope_limits(ag_scope, ag_acct, &ag_lim) == RISK_STATUS_OK);

    risk_new_order_input_t ag_order = make_perp_order(1, RISK_SIDE_BUY, 25, 1020, 1000);
    risk_account_snapshot_t ag_snap = snap;
    ag_snap.cash_quanta = i128_from_i64(100000);
    ag_snap.collateral_quanta = i128_from_i64(100000);

    risk_scope_exposure_t ag_exp;
    memset(&ag_exp, 0, sizeof(ag_exp));
    ag_exp.scope = ag_acct;
    ag_exp.gross_notional = i128_from_i64(49000);
    risk_hold_result_t ag_res = init_hold_result();
    assert(risk_admission_gate_reserve(ag_scope, &ag_ctx, &ag_order, &ag_snap, &ag_exp, 1,
                                       &fee_zero, NULL, 100, &ag_res) == RISK_STATUS_OK);
    assert(ag_res.approved == 0 && ag_res.reject_reason == RISK_REJECT_GROSS_NOTIONAL_EXCEEDED);

    /* Missing exposure (NULL, 0) fails closed */
    assert(risk_admission_gate_reserve(ag_scope, &ag_ctx, &ag_order, &ag_snap, NULL, 0, &fee_zero,
                                       NULL, 101, &ag_res) == RISK_STATUS_OK);
    assert(ag_res.approved == 0 && ag_res.reject_reason == RISK_REJECT_INVALID_STATE);

    /* Wrong scope key fails closed */
    risk_scope_exposure_t ag_wrong = ag_exp;
    ag_wrong.scope.id = 999;
    ag_wrong.gross_notional = i128_from_i64(0);
    assert(risk_admission_gate_reserve(ag_scope, &ag_ctx, &ag_order, &ag_snap, &ag_wrong, 1,
                                       &fee_zero, NULL, 102, &ag_res) == RISK_STATUS_OK);
    assert(ag_res.approved == 0 && ag_res.reject_reason == RISK_REJECT_INVALID_STATE);

    /* Duplicate scope keys rejected with INVALID_INPUT */
    ag_exp.gross_notional = i128_from_i64(0);
    risk_scope_exposure_t ag_dups[2] = {ag_exp, ag_exp};
    assert(risk_admission_gate_reserve(ag_scope, &ag_ctx, &ag_order, &ag_snap, ag_dups, 2,
                                       &fee_zero, NULL, 103, &ag_res) == RISK_STATUS_INVALID_INPUT);

    /* Explicit zero exposure approves and commits, then resize also fails closed on (NULL, 0) */
    assert(risk_admission_gate_reserve(ag_scope, &ag_ctx, &ag_order, &ag_snap, &ag_exp, 1,
                                       &fee_zero, NULL, 104, &ag_res) == RISK_STATUS_OK);
    assert(ag_res.approved == 1);
    assert(risk_admission_gate_commit(ag_scope, ag_res.hold_token, 7001, &outcome) ==
           RISK_STATUS_OK);
    assert(outcome == RISK_COMMIT_COMMITTED);

    risk_order_shape_t rs_old = {(uint32_t)sizeof(rs_old), RISK_SIDE_BUY, 25,
                                 u128_from_u64(1020), 0, 0, {0}};
    risk_order_shape_t rs_new = {(uint32_t)sizeof(rs_new), RISK_SIDE_BUY, 30,
                                 u128_from_u64(1020), 0, 0, {0}};
    assert(risk_admission_gate_resize(ag_scope, &ag_ctx, 7001, &rs_old, &rs_new, &ag_snap, NULL, 0,
                                      &fee_zero, NULL, 105, &ag_res) == RISK_STATUS_OK);
    assert(ag_res.approved == 0 && ag_res.reject_reason == RISK_REJECT_INVALID_STATE);
    assert(risk_admission_gate_resize(ag_scope, &ag_ctx, 7001, &rs_old, &rs_new, &ag_snap, ag_dups,
                                      2, &fee_zero, NULL, 106,
                                      &ag_res) == RISK_STATUS_INVALID_INPUT);
    risk_admission_gate_destroy(ag_scope);
}

static void test_dense_scenario_cache_and_tls_clear(void) {
    /* Invalid DenseScenarioConfig (non-ascending grid) */
    int32_t bad_grid[3] = {100, 0, -100};
    risk_dense_scenario_config_t cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.struct_size = (uint32_t)sizeof(cfg);
    cfg.cash_dp = 2;
    cfg.product_scale_k = 4;
    cfg.short_option_floor_bps = 500;
    cfg.linear_floor_bps = 200;
    cfg.fee_treatment = RISK_FEE_TREATMENT_ADR0014;
    cfg.num_scenarios = 3;
    cfg.grid_moves_bps = bad_grid;
    cfg.grid_moves_len = 3;

    risk_dense_scenario_cache_t *cache = NULL;
    assert(risk_dense_scenario_cache_create(&cfg, &cache) == RISK_STATUS_INVALID_CONFIG);
    assert(cache == NULL);

    risk_error_detail_t d1;
    memset(&d1, 0, sizeof(d1));
    d1.struct_size = (uint32_t)sizeof(d1);
    assert(risk_last_error_detail(&d1) == RISK_STATUS_OK);
    assert(d1.status == RISK_STATUS_INVALID_CONFIG);
    assert(d1.has_order_not_found == 0 && d1.has_reconciliation_mismatch == 0);

    /* Consecutive INVALID_CONFIG with different cause reports distinct message */
    risk_admission_gate_config_t bad_gcfg;
    memset(&bad_gcfg, 0, sizeof(bad_gcfg));
    bad_gcfg.struct_size = (uint32_t)sizeof(bad_gcfg);
    bad_gcfg.cash_quantum = u128_from_u64(1);
    bad_gcfg.accounts_capacity = SIZE_MAX;
    risk_admission_gate_t *dummy_gate = NULL;
    risk_linear_tier_t tier = {u128_from_u64(0), 1000, 500};
    assert(risk_admission_gate_create(&bad_gcfg, &tier, 1, &dummy_gate, NULL) ==
           RISK_STATUS_INVALID_CONFIG);
    risk_error_detail_t d2;
    memset(&d2, 0, sizeof(d2));
    d2.struct_size = (uint32_t)sizeof(d2);
    assert(risk_last_error_detail(&d2) == RISK_STATUS_OK);
    assert(d2.status == RISK_STATUS_INVALID_CONFIG);
    assert(strcmp(d1.message, d2.message) != 0);

    /* Valid DenseScenarioCache lifecycle */
    int32_t grid[3] = {-1000, 0, 1000};
    cfg.grid_moves_bps = grid;
    assert(risk_dense_scenario_cache_create(&cfg, &cache) == RISK_STATUS_OK);
    assert(cache != NULL);

    size_t num_s = 0;
    assert(risk_dense_scenario_cache_num_scenarios(cache, &num_s) == RISK_STATUS_OK && num_s == 3);

    risk_i128_t leg1[3] = {i128_from_i64(-5000), i128_from_i64(0), i128_from_i64(5000)};
    assert(risk_dense_scenario_cache_apply_leg_delta(cache, NULL, 0, leg1, 3) == RISK_STATUS_OK);

    risk_i128_t cur_b = i128_from_i64(0);
    assert(risk_dense_scenario_cache_current_b(cache, &cur_b) == RISK_STATUS_OK);
    assert(i128_eq(cur_b, i128_from_i64(5000)));

    risk_i128_t cand_losses[3] = {i128_from_i64(1000), i128_from_i64(500), i128_from_i64(200)};
    risk_i128_t cand_b = i128_from_i64(0);
    assert(risk_dense_scenario_cache_evaluate_candidate_delta(
               cache, cand_losses, 3, i128_from_i64(500), i128_from_i64(100), i128_from_i64(50),
               &cand_b) == RISK_STATUS_OK);
    assert(i128_eq(cand_b, i128_from_i64(5350)));

    assert(risk_dense_scenario_cache_apply_order_delta(
               cache, NULL, 0, i128_from_i64(0), cand_losses, 3, i128_from_i64(500)) ==
           RISK_STATUS_OK);
    assert(risk_dense_scenario_cache_set_floors(cache, i128_from_i64(100), i128_from_i64(50)) ==
           RISK_STATUS_OK);
    assert(risk_dense_scenario_cache_add_floor_deltas(cache, i128_from_i64(25), i128_from_i64(25)) ==
           RISK_STATUS_OK);
    assert(risk_dense_scenario_cache_current_b(cache, &cur_b) == RISK_STATUS_OK);
    assert(i128_eq(cur_b, i128_from_i64(5400)));

    /* evaluate_portfolio_b + error atomicity on stride mismatch */
    risk_i128_t bad_legs[2] = {i128_from_i64(1), i128_from_i64(2)};
    risk_i128_t batch_b = i128_from_i64(0);
    assert(risk_dense_scenario_cache_evaluate_portfolio_b(
               cache, bad_legs, 2, NULL, 0, NULL, 0, i128_from_i64(0), i128_from_i64(0),
               &batch_b) == RISK_STATUS_INVALID_INPUT);
    assert(risk_dense_scenario_cache_current_b(cache, &cur_b) == RISK_STATUS_OK);
    assert(i128_eq(cur_b, i128_from_i64(5400))); /* unchanged */

    risk_i128_t batch_legs[3] = {i128_from_i64(100), i128_from_i64(200), i128_from_i64(300)};
    risk_i128_t batch_ords[3] = {i128_from_i64(10), i128_from_i64(20), i128_from_i64(30)};
    risk_i128_t batch_dadm[1] = {i128_from_i64(400)};
    assert(risk_dense_scenario_cache_evaluate_portfolio_b(
               cache, batch_legs, 3, batch_ords, 3, batch_dadm, 1, i128_from_i64(50),
               i128_from_i64(25), &batch_b) == RISK_STATUS_OK);
    assert(i128_eq(batch_b, i128_from_i64(475)));

    uint8_t reducing = 0;
    assert(risk_dense_scenario_check_xm3_13b_reducing(i128_from_i64(50), i128_from_i64(500),
                                                      i128_from_i64(450), &reducing) ==
           RISK_STATUS_OK);
    assert(reducing == 1);
    assert(risk_dense_scenario_check_xm3_13b_reducing(i128_from_i64(51), i128_from_i64(500),
                                                      i128_from_i64(450), &reducing) ==
           RISK_STATUS_OK);
    assert(reducing == 0);

    assert(risk_dense_scenario_cache_reset(cache) == RISK_STATUS_OK);
    assert(risk_dense_scenario_cache_current_b(cache, &cur_b) == RISK_STATUS_OK);
    assert(i128_eq(cur_b, i128_from_i64(0)));

    risk_dense_scenario_cache_destroy(cache);
}

static void test_open_order_limit(void) {
    uint32_t limit = 0;
    assert(risk_open_order_limit_at(1, u128_from_u64(100), 3, u128_from_u64(199), &limit) ==
           RISK_STATUS_OK);
    assert(limit == 2);
    assert(risk_open_order_limit_at(1, u128_from_u64(0), 3, u128_from_u64(0), &limit) ==
           RISK_STATUS_INVALID_CONFIG);
    assert(risk_open_order_limit_at(1, u128_from_u64(1), 3, u128_from_u64(0), NULL) ==
           RISK_STATUS_NULL_POINTER);
    assert(strcmp(risk_reject_reason_str(36), "OPEN_ORDER_LIMIT_EXCEEDED") == 0);
    assert(strcmp(risk_reject_reason_str(37), "PROTECTIVE_ORDER_LIMIT_EXCEEDED") == 0);

    risk_admission_gate_config_t cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.struct_size = (uint32_t)sizeof(cfg);
    cfg.cash_quantum = u128_from_u64(1);
    cfg.accounts_capacity = 4;
    cfg.lines_capacity = 4;
    cfg.orders_capacity = 4;
    cfg.pending_holds_capacity = 4;
    risk_linear_tier_t tier = {u128_from_u64(0), 1000, 500};
    risk_admission_gate_t *gate = NULL;
    assert(risk_admission_gate_create(&cfg, &tier, 1, &gate, NULL) == RISK_STATUS_OK);

    risk_scope_key_t acct = {RISK_SCOPE_ACCOUNT, 0, 1};
    risk_scope_limits_t lim;
    memset(&lim, 0, sizeof(lim));
    lim.struct_size = (uint32_t)sizeof(lim);
    /* A threshold without its limit is a configuration mistake. */
    lim.aggregates.has_protective_order_threshold = 1;
    lim.aggregates.protective_order_threshold = 1;
    assert(risk_admission_gate_set_scope_limits(gate, acct, &lim) == RISK_STATUS_INVALID_INPUT);
    lim.aggregates.has_open_order_limit = 1;
    lim.aggregates.open_order_limit = limit;
    assert(risk_admission_gate_set_scope_limits(gate, acct, &lim) == RISK_STATUS_OK);

    risk_context_t ctx = make_ctx(1, 1);
    risk_new_order_input_t order = make_perp_order(1, RISK_SIDE_BUY, 10, 1000, 1000);
    risk_account_snapshot_t snap;
    memset(&snap, 0, sizeof(snap));
    snap.struct_size = (uint32_t)sizeof(snap);
    snap.cash_quanta = i128_from_i64(1000000);
    snap.collateral_quanta = i128_from_i64(1000000);
    risk_fee_model_config_t fee;
    memset(&fee, 0, sizeof(fee));
    fee.struct_size = (uint32_t)sizeof(fee);
    fee.kind = RISK_FEE_ZERO;

    risk_hold_result_t res = init_hold_result();
    risk_commit_outcome_t outcome = RISK_COMMIT_COMMITTED;
    assert(risk_admission_gate_reserve(gate, &ctx, &order, &snap, NULL, 0, &fee, NULL, 1, &res) ==
           RISK_STATUS_OK);
    assert(res.approved == 1);
    assert(risk_admission_gate_commit(gate, res.hold_token, 1, &outcome) == RISK_STATUS_OK);

    order.trigger = 1;
    assert(risk_admission_gate_reserve(gate, &ctx, &order, &snap, NULL, 0, &fee, NULL, 2, &res) ==
           RISK_STATUS_OK);
    assert(res.approved == 0 &&
           res.reject_reason == RISK_REJECT_PROTECTIVE_ORDER_LIMIT_EXCEEDED);
    order.trigger = 0;
    assert(risk_admission_gate_reserve(gate, &ctx, &order, &snap, NULL, 0, &fee, NULL, 3, &res) ==
           RISK_STATUS_OK);
    assert(res.approved == 1);
    assert(risk_admission_gate_commit(gate, res.hold_token, 2, &outcome) == RISK_STATUS_OK);
    assert(risk_admission_gate_reserve(gate, &ctx, &order, &snap, NULL, 0, &fee, NULL, 4, &res) ==
           RISK_STATUS_OK);
    assert(res.approved == 0 && res.reject_reason == RISK_REJECT_OPEN_ORDER_LIMIT_EXCEEDED);

    /* Changing the class of a live order checks the threshold again. */
    risk_order_shape_t old_shape;
    memset(&old_shape, 0, sizeof(old_shape));
    old_shape.struct_size = (uint32_t)sizeof(old_shape);
    old_shape.side = RISK_SIDE_BUY;
    old_shape.qty_lots = 10;
    old_shape.limit_price_ticks = u128_from_u64(1000);
    risk_order_shape_t new_shape = old_shape;
    new_shape.reduce_only = 1;
    assert(risk_admission_gate_resize(gate, &ctx, 1, &old_shape, &new_shape, &snap, NULL, 0, &fee,
                                      NULL, 5, &res) == RISK_STATUS_OK);
    assert(res.approved == 0 &&
           res.reject_reason == RISK_REJECT_PROTECTIVE_ORDER_LIMIT_EXCEEDED);
    risk_admission_gate_destroy(gate);
}

static void test_reduce_only_causes_and_exposure_query(void) {
    risk_hierarchical_gate_t *hg = NULL;
    assert(risk_hierarchical_gate_create(&hg) == RISK_STATUS_OK);
    risk_context_t ctx = make_ctx(7, 1);
    risk_new_order_input_t buy = make_perp_order(1, RISK_SIDE_BUY, 10, 1000, 1000);
    risk_new_order_input_t sell = make_perp_order(1, RISK_SIDE_SELL, 10, 1000, 1000);
    risk_verdict_t verdict;
    memset(&verdict, 0, sizeof(verdict));
    verdict.struct_size = (uint32_t)sizeof(verdict);
    const risk_i128_t long_10 = i128_from_i64(10);

    assert(risk_hierarchical_gate_set_reduce_only_cause(
               hg, 1, RISK_REDUCE_ONLY_CAUSE_SESSION_CLOSED, 1) == RISK_STATUS_OK);
    assert(risk_hierarchical_gate_set_reduce_only_cause(
               hg, 1, RISK_REDUCE_ONLY_CAUSE_HOST_DEFINED, 1) == RISK_STATUS_OK);
    assert(risk_hierarchical_gate_set_market_rules_expiry(hg, 1, 1, 500) == RISK_STATUS_OK);

    /* Derived cause, unknown bits, several bits and non-boolean flags are refused */
    assert(risk_hierarchical_gate_set_reduce_only_cause(
               hg, 1, RISK_REDUCE_ONLY_CAUSE_RULES_EXPIRED, 1) == RISK_STATUS_INVALID_INPUT);
    assert(risk_hierarchical_gate_set_reduce_only_cause(hg, 1, 3, 1) == RISK_STATUS_INVALID_ENUM);
    assert(risk_hierarchical_gate_set_reduce_only_cause(hg, 1, 1, 2) == RISK_STATUS_INVALID_ENUM);
    assert(risk_hierarchical_gate_set_reduce_only_cause(NULL, 1, 1, 1) ==
           RISK_STATUS_NULL_POINTER);

    risk_reduce_only_cause_t causes = 0;
    assert(risk_hierarchical_gate_reduce_only_causes(hg, 1, 499, &causes) == RISK_STATUS_OK);
    assert(causes ==
           (RISK_REDUCE_ONLY_CAUSE_SESSION_CLOSED | RISK_REDUCE_ONLY_CAUSE_HOST_DEFINED));
    assert(risk_hierarchical_gate_reduce_only_causes(hg, 1, 500, &causes) == RISK_STATUS_OK);
    assert(causes == (RISK_REDUCE_ONLY_CAUSE_SESSION_CLOSED | RISK_REDUCE_ONLY_CAUSE_RULES_EXPIRED |
                      RISK_REDUCE_ONLY_CAUSE_HOST_DEFINED));

    assert(risk_hierarchical_gate_evaluate(hg, &ctx, &buy, long_10, 0, NULL, 0, NULL, 499,
                                           &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 0 &&
           verdict.reject_reason == RISK_REJECT_REDUCE_ONLY_SESSION_CLOSED);
    assert(risk_hierarchical_gate_evaluate(hg, &ctx, &sell, long_10, 0, NULL, 0, NULL, 499,
                                           &verdict) == RISK_STATUS_OK);
    assert(verdict.approved == 1);

    /* A change of limits or mode leaves the causes alone */
    assert(risk_hierarchical_gate_set_mode(hg, (risk_scope_key_t){RISK_SCOPE_INSTRUMENT, 0, 1},
                                           RISK_KILL_SWITCH_ACTIVE) == RISK_STATUS_OK);
    assert(risk_hierarchical_gate_set_reduce_only_cause(
               hg, 1, RISK_REDUCE_ONLY_CAUSE_SESSION_CLOSED, 0) == RISK_STATUS_OK);
    assert(risk_hierarchical_gate_evaluate(hg, &ctx, &buy, long_10, 0, NULL, 0, NULL, 499,
                                           &verdict) == RISK_STATUS_OK);
    assert(verdict.reject_reason == RISK_REJECT_REDUCE_ONLY_HOST_DEFINED);
    assert(risk_hierarchical_gate_evaluate(hg, &ctx, &buy, long_10, 0, NULL, 0, NULL, 500,
                                           &verdict) == RISK_STATUS_OK);
    assert(verdict.reject_reason == RISK_REJECT_REDUCE_ONLY_RULES_EXPIRED);
    assert(strcmp(risk_reject_reason_str(verdict.reject_reason), "REDUCE_ONLY_RULES_EXPIRED") == 0);
    risk_hierarchical_gate_destroy(hg);

    /* Query of resting orders that add exposure */
    risk_admission_gate_config_t cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.struct_size = (uint32_t)sizeof(cfg);
    cfg.cash_quantum = u128_from_u64(1);
    cfg.accounts_capacity = 16;
    cfg.lines_capacity = 16;
    cfg.orders_capacity = 16;
    cfg.pending_holds_capacity = 4;
    risk_linear_tier_t tier = {u128_from_u64(0), 1000, 500};
    risk_admission_gate_t *gate = NULL;
    risk_privileged_cap_t *cap = NULL;
    assert(risk_admission_gate_create(&cfg, &tier, 1, &gate, &cap) == RISK_STATUS_OK);
    risk_account_snapshot_t snap;
    memset(&snap, 0, sizeof(snap));
    snap.struct_size = (uint32_t)sizeof(snap);
    snap.cash_quanta = i128_from_i64(50000);
    snap.collateral_quanta = i128_from_i64(50000);
    risk_fee_model_config_t fee;
    memset(&fee, 0, sizeof(fee));
    fee.struct_size = (uint32_t)sizeof(fee);
    fee.kind = RISK_FEE_ZERO;
    for (uint64_t id = 1; id <= 2; ++id) {
        risk_hold_result_t res = init_hold_result();
        risk_commit_outcome_t outcome = RISK_COMMIT_ROLLED_BACK_STALE;
        assert(risk_admission_gate_reserve(gate, &ctx, id == 1 ? &sell : &buy, &snap, NULL, 0, &fee,
                                           NULL, 100, &res) == RISK_STATUS_OK);
        assert(res.approved == 1);
        assert(risk_admission_gate_commit(gate, res.hold_token, id, &outcome) == RISK_STATUS_OK);
    }
    assert(risk_admission_gate_set_reduce_only_cause(
               gate, 1, RISK_REDUCE_ONLY_CAUSE_VENUE_NOTICE, 1) == RISK_STATUS_OK);
    assert(risk_admission_gate_set_market_rules_expiry(gate, 1, 1, 200) == RISK_STATUS_OK);
    assert(risk_admission_gate_reduce_only_causes(gate, 1, 200, &causes) == RISK_STATUS_OK);
    assert(causes ==
           (RISK_REDUCE_ONLY_CAUSE_VENUE_NOTICE | RISK_REDUCE_ONLY_CAUSE_RULES_EXPIRED));

    risk_account_position_t positions[2] = {{7, 10}, {7, 10}};
    risk_exposure_adding_order_t orders[2];
    size_t total = 99;
    assert(risk_admission_gate_exposure_adding_orders(gate, 1, positions, 1, orders, 2, &total) ==
           RISK_STATUS_OK);
    assert(total == 1 && orders[0].order_id == 2 && orders[0].account_id == 7);
    assert(orders[0].remaining_lots == 10 && orders[0].side == RISK_SIDE_BUY);
    assert(orders[0].pending_cancel == 0);
    /* Flat account: both orders add exposure, and a short buffer still reports the total */
    positions[0].position_lots = 0;
    assert(risk_admission_gate_exposure_adding_orders(gate, 1, positions, 1, orders, 1, &total) ==
           RISK_STATUS_OK);
    assert(total == 2 && orders[0].order_id == 1);
    assert(risk_admission_gate_exposure_adding_orders(gate, 1, positions, 1, NULL, 0, &total) ==
           RISK_STATUS_OK);
    assert(total == 2);
    /* Missing and repeated accounts fail closed */
    assert(risk_admission_gate_exposure_adding_orders(gate, 1, NULL, 0, orders, 2, &total) ==
           RISK_STATUS_INVALID_INPUT);
    assert(total == 0);
    assert(risk_admission_gate_exposure_adding_orders(gate, 1, positions, 2, orders, 2, &total) ==
           RISK_STATUS_INVALID_INPUT);
    assert(risk_admission_gate_exposure_adding_orders(gate, 1, positions, 1, NULL, 2, &total) ==
           RISK_STATUS_NULL_POINTER);
    risk_privileged_cap_destroy(cap);
    risk_admission_gate_destroy(gate);
}

typedef struct liquidation_host_t {
    risk_liquidation_answer_t answer;
    uint64_t price;
    int calls;
    risk_liquidation_query_t seen;
    risk_position_entry_t target;
    risk_resting_order_t resting;
} liquidation_host_t;

static risk_liquidation_answer_t host_liquidation_price(void *user_data,
                                                        const risk_liquidation_query_t *query,
                                                        risk_u128_t *out_price_ticks) {
    liquidation_host_t *host = (liquidation_host_t *)user_data;
    assert(query->struct_size == sizeof(risk_liquidation_query_t));
    assert(query->target < query->positions_len);
    host->calls += 1;
    host->seen = *query;
    host->target = query->positions[query->target];
    if (query->resting_orders_len > 0) {
        host->resting = query->resting_orders[query->resting_orders_len - 1];
    }
    *out_price_ticks = u128_from_u64(host->price);
    return host->answer;
}

static void test_liquidation_distance(void) {
    assert(strcmp(risk_reject_reason_str(61), "LIQUIDATION_TOO_CLOSE") == 0);
    assert(strcmp(risk_reject_reason_str(62), "LIQUIDATION_PRICE_UNKNOWN") == 0);
    assert(strcmp(risk_reject_reason_str(63), "BEYOND_LIQUIDATION_PRICE") == 0);

    risk_admission_gate_config_t cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.struct_size = (uint32_t)sizeof(cfg);
    cfg.cash_quantum = u128_from_u64(1);
    cfg.accounts_capacity = 4;
    cfg.lines_capacity = 4;
    cfg.orders_capacity = 4;
    cfg.pending_holds_capacity = 4;
    risk_linear_tier_t tier = {u128_from_u64(0), 1000, 500};
    risk_admission_gate_t *gate = NULL;
    assert(risk_admission_gate_create(&cfg, &tier, 1, &gate, NULL) == RISK_STATUS_OK);
    risk_scope_limits_t limits;
    memset(&limits, 0, sizeof(limits));
    limits.struct_size = (uint32_t)sizeof(limits);
    limits.min_liquidation_distance_bps = 1000;
    limits.has_min_liquidation_distance_bps = 2;
    const risk_scope_key_t global = {RISK_SCOPE_GLOBAL, 0, 0};
    assert(risk_admission_gate_set_scope_limits(gate, global, &limits) ==
           RISK_STATUS_INVALID_ENUM);
    limits.has_min_liquidation_distance_bps = 1;
    assert(risk_admission_gate_set_scope_limits(gate, global, &limits) == RISK_STATUS_OK);

    liquidation_host_t host;
    memset(&host, 0, sizeof(host));
    risk_account_snapshot_t snap;
    memset(&snap, 0, sizeof(snap));
    snap.struct_size = (uint32_t)sizeof(snap);
    snap.cash_quanta = i128_from_i64(10000);
    snap.collateral_quanta = i128_from_i64(10000);
    risk_fee_model_config_t fee;
    memset(&fee, 0, sizeof(fee));
    fee.struct_size = (uint32_t)sizeof(fee);
    fee.kind = RISK_FEE_ZERO;
    risk_context_t ctx = make_ctx(1, 1);
    risk_new_order_input_t order = make_perp_order(1, RISK_SIDE_BUY, 10, 110, 100);

    /* Without a source the price is unknown. */
    risk_hold_result_t res = init_hold_result();
    assert(risk_admission_gate_reserve(gate, &ctx, &order, &snap, NULL, 0, &fee, NULL, 1, &res) ==
           RISK_STATUS_OK);
    assert(res.approved == 0 && res.reject_reason == RISK_REJECT_LIQUIDATION_PRICE_UNKNOWN);

    snap.liquidation_price = host_liquidation_price;
    snap.liquidation_user_data = &host;
    const struct {
        risk_liquidation_answer_t answer;
        uint64_t price;
        risk_reject_reason_t reason;
    } cases[] = {
        {RISK_LIQUIDATION_AT_PRICE, 90, RISK_REJECT_NONE},
        {RISK_LIQUIDATION_AT_PRICE, 91, RISK_REJECT_LIQUIDATION_TOO_CLOSE},
        {RISK_LIQUIDATION_AT_PRICE, 101, RISK_REJECT_BEYOND_LIQUIDATION_PRICE},
        {RISK_LIQUIDATION_NOT_LIQUIDATABLE, 0, RISK_REJECT_NONE},
        {RISK_LIQUIDATION_UNKNOWN, 0, RISK_REJECT_LIQUIDATION_PRICE_UNKNOWN},
        {RISK_LIQUIDATION_ERROR, 0, RISK_REJECT_LIQUIDATION_PRICE_UNKNOWN},
        {99, 90, RISK_REJECT_LIQUIDATION_PRICE_UNKNOWN},
    };
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); ++i) {
        host.answer = cases[i].answer;
        host.price = cases[i].price;
        host.calls = 0;
        res = init_hold_result();
        assert(risk_admission_gate_reserve(gate, &ctx, &order, &snap, NULL, 0, &fee, NULL, 1,
                                           &res) == RISK_STATUS_OK);
        assert(res.approved == (cases[i].reason == RISK_REJECT_NONE));
        assert(res.reject_reason == cases[i].reason);
        assert(host.calls == 1);
        if (res.approved == 1) {
            assert(risk_admission_gate_rollback(gate, res.hold_token) == RISK_STATUS_OK);
        }
    }
    assert(host.seen.bucket_kind == RISK_MARGIN_BUCKET_POOL && host.seen.bucket_id == 0);
    assert(host.seen.account_id == 1 && host.seen.leverages == NULL);
    assert(i128_eq(host.seen.collateral_quanta, i128_from_i64(9900)));
    assert(i128_eq(host.seen.order_cost_quanta, i128_from_i64(100)));
    assert(host.target.position_lots == 10);
    assert(host.seen.resting_orders_len == 1 && host.resting.qty_lots == 10);
    assert(u128_eq(host.resting.limit_price_ticks, u128_from_u64(110)));
    risk_admission_gate_destroy(gate);
}

static void test_isolated_margin(void) {
    assert(strcmp(risk_reject_reason_str(57), "MARGIN_MODE_IN_USE") == 0);
    assert(strcmp(risk_reject_reason_str(58), "MARGIN_MODE_UNSUPPORTED") == 0);
    assert(strcmp(risk_reject_reason_str(59), "ISOLATED_WITHDRAWAL_NOT_ALLOWED") == 0);
    assert(strcmp(risk_reject_reason_str(60), "ISOLATED_MARGIN_INSUFFICIENT") == 0);
    assert(sizeof(risk_isolated_margin_t) == 168);

    risk_admission_gate_config_t cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.struct_size = (uint32_t)sizeof(cfg);
    cfg.cash_quantum = u128_from_u64(1);
    cfg.accounts_capacity = 4;
    cfg.lines_capacity = 4;
    cfg.orders_capacity = 4;
    cfg.pending_holds_capacity = 4;
    risk_linear_tier_t tier = {u128_from_u64(0), 1000, 500};
    risk_admission_gate_t *gate = NULL;
    assert(risk_admission_gate_create(&cfg, &tier, 1, &gate, NULL) == RISK_STATUS_OK);

    risk_account_snapshot_t snap;
    memset(&snap, 0, sizeof(snap));
    snap.struct_size = (uint32_t)sizeof(snap);
    snap.cash_quanta = i128_from_i64(10000);
    snap.collateral_quanta = i128_from_i64(10000);
    risk_fee_model_config_t fee;
    memset(&fee, 0, sizeof(fee));
    fee.struct_size = (uint32_t)sizeof(fee);
    fee.kind = RISK_FEE_ZERO;
    risk_verdict_t v = init_verdict();

    assert(risk_admission_gate_set_margin_mode(gate, 1, 1, 9, &snap, &v) ==
           RISK_STATUS_INVALID_ENUM);
    assert(risk_admission_gate_set_margin_mode(gate, 1, 1, RISK_MARGIN_MODE_ISOLATED, NULL, &v) ==
           RISK_STATUS_NULL_POINTER);
    assert(risk_admission_gate_set_margin_mode(gate, 1, 1, RISK_MARGIN_MODE_ISOLATED, &snap, &v) ==
           RISK_STATUS_OK);
    assert(v.approved == 1);
    uint8_t assigned = 0;
    risk_margin_bucket_t kind = RISK_MARGIN_BUCKET_POOL;
    uint64_t id = 0;
    assert(risk_admission_gate_margin_bucket(gate, 1, 1, &assigned, &kind, &id) ==
           RISK_STATUS_OK);
    assert(assigned == 1 && kind == RISK_MARGIN_BUCKET_ISOLATED && id == 1);

    /* Without the row of the isolated instrument the order is rejected. */
    risk_context_t ctx = make_ctx(1, 1);
    risk_new_order_input_t order = make_perp_order(1, RISK_SIDE_BUY, 10, 110, 100);
    risk_hold_result_t res = init_hold_result();
    assert(risk_admission_gate_reserve(gate, &ctx, &order, &snap, NULL, 0, &fee, NULL, 1, &res) ==
           RISK_STATUS_OK);
    assert(res.approved == 0 && res.reject_reason == RISK_REJECT_INVALID_STATE);

    risk_isolated_margin_t rows[2];
    memset(rows, 0, sizeof(rows));
    rows[0].instrument_id = 1;
    rows[1].instrument_id = 1;
    snap.isolated = rows;
    snap.isolated_len = 2;
    assert(risk_admission_gate_reserve(gate, &ctx, &order, &snap, NULL, 0, &fee, NULL, 1, &res) ==
           RISK_STATUS_OK);
    assert(res.approved == 0 && res.reject_reason == RISK_REJECT_INVALID_STATE);
    snap.isolated_len = 1;
    assert(risk_admission_gate_reserve(gate, &ctx, &order, &snap, NULL, 0, &fee, NULL, 1, &res) ==
           RISK_STATUS_OK);
    assert(res.approved == 1);
    risk_i128_t cash;
    risk_u128_t base;
    assert(risk_admission_gate_isolated_reserved(gate, 1, 1, &cash, &base) == RISK_STATUS_OK);
    assert(i128_eq(cash, i128_from_i64(100)) && u128_eq(base, u128_from_u64(0)));
    assert(risk_admission_gate_set_margin_mode(gate, 1, 1, RISK_MARGIN_MODE_CROSS, &snap, &v) ==
           RISK_STATUS_OK);
    assert(v.approved == 0 && v.reject_reason == RISK_REJECT_MARGIN_MODE_IN_USE);
    risk_commit_outcome_t outcome = RISK_COMMIT_COMMITTED;
    assert(risk_admission_gate_commit(gate, res.hold_token, 1, &outcome) == RISK_STATUS_OK);

    /* The fill takes from the pool what the order had reserved. */
    risk_isolated_fill_t fill;
    memset(&fill, 0, sizeof(fill));
    fill.struct_size = (uint32_t)sizeof(fill);
    fill.side = RISK_SIDE_BUY;
    fill.instrument_id = 1;
    fill.qty_lots = 10;
    fill.price_ticks = u128_from_u64(100);
    fill.mark_price_ticks = u128_from_u64(100);
    fill.lot_size = u128_from_u64(1);
    fill.contract_num = u128_from_u64(1);
    fill.contract_den = u128_from_u64(1);
    risk_isolated_settlement_t moved;
    memset(&moved, 0, sizeof(moved));
    assert(risk_admission_gate_settle_isolated_fill(gate, 1, &fill, &v, &moved) ==
           RISK_STATUS_INVALID_STRUCT_SIZE);
    moved.struct_size = (uint32_t)sizeof(moved);
    assert(risk_admission_gate_settle_isolated_fill(gate, 1, &fill, &v, &moved) == RISK_STATUS_OK);
    assert(v.approved == 1 && moved.opened_lots == 10 && moved.closed_lots == 0);
    assert(i128_eq(moved.from_pool_quanta, i128_from_i64(100)));
    assert(i128_eq(moved.margin_quanta, i128_from_i64(100)));
    assert(risk_admission_gate_on_fill(gate, 1, 10, i128_from_i64(-1000), i128_from_i64(0)) ==
           RISK_STATUS_OK);
    assert(risk_admission_gate_release(gate, 1) == RISK_STATUS_OK);

    rows[0].has_position = 1;
    rows[0].collateral_quanta = i128_from_i64(120);
    rows[0].position.instrument_id = 1;
    rows[0].position.kind = RISK_INSTRUMENT_LINEAR_FUTURE_OR_PERP;
    rows[0].position.position_lots = 10;
    rows[0].position.basis_quanta = i128_from_i64(1000);
    rows[0].position.mark_price_ticks = u128_from_u64(100);
    rows[0].position.index_price_ticks = u128_from_u64(100);
    rows[0].position.lot_size = u128_from_u64(1);
    rows[0].position.contract_num = u128_from_u64(1);
    rows[0].position.contract_den = u128_from_u64(1);
    rows[0].position.tick_size = u128_from_u64(1);
    const risk_i128_t zero = i128_from_i64(0);
    assert(risk_admission_gate_check_isolated_withdrawal(gate, 1, 1, i128_from_i64(20), zero, &snap,
                                                         &fee, &v) == RISK_STATUS_OK);
    assert(v.approved == 1);
    assert(risk_admission_gate_check_isolated_withdrawal(gate, 1, 1, i128_from_i64(20),
                                                         i128_from_i64(110), &snap, &fee,
                                                         &v) == RISK_STATUS_OK);
    assert(v.approved == 0 && v.reject_reason == RISK_REJECT_ISOLATED_MARGIN_INSUFFICIENT);
    assert(risk_admission_gate_check_isolated_deposit(gate, 1, 1, i128_from_i64(10000), &snap,
                                                      &fee, &v) == RISK_STATUS_OK);
    assert(v.approved == 1);
    assert(risk_admission_gate_check_isolated_deposit(gate, 1, 1, i128_from_i64(10001), &snap,
                                                      &fee, &v) == RISK_STATUS_OK);
    assert(v.approved == 0 && v.reject_reason == RISK_REJECT_INSUFFICIENT_COLLATERAL);

    risk_bucket_margin_t one;
    assert(risk_admission_gate_bucket_margin(gate, 1, RISK_MARGIN_BUCKET_ISOLATED, 1, &snap, &fee,
                                             &v, &one) == RISK_STATUS_OK);
    assert(v.approved == 1 && one.kind == RISK_MARGIN_BUCKET_ISOLATED && one.id == 1);
    assert(i128_eq(one.collateral_quanta, i128_from_i64(120)));
    assert(i128_eq(one.initial_margin_positions_only, i128_from_i64(100)));
    assert(i128_eq(one.free_quanta, i128_from_i64(20)));
    assert(risk_admission_gate_bucket_margin(gate, 1, RISK_MARGIN_BUCKET_ISOLATED, 2, &snap, &fee,
                                             &v, &one) == RISK_STATUS_OK);
    assert(v.approved == 0 && v.reject_reason == RISK_REJECT_MARGIN_MODE_UNSUPPORTED);
    assert(i128_eq(one.collateral_quanta, zero));
    risk_bucket_margin_t all[2];
    uintptr_t len = 0;
    assert(risk_admission_gate_account_margins(gate, 1, &snap, &fee, &v, NULL, 0, &len) ==
           RISK_STATUS_OK);
    assert(v.approved == 1 && len == 2);
    assert(risk_admission_gate_account_margins(gate, 1, &snap, &fee, &v, all, 2, &len) ==
           RISK_STATUS_OK);
    assert(all[0].kind == RISK_MARGIN_BUCKET_ISOLATED && all[1].kind == RISK_MARGIN_BUCKET_POOL);
    assert(i128_eq(all[1].free_quanta, i128_from_i64(10000)));

    /* Save, restore and the mode without withdrawal. */
    risk_account_margin_mode_t saved[1];
    assert(risk_admission_gate_margin_modes(gate, NULL, 0, &len) == RISK_STATUS_OK && len == 1);
    assert(risk_admission_gate_margin_modes(gate, saved, 1, &len) == RISK_STATUS_OK);
    assert(saved[0].account_id == 1 && saved[0].instrument_id == 1);
    assert(saved[0].mode == RISK_MARGIN_MODE_ISOLATED);
    risk_admission_gate_destroy(gate);
    assert(risk_admission_gate_create(&cfg, &tier, 1, &gate, NULL) == RISK_STATUS_OK);
    assert(risk_admission_gate_restore_margin_mode(
               gate, 1, 1, RISK_MARGIN_MODE_ISOLATED_NO_WITHDRAWAL, &v) == RISK_STATUS_OK);
    assert(v.approved == 1);
    risk_margin_mode_t mode = RISK_MARGIN_MODE_CROSS;
    assert(risk_admission_gate_get_margin_mode(gate, 1, 1, &mode) == RISK_STATUS_OK);
    assert(mode == RISK_MARGIN_MODE_ISOLATED_NO_WITHDRAWAL);
    assert(risk_admission_gate_check_isolated_withdrawal(gate, 1, 1, i128_from_i64(1), zero, &snap,
                                                         &fee, &v) == RISK_STATUS_OK);
    assert(v.approved == 0 && v.reject_reason == RISK_REJECT_ISOLATED_WITHDRAWAL_NOT_ALLOWED);
    risk_admission_gate_destroy(gate);
}

static void test_adl_monitor(void) {
    risk_adl_monitor_config_t cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.struct_size = (uint32_t)sizeof(cfg);
    cfg.formula = RISK_ADL_FORMULA_PROFIT_TO_ENTRY;
    cfg.thresholds.raise_num = 4;
    cfg.thresholds.raise_den = 1;
    cfg.thresholds.clear_num = 2;
    cfg.thresholds.clear_den = 1;
    cfg.max_raised = 1;

    risk_adl_monitor_t *mon = NULL;
    risk_adl_monitor_destroy(NULL);
    assert(risk_adl_monitor_create(NULL, &mon) == RISK_STATUS_NULL_POINTER);
    cfg.formula = 9;
    assert(risk_adl_monitor_create(&cfg, &mon) == RISK_STATUS_INVALID_ENUM);
    cfg.formula = RISK_ADL_FORMULA_PROFIT_TO_ENTRY;
    cfg.thresholds.clear_num = 4;
    assert(risk_adl_monitor_create(&cfg, &mon) == RISK_STATUS_INVALID_CONFIG);
    cfg.thresholds.clear_num = 2;
    assert(risk_adl_monitor_create(&cfg, &mon) == RISK_STATUS_OK);

    /* A short of 10 lots from 200 to 100: (1000 / 2000) * (1000 / 125) = 4. */
    risk_adl_exposure_t e;
    memset(&e, 0, sizeof(e));
    e.struct_size = (uint32_t)sizeof(e);
    e.account_id = 1;
    e.pool_id = 3;
    e.position.instrument_id = 7;
    e.position.kind = RISK_INSTRUMENT_LINEAR_FUTURE_OR_PERP;
    e.position.position_lots = -10;
    e.position.basis_quanta = i128_from_i64(-2000);
    e.position.mark_price_ticks = u128_from_u64(100);
    e.position.lot_size = u128_from_u64(1);
    e.position.contract_num = u128_from_u64(1);
    e.position.contract_den = u128_from_u64(1);
    e.account_value_quanta = i128_from_i64(125);

    risk_adl_indicator_t ind;
    assert(risk_adl_indicator(RISK_ADL_FORMULA_PROFIT_TO_ENTRY, &e.position,
                              e.account_value_quanta, &ind) == RISK_STATUS_OK);
    assert(ind.kind == RISK_ADL_INDEX);
    assert(ind.price_num.lo == 1 && ind.price_den.lo == 2);
    assert(ind.leverage_num.lo == 8 && ind.leverage_den.lo == 1);
    assert(risk_adl_indicator(RISK_ADL_FORMULA_MARK_TO_ENTRY, &e.position,
                              e.account_value_quanta, &ind) == RISK_STATUS_OK);
    assert(ind.kind == RISK_ADL_NOT_DEFINED && ind.price_den.lo == 0);
    assert(risk_adl_indicator(RISK_ADL_FORMULA_PROFIT_TO_ENTRY, &e.position, i128_from_i64(0),
                              &ind) == RISK_STATUS_OK);
    assert(ind.kind == RISK_ADL_NON_POSITIVE_ACCOUNT_VALUE);

    /* A call with an invalid output must not lose the alert. */
    risk_adl_update_t u;
    memset(&u, 0, sizeof(u));
    assert(risk_adl_monitor_observe(mon, &e, NULL, &u) == RISK_STATUS_INVALID_STRUCT_SIZE);
    u.struct_size = (uint32_t)sizeof(u);
    assert(risk_adl_monitor_observe(mon, &e, NULL, &u) == RISK_STATUS_OK);
    assert(u.alert == 1 && u.raised == 1 && u.indicator.kind == RISK_ADL_INDEX);
    assert(risk_adl_monitor_observe(mon, &e, NULL, &u) == RISK_STATUS_OK);
    assert(u.alert == 0 && u.raised == 1);

    /* The monitor is full: another position fails and changes nothing. */
    e.position.instrument_id = 8;
    assert(risk_adl_monitor_observe(mon, &e, NULL, &u) == RISK_STATUS_INVALID_INPUT);
    risk_adl_thresholds_t own = {40, 1, 20, 1};
    assert(risk_adl_monitor_observe(mon, &e, &own, &u) == RISK_STATUS_OK && u.raised == 0);
    own.clear_num = 40;
    assert(risk_adl_monitor_observe(mon, &e, &own, &u) == RISK_STATUS_INVALID_CONFIG);

    uintptr_t len = 0;
    risk_adl_raised_position_t saved;
    assert(risk_adl_monitor_raised_len(mon, &len) == RISK_STATUS_OK && len == 1);
    assert(risk_adl_monitor_raised_at(mon, 1, &saved) == RISK_STATUS_INVALID_INPUT);
    assert(risk_adl_monitor_raised_at(mon, 0, &saved) == RISK_STATUS_OK);
    assert(saved.account_id == 1 && saved.pool_id == 3 && saved.instrument_id == 7);
    assert(saved.side == RISK_SIDE_SELL);

    uint8_t flag = 0;
    assert(risk_adl_monitor_is_raised(mon, 1, 3, 7, &flag) == RISK_STATUS_OK && flag == 1);
    assert(risk_adl_monitor_reset(mon, 1, 3, 7, &flag) == RISK_STATUS_OK && flag == 1);
    assert(risk_adl_monitor_is_raised(mon, 1, 3, 7, &flag) == RISK_STATUS_OK && flag == 0);
    assert(risk_adl_monitor_restore(mon, &saved) == RISK_STATUS_OK);
    assert(risk_adl_monitor_is_raised(mon, 1, 3, 7, &flag) == RISK_STATUS_OK && flag == 1);
    saved.side = 9;
    assert(risk_adl_monitor_restore(mon, &saved) == RISK_STATUS_INVALID_ENUM);
    risk_adl_monitor_destroy(mon);
}

static void test_funding(void) {
    assert(strcmp(risk_reject_reason_str(64), "FUNDING_RATE_EXCEEDED") == 0);
    assert(strcmp(risk_reject_reason_str(65), "FUNDING_PAID_EXCEEDED") == 0);
    assert(strcmp(risk_reject_reason_str(66), "STALE_FUNDING_RATE") == 0);
    assert(strcmp(risk_reject_reason_str(67), "LOOK_AHEAD_FUNDING_RATE") == 0);
    assert(sizeof(risk_funding_config_t) == 72);
    assert(sizeof(risk_funding_data_t) == 64);
    assert(sizeof(risk_funding_payment_t) == 40);
    assert(sizeof(risk_funding_paid_t) == 48);
    assert(sizeof(risk_funding_terms_t) == 40);

    risk_admission_gate_config_t cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.struct_size = (uint32_t)sizeof(cfg);
    cfg.cash_quantum = u128_from_u64(1);
    cfg.accounts_capacity = 4;
    cfg.lines_capacity = 4;
    cfg.orders_capacity = 4;
    cfg.pending_holds_capacity = 4;
    risk_linear_tier_t tier = {u128_from_u64(0), 1000, 500};
    risk_admission_gate_t *gate = NULL;
    assert(risk_admission_gate_create(&cfg, &tier, 1, &gate, NULL) == RISK_STATUS_OK);

    risk_funding_data_t data;
    memset(&data, 0, sizeof(data));
    data.struct_size = (uint32_t)sizeof(data);
    data.rate.num = 1;
    data.rate.den = 100;
    data.timestamp_ns = 1000;
    data.next_payment_ns = 1100;
    data.index_timestamp_ns = 1000;
    data.index_price_ticks = u128_from_u64(2000);
    risk_funding_config_t funding;
    memset(&funding, 0, sizeof(funding));
    funding.reserve_payments = 3;
    funding.payment_interval_ns = 100;
    funding.max_rate_age_ns = 50;
    funding.max_index_age_ns = 50;
    funding.has_max_paid = 1;
    funding.max_paid_mode = 2;
    funding.max_paid_quanta = u128_from_u64(300);

    uint8_t flag = 9;
    assert(risk_admission_gate_update_funding(gate, 1, &data, &flag) == RISK_STATUS_INVALID_INPUT);
    assert(flag == 9);
    assert(risk_admission_gate_set_funding(NULL, 1, &funding, &data) == RISK_STATUS_NULL_POINTER);
    assert(risk_admission_gate_set_funding(gate, 1, NULL, &data) == RISK_STATUS_NULL_POINTER);
    assert(risk_admission_gate_set_funding(gate, 1, &funding, &data) ==
           RISK_STATUS_INVALID_STRUCT_SIZE);
    funding.struct_size = (uint32_t)sizeof(funding);
    assert(risk_admission_gate_set_funding(gate, 1, &funding, &data) == RISK_STATUS_INVALID_ENUM);
    funding.max_paid_mode = RISK_FUNDING_PAID_MODE_GROSS;
    data.rate.den = 0;
    assert(risk_admission_gate_set_funding(gate, 1, &funding, &data) != RISK_STATUS_OK);
    data.rate.den = 100;
    assert(risk_admission_gate_clear_funding(gate, 1, &flag) == RISK_STATUS_OK && flag == 0);
    assert(risk_admission_gate_set_funding(gate, 1, &funding, &data) == RISK_STATUS_OK);
    assert(risk_admission_gate_reserve_funding_positions(gate, 4) == RISK_STATUS_OK);

    /* Ten per cent of the mark and three payments of one per cent of the index, for 10 lots. */
    risk_fee_model_config_t fee;
    memset(&fee, 0, sizeof(fee));
    fee.struct_size = (uint32_t)sizeof(fee);
    fee.kind = RISK_FEE_ZERO;
    risk_account_snapshot_t snap;
    memset(&snap, 0, sizeof(snap));
    snap.struct_size = (uint32_t)sizeof(snap);
    risk_context_t ctx = make_ctx(1, 1);
    static const struct {
        risk_side_t side;
        int64_t collateral;
        uint64_t now_ns;
        uint32_t reason;
    } cases[] = {
        {RISK_SIDE_BUY, 1600, 1000, 0},
        {RISK_SIDE_BUY, 1599, 1000, RISK_REJECT_INSUFFICIENT_COLLATERAL},
        {RISK_SIDE_SELL, 1000, 1000, 0},
        {RISK_SIDE_SELL, 1000, 1051, RISK_REJECT_STALE_FUNDING_RATE},
        {RISK_SIDE_SELL, 1000, 999, RISK_REJECT_LOOK_AHEAD_FUNDING_RATE},
    };
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        risk_new_order_input_t order = make_perp_order(1, cases[i].side, 10, 1000, 1000);
        snap.cash_quanta = i128_from_i64(cases[i].collateral);
        snap.collateral_quanta = snap.cash_quanta;
        risk_hold_result_t res = init_hold_result();
        assert(risk_admission_gate_reserve(gate, &ctx, &order, &snap, NULL, 0, &fee, NULL,
                                           cases[i].now_ns, &res) == RISK_STATUS_OK);
        assert(res.approved == (cases[i].reason == 0) && res.reject_reason == cases[i].reason);
        if (res.approved) {
            assert(risk_admission_gate_rollback(gate, res.hold_token) == RISK_STATUS_OK);
        }
    }

    risk_funding_payment_t payment;
    memset(&payment, 0, sizeof(payment));
    payment.id = 5;
    payment.timestamp_ns = 1100;
    payment.amount_quanta = i128_from_i64(-20);
    assert(risk_admission_gate_record_funding_payment(gate, 1, 1, &payment, &flag) ==
           RISK_STATUS_INVALID_INPUT);
    payment.position_lots = -10;
    assert(risk_admission_gate_record_funding_payment(gate, 1, 1, &payment, NULL) ==
           RISK_STATUS_NULL_POINTER);
    assert(risk_admission_gate_record_funding_payment(gate, 1, 1, &payment, &flag) ==
           RISK_STATUS_OK);
    assert(flag == 1);
    assert(risk_admission_gate_record_funding_payment(gate, 1, 1, &payment, &flag) ==
           RISK_STATUS_OK);
    assert(flag == 0);
    risk_funding_paid_t paid;
    assert(risk_admission_gate_funding_paid(gate, 1, 1, &paid) == RISK_STATUS_OK);
    assert(u128_eq(paid.paid_quanta, u128_from_u64(0)));
    assert(u128_eq(paid.received_quanta, u128_from_u64(20)));
    assert(paid.has_last_payment == 1 && paid.last_payment_id == 5);
    risk_funding_terms_t terms;
    assert(risk_admission_gate_funding_terms(gate, 1, 1, &terms) == RISK_STATUS_OK);
    assert(terms.payments == 2 && terms.rate.num == 1 && terms.rate.den == 100);
    assert(u128_eq(terms.index_price_ticks, u128_from_u64(2000)));
    assert(risk_admission_gate_funding_terms(gate, 1, 2, &terms) == RISK_STATUS_INVALID_INPUT);
    assert(risk_admission_gate_restart_funding_counters(gate, 1, 1, &flag) == RISK_STATUS_OK);
    assert(flag == 1);
    assert(risk_admission_gate_funding_paid(gate, 1, 1, &paid) == RISK_STATUS_OK);
    assert(paid.has_last_payment == 0);

    data.timestamp_ns = 999;
    assert(risk_admission_gate_update_funding(gate, 1, &data, &flag) == RISK_STATUS_OK);
    assert(flag == 0);
    assert(risk_admission_gate_clear_funding(gate, 1, &flag) == RISK_STATUS_OK && flag == 1);
    risk_admission_gate_destroy(gate);
}

int main(void) {
    test_version_and_validation_edges();
    test_i128_and_pre_trade_gate();
    test_hierarchical_gate();
    test_reference_price_limits();
    test_rate_limiters_and_limits();
    test_action_quota();
    test_risk_monitor();
    test_rational_tiers();
    test_rational_collateral_pool();
    test_position_leverage();
    test_risk_monitor_session();
    test_admission_gate_lifecycle_and_replay();
    test_dense_scenario_cache_and_tls_clear();
    test_open_order_limit();
    test_reduce_only_causes_and_exposure_query();
    test_isolated_margin();
    test_liquidation_distance();
    test_adl_monitor();
    test_funding();
    printf("test_abi: all C11 ABI checks passed\n");
    return 0;
}
