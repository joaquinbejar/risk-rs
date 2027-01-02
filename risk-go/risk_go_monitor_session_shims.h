#ifndef RISK_GO_MONITOR_SESSION_SHIMS_H
#define RISK_GO_MONITOR_SESSION_SHIMS_H

#include "risk_go_shims.h"

static inline risk_status_t risk_go_monitor_start_session(
    risk_monitor_t *monitor,
    risk_i128_t equity,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(risk_monitor_start_session(monitor, equity), err_detail);
}

static inline risk_go_actions_res_t risk_go_monitor_rearm(
    risk_monitor_t *monitor,
    risk_error_detail_t *err_detail
) {
    risk_go_actions_res_t res;
    memset(&res, 0, sizeof(res));
    res.actions.struct_size = (uint32_t)sizeof(risk_monitor_actions_t);
    res.status = risk_go_capture_err(risk_monitor_rearm(monitor, &res.actions), err_detail);
    return res;
}

static inline risk_status_t risk_go_monitor_apply_cash_flow(
    risk_monitor_t *monitor,
    risk_i128_t amount,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(risk_monitor_apply_cash_flow(monitor, amount), err_detail);
}

#endif
