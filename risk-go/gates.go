package risk

/*
#cgo pkg-config: risk_ffi
#include <stdlib.h>
#include "risk.h"
#include "risk_go_shims.h"
*/
import "C"

import (
	"fmt"
	"unsafe"
)

// CheckOTR evaluates whether a new order respects the regulatory Order-to-Trade Ratio cap.
func CheckOTR(orderMessages, fills uint64, cfg OTRConfig, isCancel, isReduceOnly bool) (bool, error) {
	if err := ensureABIVersion(); err != nil {
		return false, err
	}
	cCfg := C.risk_otr_config_t{
		struct_size:        C.uint32_t(C.sizeof_risk_otr_config_t),
		exempt_reduce_only: boolToU8(cfg.ExemptReduceOnly),
		free_allowance:     C.uint64_t(cfg.FreeAllowance),
		max_ratio:          C.uint64_t(cfg.MaxRatio),
	}
	res := C.risk_go_check_otr(
		C.uint64_t(orderMessages),
		C.uint64_t(fills),
		cCfg,
		boolToU8(isCancel),
		boolToU8(isReduceOnly),
	)
	if res.status != C.RISK_STATUS_OK {
		return false, errorFromStatelessU8("CheckOTR", res)
	}
	return res.value != 0, nil
}

// OpenOrderSchedule turns traded volume into an open order limit:
// min(Cap, Base + tradedVolume / VolumeStep).
type OpenOrderSchedule struct {
	Base       uint32
	VolumeStep U128
	Cap        uint32
}

// LimitAt computes the open order limit earned by tradedVolume (quote quanta).
func (s OpenOrderSchedule) LimitAt(tradedVolume U128) (uint32, error) {
	if err := ensureABIVersion(); err != nil {
		return 0, err
	}
	res := C.risk_go_open_order_limit_at(
		C.uint32_t(s.Base),
		toCU128(s.VolumeStep),
		C.uint32_t(s.Cap),
		toCU128(tradedVolume),
	)
	if res.status != C.RISK_STATUS_OK {
		return 0, errorFromStatelessU32("OpenOrderSchedule.LimitAt", res)
	}
	return uint32(res.value), nil
}

// ---- PreTradeGate ----

type preTradeGateState struct {
	ptr       *C.risk_pre_trade_gate_t
	errDetail *C.risk_error_detail_t
	closed    bool
}

// PreTradeGate is a copy-safe wrapper around risk_pre_trade_gate_t.
// Callers must call Close when done. Handles are not safe for concurrent use without external locking.
type PreTradeGate struct {
	state *preTradeGateState
}

// NewPreTradeGate creates a new PreTradeGate in Active mode with no configured limits.
func NewPreTradeGate() (*PreTradeGate, error) {
	if err := ensureABIVersion(); err != nil {
		return nil, err
	}
	res := C.risk_go_pre_trade_gate_create()
	if res.status != C.RISK_STATUS_OK {
		return nil, errorFromDetail("NewPreTradeGate", res.status, &res.err_detail)
	}
	errDetail, err := allocErrDetail()
	if err != nil {
		C.risk_pre_trade_gate_destroy(res.ptr)
		return nil, err
	}
	return &PreTradeGate{
		state: &preTradeGateState{
			ptr:       res.ptr,
			errDetail: errDetail,
		},
	}, nil
}

// Close destroys the underlying PreTradeGate idempotently.
func (g *PreTradeGate) Close() error {
	if g == nil || g.state == nil || g.state.closed {
		return nil
	}
	C.risk_pre_trade_gate_destroy(g.state.ptr)
	freeErrDetail(g.state.errDetail)
	g.state.ptr = nil
	g.state.errDetail = nil
	g.state.closed = true
	return nil
}

func (g *PreTradeGate) activeState() (*preTradeGateState, error) {
	if g == nil || g.state == nil || g.state.closed || g.state.ptr == nil {
		return nil, ErrClosed
	}
	return g.state, nil
}

// SetGlobalMode sets the global kill-switch mode on the gate.
func (g *PreTradeGate) SetGlobalMode(mode KillSwitchMode) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_pre_trade_gate_set_global_mode(s.ptr, C.risk_kill_switch_mode_t(mode), s.errDetail)
	return errorFromDetail("PreTradeGate.SetGlobalMode", st, s.errDetail)
}

// GlobalMode returns the current global kill-switch mode.
func (g *PreTradeGate) GlobalMode() (KillSwitchMode, error) {
	s, err := g.activeState()
	if err != nil {
		return 0, err
	}
	res := C.risk_go_pre_trade_gate_global_mode(s.ptr, s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return 0, errorFromDetail("PreTradeGate.GlobalMode", res.status, s.errDetail)
	}
	return KillSwitchMode(res.value), nil
}

// SetInstrumentMode sets the per-instrument kill-switch mode.
func (g *PreTradeGate) SetInstrumentMode(instrumentID uint64, mode KillSwitchMode) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_pre_trade_gate_set_instrument_mode(
		s.ptr, C.uint64_t(instrumentID), C.risk_kill_switch_mode_t(mode), s.errDetail,
	)
	return errorFromDetail("PreTradeGate.SetInstrumentMode", st, s.errDetail)
}

// SetLimits configures pre-trade limits for instrumentID.
func (g *PreTradeGate) SetLimits(instrumentID uint64, limits OrderLimits) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	cLim := C.risk_order_limits_t{
		struct_size:          C.uint32_t(C.sizeof_risk_order_limits_t),
		has_max_order_qty:    boolToU8(limits.HasMaxOrderQty),
		has_max_position_abs: boolToU8(limits.HasMaxPositionAbs),
		has_max_open_orders:  boolToU8(limits.HasMaxOpenOrders),
		max_order_qty:        C.uint64_t(limits.MaxOrderQty),
		max_position_abs:     toCI128(limits.MaxPositionAbs),
		max_open_orders:      C.uint32_t(limits.MaxOpenOrders),
	}
	st := C.risk_go_pre_trade_gate_set_limits(s.ptr, C.uint64_t(instrumentID), cLim, s.errDetail)
	return errorFromDetail("PreTradeGate.SetLimits", st, s.errDetail)
}

// Evaluate evaluates an incoming order against the gate.
func (g *PreTradeGate) Evaluate(input OrderCheckInput) (Verdict, error) {
	s, err := g.activeState()
	if err != nil {
		return Verdict{}, err
	}
	cInp := C.risk_order_check_input_t{
		struct_size:      C.uint32_t(C.sizeof_risk_order_check_input_t),
		side:             C.risk_side_t(input.Side),
		instrument_id:    C.uint64_t(input.InstrumentID),
		qty:              C.uint64_t(input.Qty),
		current_position: toCI128(input.CurrentPosition),
		open_orders:      C.uint32_t(input.OpenOrders),
		resting_reducing: C.uint64_t(input.RestingReducing),
	}
	res := C.risk_go_pre_trade_gate_evaluate(s.ptr, cInp, s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return Verdict{}, errorFromDetail("PreTradeGate.Evaluate", res.status, s.errDetail)
	}
	return verdictFromC(res.verdict), nil
}

// ---- HierarchicalGate ----

type hierarchicalGateState struct {
	ptr       *C.risk_hierarchical_gate_t
	errDetail *C.risk_error_detail_t
	scopes    *C.risk_scope_exposure_t
	scopesCap int
	closed    bool
}

// HierarchicalGate is a copy-safe wrapper around risk_hierarchical_gate_t.
type HierarchicalGate struct {
	state *hierarchicalGateState
}

// NewHierarchicalGate creates a new HierarchicalGate with no configured limits.
func NewHierarchicalGate() (*HierarchicalGate, error) {
	if err := ensureABIVersion(); err != nil {
		return nil, err
	}
	res := C.risk_go_hierarchical_gate_create()
	if res.status != C.RISK_STATUS_OK {
		return nil, errorFromDetail("NewHierarchicalGate", res.status, &res.err_detail)
	}
	errDetail, err := allocErrDetail()
	if err != nil {
		C.risk_hierarchical_gate_destroy(res.ptr)
		return nil, err
	}
	return &HierarchicalGate{
		state: &hierarchicalGateState{
			ptr:       res.ptr,
			errDetail: errDetail,
		},
	}, nil
}

// Close destroys the underlying HierarchicalGate and its C-allocated scratch buffers idempotently.
func (g *HierarchicalGate) Close() error {
	if g == nil || g.state == nil || g.state.closed {
		return nil
	}
	C.risk_hierarchical_gate_destroy(g.state.ptr)
	freeErrDetail(g.state.errDetail)
	if g.state.scopes != nil {
		C.free(unsafe.Pointer(g.state.scopes))
	}
	g.state.ptr = nil
	g.state.errDetail = nil
	g.state.scopes = nil
	g.state.scopesCap = 0
	g.state.closed = true
	return nil
}

func (g *HierarchicalGate) activeState() (*hierarchicalGateState, error) {
	if g == nil || g.state == nil || g.state.closed || g.state.ptr == nil {
		return nil, ErrClosed
	}
	return g.state, nil
}

// SetMode sets only the kill-switch mode for scope, preserving any existing limits.
func (g *HierarchicalGate) SetMode(scope ScopeKey, mode KillSwitchMode) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_hierarchical_gate_set_mode(
		s.ptr, toCScopeKey(scope), C.risk_kill_switch_mode_t(mode), s.errDetail,
	)
	return errorFromDetail("HierarchicalGate.SetMode", st, s.errDetail)
}

// SetLimits configures full limits for scope.
func (g *HierarchicalGate) SetLimits(scope ScopeKey, limits ScopeLimits) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_hierarchical_gate_set_limits(
		s.ptr, toCScopeKey(scope), toCScopeLimits(limits), s.errDetail,
	)
	return errorFromDetail("HierarchicalGate.SetLimits", st, s.errDetail)
}

// Evaluate evaluates an order against all six hierarchical scopes.
func (g *HierarchicalGate) Evaluate(
	ctx Context,
	order NewOrderInput,
	currentInstrumentPosition I128,
	restingReducing uint64,
	scopeExposures []ScopeExposure,
	quote *ReferenceQuote,
	nowNs uint64,
) (Verdict, error) {
	s, err := g.activeState()
	if err != nil {
		return Verdict{}, err
	}
	newBuf, newCap, scopePtr, scopeLen, err := stageScopeExposures(s.scopes, s.scopesCap, scopeExposures)
	if err != nil {
		return Verdict{}, err
	}
	s.scopes = newBuf
	s.scopesCap = newCap

	hasQuote, cQuote := toCReferenceQuote(quote)
	res := C.risk_go_hierarchical_gate_evaluate(
		s.ptr,
		toCContext(ctx),
		toCNewOrderInput(order),
		toCI128(currentInstrumentPosition),
		C.uint64_t(restingReducing),
		scopePtr,
		scopeLen,
		hasQuote,
		cQuote,
		C.uint64_t(nowNs),
		s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return Verdict{}, errorFromDetail("HierarchicalGate.Evaluate", res.status, s.errDetail)
	}
	return verdictFromC(res.verdict), nil
}

// ConfigEpoch returns the current gate configuration epoch.
func (g *HierarchicalGate) ConfigEpoch() (uint64, error) {
	s, err := g.activeState()
	if err != nil {
		return 0, err
	}
	res := C.risk_go_hierarchical_gate_config_epoch(s.ptr, s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return 0, errorFromDetail("HierarchicalGate.ConfigEpoch", res.status, s.errDetail)
	}
	return uint64(res.value), nil
}

func stageScopeExposures(
	buf *C.risk_scope_exposure_t,
	cap int,
	src []ScopeExposure,
) (*C.risk_scope_exposure_t, int, *C.risk_scope_exposure_t, C.uintptr_t, error) {
	n := len(src)
	if n == 0 {
		return buf, cap, nil, 0, nil
	}
	if n > cap {
		bytes, err := checkedCAllocBytes(n, C.sizeof_risk_scope_exposure_t, "scopes length")
		if err != nil {
			return buf, cap, nil, 0, err
		}
		newPtr := (*C.risk_scope_exposure_t)(C.realloc(unsafe.Pointer(buf), bytes))
		if newPtr == nil {
			return buf, cap, nil, 0, fmt.Errorf("%w: failed to grow C scope exposure buffer", ErrInternalPanic)
		}
		buf = newPtr
		cap = n
	}
	dst := unsafe.Slice(buf, n)
	for i := 0; i < n; i++ {
		e := src[i]
		dst[i] = C.risk_scope_exposure_t{
			scope:             toCScopeKey(e.Scope),
			position_lots:     C.int64_t(e.PositionLots),
			gross_notional:    toCI128(e.GrossNotional),
			net_notional:      toCI128(e.NetNotional),
			has_equity_quanta: boolToU8(e.HasEquityQuanta),
			equity_quanta:     toCI128(e.EquityQuanta),
		}
	}
	return buf, cap, buf, C.uintptr_t(n), nil
}
