#ifndef RISK_GO_ACTION_QUOTA_SHIMS_H
#define RISK_GO_ACTION_QUOTA_SHIMS_H

#include "risk_go_shims.h"

typedef struct risk_go_create_action_quota_res_t {
    risk_status_t status;
    risk_action_quota_t *ptr;
    risk_error_detail_t err_detail;
} risk_go_create_action_quota_res_t;

typedef struct risk_go_action_quota_status_res_t {
    risk_status_t status;
    risk_action_quota_status_t value;
} risk_go_action_quota_status_res_t;

static inline risk_go_create_action_quota_res_t risk_go_action_quota_create(
    risk_action_quota_config_t cfg,
    uint64_t initial_ts_ns
) {
    risk_go_create_action_quota_res_t res;
    memset(&res, 0, sizeof(res));
    cfg.struct_size = (uint32_t)sizeof(cfg);
    res.status = risk_action_quota_create(&cfg, initial_ts_ns, &res.ptr);
    if (res.status != RISK_STATUS_OK) {
        res.err_detail = risk_go_capture_stateless_err(res.status);
    }
    return res;
}

static inline risk_go_verdict_res_t risk_go_action_quota_apply(
    risk_action_quota_t *quota,
    uint64_t now_ns,
    const risk_quota_action_t *actions,
    uintptr_t actions_len,
    uint8_t consume,
    risk_error_detail_t *err_detail
) {
    risk_go_verdict_res_t res;
    memset(&res, 0, sizeof(res));
    res.verdict.struct_size = (uint32_t)sizeof(risk_verdict_t);
    res.status = risk_go_capture_err(
        consume != 0
            ? risk_action_quota_try_consume(quota, now_ns, actions, actions_len, &res.verdict)
            : risk_action_quota_check(quota, now_ns, actions, actions_len, &res.verdict),
        err_detail);
    return res;
}

static inline risk_go_u8_res_t risk_go_action_quota_record_fill(
    risk_action_quota_t *quota,
    uint64_t now_ns,
    uint64_t fill_ts_ns,
    risk_u128_t notional,
    risk_error_detail_t *err_detail
) {
    risk_go_u8_res_t res;
    res.value = 0;
    res.status = risk_go_capture_err(
        risk_action_quota_record_fill(quota, now_ns, fill_ts_ns, notional, &res.value), err_detail);
    return res;
}

static inline risk_go_u8_res_t risk_go_action_quota_resync(
    risk_action_quota_t *quota,
    uint64_t now_ns,
    risk_action_quota_report_t report,
    risk_error_detail_t *err_detail
) {
    risk_go_u8_res_t res;
    res.value = 0;
    report.struct_size = (uint32_t)sizeof(report);
    res.status = risk_go_capture_err(
        risk_action_quota_resync(quota, now_ns, &report, &res.value), err_detail);
    return res;
}

static inline risk_go_action_quota_status_res_t risk_go_action_quota_status(
    const risk_action_quota_t *quota,
    risk_error_detail_t *err_detail
) {
    risk_go_action_quota_status_res_t res;
    memset(&res, 0, sizeof(res));
    res.value.struct_size = (uint32_t)sizeof(res.value);
    res.status = risk_go_capture_err(risk_action_quota_status(quota, &res.value), err_detail);
    return res;
}

#endif /* RISK_GO_ACTION_QUOTA_SHIMS_H */
