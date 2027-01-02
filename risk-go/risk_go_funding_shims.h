#ifndef RISK_GO_FUNDING_SHIMS_H
#define RISK_GO_FUNDING_SHIMS_H

#include "risk_go_shims.h"

typedef struct risk_go_funding_paid_res_t {
    risk_status_t status;
    risk_funding_paid_t paid;
} risk_go_funding_paid_res_t;

typedef struct risk_go_funding_terms_res_t {
    risk_status_t status;
    risk_funding_terms_t terms;
} risk_go_funding_terms_res_t;

static inline risk_status_t risk_go_admission_gate_set_funding(
    risk_admission_gate_t *gate,
    uint64_t instrument_id,
    risk_funding_config_t config,
    risk_funding_data_t data,
    risk_error_detail_t *err_detail
) {
    config.struct_size = (uint32_t)sizeof(config);
    data.struct_size = (uint32_t)sizeof(data);
    return risk_go_capture_err(
        risk_admission_gate_set_funding(gate, instrument_id, &config, &data), err_detail);
}

static inline risk_go_u8_res_t risk_go_admission_gate_clear_funding(
    risk_admission_gate_t *gate,
    uint64_t instrument_id,
    risk_error_detail_t *err_detail
) {
    risk_go_u8_res_t res;
    res.value = 0;
    res.status = risk_go_capture_err(
        risk_admission_gate_clear_funding(gate, instrument_id, &res.value), err_detail);
    return res;
}

static inline risk_go_u8_res_t risk_go_admission_gate_update_funding(
    risk_admission_gate_t *gate,
    uint64_t instrument_id,
    risk_funding_data_t data,
    risk_error_detail_t *err_detail
) {
    risk_go_u8_res_t res;
    res.value = 0;
    data.struct_size = (uint32_t)sizeof(data);
    res.status = risk_go_capture_err(
        risk_admission_gate_update_funding(gate, instrument_id, &data, &res.value), err_detail);
    return res;
}

static inline risk_go_u8_res_t risk_go_admission_gate_record_funding_payment(
    risk_admission_gate_t *gate,
    uint64_t account_id,
    uint64_t instrument_id,
    risk_funding_payment_t payment,
    risk_error_detail_t *err_detail
) {
    risk_go_u8_res_t res;
    res.value = 0;
    res.status = risk_go_capture_err(
        risk_admission_gate_record_funding_payment(gate, account_id, instrument_id, &payment,
                                                   &res.value),
        err_detail);
    return res;
}

static inline risk_go_u8_res_t risk_go_admission_gate_restart_funding_counters(
    risk_admission_gate_t *gate,
    uint64_t account_id,
    uint64_t instrument_id,
    risk_error_detail_t *err_detail
) {
    risk_go_u8_res_t res;
    res.value = 0;
    res.status = risk_go_capture_err(
        risk_admission_gate_restart_funding_counters(gate, account_id, instrument_id, &res.value),
        err_detail);
    return res;
}

static inline risk_status_t risk_go_admission_gate_reserve_funding_positions(
    risk_admission_gate_t *gate,
    uint32_t additional,
    risk_error_detail_t *err_detail
) {
    return risk_go_capture_err(
        risk_admission_gate_reserve_funding_positions(gate, additional), err_detail);
}

static inline risk_go_funding_paid_res_t risk_go_admission_gate_funding_paid(
    const risk_admission_gate_t *gate,
    uint64_t account_id,
    uint64_t instrument_id,
    risk_error_detail_t *err_detail
) {
    risk_go_funding_paid_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = risk_go_capture_err(
        risk_admission_gate_funding_paid(gate, account_id, instrument_id, &res.paid), err_detail);
    return res;
}

static inline risk_go_funding_terms_res_t risk_go_admission_gate_funding_terms(
    const risk_admission_gate_t *gate,
    uint64_t account_id,
    uint64_t instrument_id,
    risk_error_detail_t *err_detail
) {
    risk_go_funding_terms_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = risk_go_capture_err(
        risk_admission_gate_funding_terms(gate, account_id, instrument_id, &res.terms), err_detail);
    return res;
}

#endif
