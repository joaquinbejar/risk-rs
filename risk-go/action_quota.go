package risk

/*
#cgo pkg-config: risk_ffi
#include <stdlib.h>
#include "risk.h"
#include "risk_go_action_quota_shims.h"
*/
import "C"

import (
	"fmt"
	"unsafe"
)

// ActionQuotaMaxBatch is the largest number of entries in one ActionQuota batch.
const ActionQuotaMaxBatch = int(C.RISK_ACTION_QUOTA_MAX_BATCH)

// QuotaClass decides the ceiling that applies to an action.
type QuotaClass uint32

const (
	// QuotaOrdinary is an order that can add risk: up to limit - reserve.
	QuotaOrdinary QuotaClass = C.RISK_QUOTA_CLASS_ORDINARY
	// QuotaRiskReducing is an order that only reduces risk: up to limit.
	QuotaRiskReducing QuotaClass = C.RISK_QUOTA_CLASS_RISK_REDUCING
	// QuotaCancel is a cancel: up to min(limit + extra, limit * multiplier).
	QuotaCancel QuotaClass = C.RISK_QUOTA_CLASS_CANCEL
)

// QuotaAction is one entry of a batch: Weight actions of the same class.
type QuotaAction struct {
	Class  QuotaClass
	Weight uint64
}

// ActionQuotaConfig holds the parameters of an ActionQuota.
type ActionQuotaConfig struct {
	InitialAllowance uint64
	CreditActions    uint64
	CreditNotional   U128
	CancelExtra      uint64
	CancelMultiplier uint32
	Reserve          uint64
	ReportLagNs      uint64
	// RecoveryIntervalNs enables the recovery with time when HasRecoveryInterval is true.
	HasRecoveryInterval bool
	RecoveryIntervalNs  uint64
}

// QuotaCreditKind says what ActionQuotaReport.Credit means.
type QuotaCreditKind uint32

const (
	// QuotaCreditTradedNotional is the cumulative traded notional.
	QuotaCreditTradedNotional QuotaCreditKind = C.RISK_QUOTA_CREDIT_TRADED_NOTIONAL
	// QuotaCreditLimit is the limit itself.
	QuotaCreditLimit QuotaCreditKind = C.RISK_QUOTA_CREDIT_LIMIT
)

// ActionQuotaReport is the usage of the quota as reported by the venue.
type ActionQuotaReport struct {
	// TimestampNs is the time at which the host received the report.
	TimestampNs uint64
	Used        uint64
	CreditKind  QuotaCreditKind
	Credit      U128
}

// ActionQuotaStatus is a snapshot of an ActionQuota.
type ActionQuotaStatus struct {
	Used                  uint64
	Limit                 uint64
	RemainingOrdinary     uint64
	RemainingRiskReducing uint64
	RemainingCancel       uint64
	HasRecoveryAt         bool
	RecoveryAtNs          uint64
}

type actionQuotaState struct {
	ptr       *C.risk_action_quota_t
	batch     *C.risk_quota_action_t
	errDetail *C.risk_error_detail_t
	closed    bool
}

// ActionQuota is a copy-safe wrapper around risk_action_quota_t.
type ActionQuota struct {
	state *actionQuotaState
}

// NewActionQuota creates an unused quota at initialTsNs.
func NewActionQuota(cfg ActionQuotaConfig, initialTsNs uint64) (*ActionQuota, error) {
	if err := ensureABIVersion(); err != nil {
		return nil, err
	}
	res := C.risk_go_action_quota_create(C.risk_action_quota_config_t{
		cancel_multiplier:        C.uint32_t(cfg.CancelMultiplier),
		initial_allowance:        C.uint64_t(cfg.InitialAllowance),
		credit_actions:           C.uint64_t(cfg.CreditActions),
		credit_notional:          toCU128(cfg.CreditNotional),
		cancel_extra:             C.uint64_t(cfg.CancelExtra),
		reserve:                  C.uint64_t(cfg.Reserve),
		report_lag_ns:            C.uint64_t(cfg.ReportLagNs),
		recovery_interval_ns:     C.uint64_t(cfg.RecoveryIntervalNs),
		has_recovery_interval_ns: boolToU8(cfg.HasRecoveryInterval),
	}, C.uint64_t(initialTsNs))
	if res.status != C.RISK_STATUS_OK {
		return nil, errorFromDetail("NewActionQuota", res.status, &res.err_detail)
	}
	errDetail, err := allocErrDetail()
	if err != nil {
		C.risk_action_quota_destroy(res.ptr)
		return nil, err
	}
	batch := (*C.risk_quota_action_t)(C.calloc(C.size_t(ActionQuotaMaxBatch), C.sizeof_risk_quota_action_t))
	if batch == nil {
		freeErrDetail(errDetail)
		C.risk_action_quota_destroy(res.ptr)
		return nil, fmt.Errorf("%w: failed to allocate C batch buffer", ErrInternalPanic)
	}
	return &ActionQuota{
		state: &actionQuotaState{ptr: res.ptr, batch: batch, errDetail: errDetail},
	}, nil
}

// Close destroys the ActionQuota handle idempotently.
func (q *ActionQuota) Close() error {
	if q == nil || q.state == nil || q.state.closed {
		return nil
	}
	C.risk_action_quota_destroy(q.state.ptr)
	C.free(unsafe.Pointer(q.state.batch))
	freeErrDetail(q.state.errDetail)
	q.state.ptr = nil
	q.state.batch = nil
	q.state.errDetail = nil
	q.state.closed = true
	return nil
}

func (q *ActionQuota) activeState() (*actionQuotaState, error) {
	if q == nil || q.state == nil || q.state.closed || q.state.ptr == nil {
		return nil, ErrClosed
	}
	return q.state, nil
}

func (q *ActionQuota) apply(op string, nowNs uint64, actions []QuotaAction, consume bool) (Verdict, error) {
	s, err := q.activeState()
	if err != nil {
		return Verdict{}, err
	}
	if len(actions) > ActionQuotaMaxBatch {
		return Verdict{}, fmt.Errorf("%w: batch of %d entries, at most %d", ErrInvalidInput, len(actions), ActionQuotaMaxBatch)
	}
	batch := unsafe.Slice(s.batch, ActionQuotaMaxBatch)
	for i, a := range actions {
		batch[i] = C.risk_quota_action_t{class_: C.risk_quota_class_t(a.Class), weight: C.uint64_t(a.Weight)}
	}
	res := C.risk_go_action_quota_apply(
		s.ptr, C.uint64_t(nowNs), s.batch, C.uintptr_t(len(actions)), boolToU8(consume), s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return Verdict{}, errorFromDetail(op, res.status, s.errDetail)
	}
	return verdictFromC(res.verdict), nil
}

// Check evaluates a batch without using quota. It shares a buffer with TryConsume, so it needs the
// same synchronization.
func (q *ActionQuota) Check(nowNs uint64, actions []QuotaAction) (Verdict, error) {
	return q.apply("ActionQuota.Check", nowNs, actions, false)
}

// TryConsume uses quota for a batch that is about to be sent, or rejects it whole. Entries go in
// the order in which the venue counts them.
func (q *ActionQuota) TryConsume(nowNs uint64, actions []QuotaAction) (Verdict, error) {
	return q.apply("ActionQuota.TryConsume", nowNs, actions, true)
}

// RecordFill adds the credit of a fill. It returns false when the last report already includes it.
func (q *ActionQuota) RecordFill(nowNs, fillTsNs uint64, notional U128) (bool, error) {
	s, err := q.activeState()
	if err != nil {
		return false, err
	}
	res := C.risk_go_action_quota_record_fill(
		s.ptr, C.uint64_t(nowNs), C.uint64_t(fillTsNs), toCU128(notional), s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return false, errorFromDetail("ActionQuota.RecordFill", res.status, s.errDetail)
	}
	return res.value != 0, nil
}

// Resync applies a venue report. It returns false when the report is not later than the last one
// applied.
func (q *ActionQuota) Resync(nowNs uint64, report ActionQuotaReport) (bool, error) {
	s, err := q.activeState()
	if err != nil {
		return false, err
	}
	res := C.risk_go_action_quota_resync(s.ptr, C.uint64_t(nowNs), C.risk_action_quota_report_t{
		credit_kind:  C.risk_quota_credit_kind_t(report.CreditKind),
		timestamp_ns: C.uint64_t(report.TimestampNs),
		used:         C.uint64_t(report.Used),
		credit:       toCU128(report.Credit),
	}, s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return false, errorFromDetail("ActionQuota.Resync", res.status, s.errDetail)
	}
	return res.value != 0, nil
}

// Status returns usage, limit, and what is left for each class.
func (q *ActionQuota) Status() (ActionQuotaStatus, error) {
	s, err := q.activeState()
	if err != nil {
		return ActionQuotaStatus{}, err
	}
	res := C.risk_go_action_quota_status(s.ptr, s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return ActionQuotaStatus{}, errorFromDetail("ActionQuota.Status", res.status, s.errDetail)
	}
	return ActionQuotaStatus{
		Used:                  uint64(res.value.used),
		Limit:                 uint64(res.value.limit),
		RemainingOrdinary:     uint64(res.value.remaining_ordinary),
		RemainingRiskReducing: uint64(res.value.remaining_risk_reducing),
		RemainingCancel:       uint64(res.value.remaining_cancel),
		HasRecoveryAt:         res.value.has_recovery_at_ns != 0,
		RecoveryAtNs:          uint64(res.value.recovery_at_ns),
	}, nil
}
