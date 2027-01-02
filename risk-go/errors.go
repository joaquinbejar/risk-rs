// Package risk provides idiomatic, zero-allocation Go bindings over the
// risk-ffi C11 ABI (0.2) deterministic integer risk engine.
package risk

/*
#cgo pkg-config: risk_ffi
#include <stdlib.h>
#include "risk.h"
#include "risk_go_shims.h"
*/
import "C"

import (
	"errors"
	"fmt"
)

// Sentinel errors returned by risk-go handles and helpers.
var (
	ErrInvalidConfig          = errors.New("risk: invalid config")
	ErrInvalidInput           = errors.New("risk: invalid input")
	ErrArithmeticOverflow     = errors.New("risk: arithmetic overflow")
	ErrHostView               = errors.New("risk: host view error")
	ErrFeeModel               = errors.New("risk: fee model error")
	ErrMarginOracle           = errors.New("risk: margin oracle error")
	ErrReconciliationMismatch = errors.New("risk: reconciliation mismatch")
	ErrOrderNotFound          = errors.New("risk: order not found")
	ErrHoldExpired            = errors.New("risk: hold or replay token expired or invalid")
	ErrHoldTableFull          = errors.New("risk: admission gate hold table is full")
	ErrInvalidPrivilegedCap   = errors.New("risk: invalid privileged capability")
	ErrPoisoned               = errors.New("risk: handle is poisoned")
	ErrInternalPanic          = errors.New("risk: internal panic caught at FFI boundary")
	ErrClosed                 = errors.New("risk: handle is closed")
	ErrABIMismatch            = errors.New("risk: incompatible C ABI version")
)

// ABIMismatchError describes an incompatible linked risk-ffi ABI version.
type ABIMismatchError struct {
	ExpectedMajor uint32
	ExpectedMinor uint32
	ActualMajor   uint32
	ActualMinor   uint32
}

func (e *ABIMismatchError) Error() string {
	return fmt.Sprintf(
		"%s: expected %d.%d, got %d.%d",
		ErrABIMismatch.Error(),
		e.ExpectedMajor,
		e.ExpectedMinor,
		e.ActualMajor,
		e.ActualMinor,
	)
}

// Unwrap allows errors.Is(err, ErrABIMismatch).
func (e *ABIMismatchError) Unwrap() error {
	return ErrABIMismatch
}

// StatusError represents an operational error returned by risk-ffi.
type StatusError struct {
	Op      string
	Status  int32
	Message string
	cause   error
}

func (e *StatusError) Error() string {
	if e.Message != "" {
		return fmt.Sprintf("risk: %s (status=%d): %s", e.Op, e.Status, e.Message)
	}
	return fmt.Sprintf("risk: %s failed (status=%d)", e.Op, e.Status)
}

// Unwrap returns the underlying sentinel error for errors.Is matching.
func (e *StatusError) Unwrap() error {
	return e.cause
}

// ReconciliationMismatchError provides structured scope count mismatch detail.
type ReconciliationMismatchError struct {
	Op      string
	Scope   ScopeKey
	Ledger  uint32
	Host    uint32
	Message string
}

func (e *ReconciliationMismatchError) Error() string {
	if e.Message != "" {
		return fmt.Sprintf("risk: %s: %s", e.Op, e.Message)
	}
	return fmt.Sprintf(
		"risk: %s: scope=(%d,%d) ledger=%d host=%d",
		e.Op, e.Scope.Kind, e.Scope.ID, e.Ledger, e.Host,
	)
}

// Unwrap allows errors.Is(err, ErrReconciliationMismatch).
func (e *ReconciliationMismatchError) Unwrap() error {
	return ErrReconciliationMismatch
}

// OrderNotFoundError provides the missing order ID on OrderNotFound errors.
type OrderNotFoundError struct {
	Op      string
	OrderID uint64
	Message string
}

func (e *OrderNotFoundError) Error() string {
	if e.Message != "" {
		return fmt.Sprintf("risk: %s (order_id=%d): %s", e.Op, e.OrderID, e.Message)
	}
	return fmt.Sprintf("risk: %s: order_id=%d not found", e.Op, e.OrderID)
}

// Unwrap allows errors.Is(err, ErrOrderNotFound).
func (e *OrderNotFoundError) Unwrap() error {
	return ErrOrderNotFound
}

func sentinelForStatus(st C.risk_status_t) error {
	switch st {
	case C.RISK_STATUS_INVALID_CONFIG:
		return ErrInvalidConfig
	case C.RISK_STATUS_INVALID_INPUT,
		C.RISK_STATUS_NULL_POINTER,
		C.RISK_STATUS_INVALID_STRUCT_SIZE,
		C.RISK_STATUS_BUFFER_TOO_SMALL,
		C.RISK_STATUS_INVALID_ENUM,
		C.RISK_STATUS_INVALID_ALIGNMENT:
		return ErrInvalidInput
	case C.RISK_STATUS_ARITHMETIC_OVERFLOW:
		return ErrArithmeticOverflow
	case C.RISK_STATUS_HOST_VIEW_ERROR:
		return ErrHostView
	case C.RISK_STATUS_FEE_MODEL_ERROR:
		return ErrFeeModel
	case C.RISK_STATUS_MARGIN_ORACLE_ERROR:
		return ErrMarginOracle
	case C.RISK_STATUS_RECONCILIATION_MISMATCH:
		return ErrReconciliationMismatch
	case C.RISK_STATUS_ORDER_NOT_FOUND:
		return ErrOrderNotFound
	case C.RISK_STATUS_HOLD_EXPIRED_OR_INVALID:
		return ErrHoldExpired
	case C.RISK_STATUS_HOLD_TABLE_FULL:
		return ErrHoldTableFull
	case C.RISK_STATUS_PRIVILEGED_CAP_INVALID:
		return ErrInvalidPrivilegedCap
	case C.RISK_STATUS_POISONED:
		return ErrPoisoned
	case C.RISK_STATUS_INTERNAL_PANIC:
		return ErrInternalPanic
	default:
		return ErrInvalidInput
	}
}

func extractDetailMessage(st C.risk_status_t, detail *C.risk_error_detail_t) string {
	if detail != nil && detail.status == st && detail.message_len > 0 {
		n := detail.message_len
		if n > 255 {
			n = 255
		}
		// Copies inline C char buffer into an immutable Go string immediately.
		return C.GoStringN(&detail.message[0], C.int(n))
	}
	return C.GoString(C.risk_status_str(st))
}

func errorFromDetail(op string, st C.risk_status_t, detail *C.risk_error_detail_t) error {
	if st == C.RISK_STATUS_OK {
		return nil
	}
	msg := extractDetailMessage(st, detail)
	if st == C.RISK_STATUS_RECONCILIATION_MISMATCH && detail != nil && detail.has_reconciliation_mismatch == 1 {
		return &ReconciliationMismatchError{
			Op: op,
			Scope: ScopeKey{
				Kind: ScopeKind(detail.reconciliation_scope_kind),
				ID:   uint64(detail.reconciliation_scope_id),
			},
			Ledger:  uint32(detail.reconciliation_ledger),
			Host:    uint32(detail.reconciliation_host),
			Message: msg,
		}
	}
	if st == C.RISK_STATUS_ORDER_NOT_FOUND && detail != nil && detail.has_order_not_found == 1 {
		return &OrderNotFoundError{
			Op:      op,
			OrderID: uint64(detail.order_not_found_id),
			Message: msg,
		}
	}
	return &StatusError{
		Op:      op,
		Status:  int32(st),
		Message: msg,
		cause:   sentinelForStatus(st),
	}
}

//go:noinline
func errorFromStatelessU32(op string, res C.risk_go_stateless_u32_res_t) error {
	return errorFromDetail(op, res.status, &res.err_detail)
}

//go:noinline
func errorFromStatelessU8(op string, res C.risk_go_stateless_u8_res_t) error {
	return errorFromDetail(op, res.status, &res.err_detail)
}
