#ifndef RISK_GO_ADL_SHIMS_H
#define RISK_GO_ADL_SHIMS_H

#include "risk_go_shims.h"

typedef struct risk_go_create_adl_monitor_res_t {
    risk_status_t status;
    risk_adl_monitor_t *ptr;
    risk_error_detail_t err_detail;
} risk_go_create_adl_monitor_res_t;

typedef struct risk_go_adl_indicator_res_t {
    risk_status_t status;
    risk_adl_indicator_t value;
    risk_error_detail_t err_detail;
} risk_go_adl_indicator_res_t;

typedef struct risk_go_adl_update_res_t {
    risk_status_t status;
    risk_adl_update_t value;
} risk_go_adl_update_res_t;

typedef struct risk_go_adl_raised_res_t {
    risk_status_t status;
    risk_adl_raised_position_t value;
} risk_go_adl_raised_res_t;

static inline risk_go_create_adl_monitor_res_t risk_go_adl_monitor_create(
    risk_adl_monitor_config_t cfg
) {
    risk_go_create_adl_monitor_res_t res;
    memset(&res, 0, sizeof(res));
    cfg.struct_size = (uint32_t)sizeof(cfg);
    res.status = risk_adl_monitor_create(&cfg, &res.ptr);
    if (res.status != RISK_STATUS_OK) {
        res.err_detail = risk_go_capture_stateless_err(res.status);
    }
    return res;
}

static inline risk_go_adl_indicator_res_t risk_go_adl_indicator(
    risk_adl_formula_t formula,
    risk_position_entry_t position,
    risk_i128_t account_value_quanta
) {
    risk_go_adl_indicator_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = risk_adl_indicator(formula, &position, account_value_quanta, &res.value);
    if (res.status != RISK_STATUS_OK) {
        res.err_detail = risk_go_capture_stateless_err(res.status);
    }
    return res;
}

static inline risk_go_adl_update_res_t risk_go_adl_monitor_observe(
    risk_adl_monitor_t *monitor,
    risk_adl_exposure_t exposure,
    uint8_t has_thresholds,
    risk_adl_thresholds_t thresholds,
    risk_error_detail_t *err_detail
) {
    risk_go_adl_update_res_t res;
    memset(&res, 0, sizeof(res));
    exposure.struct_size = (uint32_t)sizeof(exposure);
    res.value.struct_size = (uint32_t)sizeof(res.value);
    res.status = risk_go_capture_err(
        risk_adl_monitor_observe(
            monitor, &exposure, has_thresholds != 0 ? &thresholds : NULL, &res.value),
        err_detail);
    return res;
}

static inline risk_go_u8_res_t risk_go_adl_monitor_is_raised(
    const risk_adl_monitor_t *monitor,
    uint64_t account_id,
    uint64_t pool_id,
    uint64_t instrument_id,
    risk_error_detail_t *err_detail
) {
    risk_go_u8_res_t res;
    res.value = 0;
    res.status = risk_go_capture_err(
        risk_adl_monitor_is_raised(monitor, account_id, pool_id, instrument_id, &res.value),
        err_detail);
    return res;
}

static inline risk_go_u8_res_t risk_go_adl_monitor_reset(
    risk_adl_monitor_t *monitor,
    uint64_t account_id,
    uint64_t pool_id,
    uint64_t instrument_id,
    risk_error_detail_t *err_detail
) {
    risk_go_u8_res_t res;
    res.value = 0;
    res.status = risk_go_capture_err(
        risk_adl_monitor_reset(monitor, account_id, pool_id, instrument_id, &res.value),
        err_detail);
    return res;
}

static inline risk_go_usize_res_t risk_go_adl_monitor_raised_len(
    const risk_adl_monitor_t *monitor,
    risk_error_detail_t *err_detail
) {
    risk_go_usize_res_t res;
    res.value = 0;
    res.status = risk_go_capture_err(risk_adl_monitor_raised_len(monitor, &res.value), err_detail);
    return res;
}

static inline risk_go_adl_raised_res_t risk_go_adl_monitor_raised_at(
    const risk_adl_monitor_t *monitor,
    uintptr_t index,
    risk_error_detail_t *err_detail
) {
    risk_go_adl_raised_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = risk_go_capture_err(
        risk_adl_monitor_raised_at(monitor, index, &res.value), err_detail);
    return res;
}

static inline risk_status_t risk_go_adl_monitor_restore(
    risk_adl_monitor_t *monitor,
    risk_adl_raised_position_t position,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(risk_adl_monitor_restore(monitor, &position), err_detail);
}

#endif /* RISK_GO_ADL_SHIMS_H */
