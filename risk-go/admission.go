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

// ---- AdmissionScratch ----

type admissionScratchState struct {
	snapshot     *C.risk_account_snapshot_t
	positions    *C.risk_position_entry_t
	positionsCap int
	scopes       *C.risk_scope_exposure_t
	scopesCap    int
	isolated     *C.risk_isolated_margin_t
	isolatedCap  int
	liquidation  *liquidationSource
	closed       bool
}

// AdmissionScratch owns C-allocated staging buffers for AdmissionGate calls so
// steady-state Reserve/Resize/EvaluatePrivileged calls perform 0 Go heap allocations
// and comply with GOEXPERIMENT=cgocheck2.
type AdmissionScratch struct {
	state *admissionScratchState
}

// NewAdmissionScratch allocates C staging buffers for positions and scope exposures.
func NewAdmissionScratch(positionsCap, scopesCap int) (*AdmissionScratch, error) {
	if err := ensureABIVersion(); err != nil {
		return nil, err
	}
	if positionsCap < 0 || scopesCap < 0 {
		return nil, fmt.Errorf("%w: negative AdmissionScratch capacity", ErrInvalidConfig)
	}
	if _, err := checkedCAllocBytes(positionsCap, C.sizeof_risk_position_entry_t, "positions capacity"); err != nil {
		return nil, fmt.Errorf("%w: %v", ErrInvalidConfig, err)
	}
	if _, err := checkedCAllocBytes(scopesCap, C.sizeof_risk_scope_exposure_t, "scopes capacity"); err != nil {
		return nil, fmt.Errorf("%w: %v", ErrInvalidConfig, err)
	}
	snap := (*C.risk_account_snapshot_t)(C.calloc(1, C.sizeof_risk_account_snapshot_t))
	if snap == nil {
		return nil, fmt.Errorf("%w: failed to allocate C snapshot buffer", ErrInternalPanic)
	}
	var pos *C.risk_position_entry_t
	if positionsCap > 0 {
		pos = (*C.risk_position_entry_t)(C.calloc(C.size_t(positionsCap), C.sizeof_risk_position_entry_t))
		if pos == nil {
			C.free(unsafe.Pointer(snap))
			return nil, fmt.Errorf("%w: failed to allocate C positions buffer", ErrInternalPanic)
		}
	}
	var scopes *C.risk_scope_exposure_t
	if scopesCap > 0 {
		scopes = (*C.risk_scope_exposure_t)(C.calloc(C.size_t(scopesCap), C.sizeof_risk_scope_exposure_t))
		if scopes == nil {
			C.free(unsafe.Pointer(snap))
			if pos != nil {
				C.free(unsafe.Pointer(pos))
			}
			return nil, fmt.Errorf("%w: failed to allocate C scopes buffer", ErrInternalPanic)
		}
	}
	return &AdmissionScratch{
		state: &admissionScratchState{
			snapshot:     snap,
			positions:    pos,
			positionsCap: positionsCap,
			scopes:       scopes,
			scopesCap:    scopesCap,
		},
	}, nil
}

// Close frees all C-allocated buffers owned by the scratch handle idempotently.
func (s *AdmissionScratch) Close() error {
	if s == nil || s.state == nil || s.state.closed {
		return nil
	}
	if s.state.snapshot != nil {
		C.free(unsafe.Pointer(s.state.snapshot))
	}
	if s.state.positions != nil {
		C.free(unsafe.Pointer(s.state.positions))
	}
	if s.state.scopes != nil {
		C.free(unsafe.Pointer(s.state.scopes))
	}
	if s.state.isolated != nil {
		C.free(unsafe.Pointer(s.state.isolated))
	}
	if s.state.liquidation != nil {
		s.state.liquidation.free()
		s.state.liquidation = nil
	}
	s.state.isolated = nil
	s.state.isolatedCap = 0
	s.state.snapshot = nil
	s.state.positions = nil
	s.state.positionsCap = 0
	s.state.scopes = nil
	s.state.scopesCap = 0
	s.state.closed = true
	return nil
}

func (s *AdmissionScratch) activeState() (*admissionScratchState, error) {
	if s == nil || s.state == nil || s.state.closed || s.state.snapshot == nil {
		return nil, ErrClosed
	}
	return s.state, nil
}

// PositionsCapacity returns the current C-allocated capacity for position entries.
func (s *AdmissionScratch) PositionsCapacity() (int, error) {
	st, err := s.activeState()
	if err != nil {
		return 0, err
	}
	return st.positionsCap, nil
}

// ScopesCapacity returns the current C-allocated capacity for scope exposure entries.
func (s *AdmissionScratch) ScopesCapacity() (int, error) {
	st, err := s.activeState()
	if err != nil {
		return 0, err
	}
	return st.scopesCap, nil
}

func maxAdmissionScratchCapacities() (positionsMax, scopesMax int) {
	return int(maxSafeCAllocBytes / C.sizeof_risk_position_entry_t),
		int(maxSafeCAllocBytes / C.sizeof_risk_scope_exposure_t)
}

// EnsureCapacity pre-grows the C-allocated buffers to at least positionsCap and scopesCap.
func (s *AdmissionScratch) EnsureCapacity(positionsCap, scopesCap int) error {
	st, err := s.activeState()
	if err != nil {
		return err
	}
	posBytes, err := checkedCAllocBytes(positionsCap, C.sizeof_risk_position_entry_t, "positions capacity")
	if err != nil {
		return err
	}
	scopeBytes, err := checkedCAllocBytes(scopesCap, C.sizeof_risk_scope_exposure_t, "scopes capacity")
	if err != nil {
		return err
	}
	if positionsCap > st.positionsCap {
		newPtr := (*C.risk_position_entry_t)(C.realloc(unsafe.Pointer(st.positions), posBytes))
		if newPtr == nil {
			return fmt.Errorf("%w: failed to grow C positions buffer", ErrInternalPanic)
		}
		st.positions = newPtr
		st.positionsCap = positionsCap
	}
	if scopesCap > st.scopesCap {
		newPtr := (*C.risk_scope_exposure_t)(C.realloc(unsafe.Pointer(st.scopes), scopeBytes))
		if newPtr == nil {
			return fmt.Errorf("%w: failed to grow C scopes buffer", ErrInternalPanic)
		}
		st.scopes = newPtr
		st.scopesCap = scopesCap
	}
	return nil
}

func (st *admissionScratchState) stageSnapshot(snap AccountSnapshot) (*C.risk_account_snapshot_t, error) {
	n := len(snap.Positions)
	var posPtr *C.risk_position_entry_t
	if n > 0 {
		if n > st.positionsCap {
			bytes, err := checkedCAllocBytes(n, C.sizeof_risk_position_entry_t, "positions length")
			if err != nil {
				return nil, err
			}
			newPtr := (*C.risk_position_entry_t)(C.realloc(unsafe.Pointer(st.positions), bytes))
			if newPtr == nil {
				return nil, fmt.Errorf("%w: failed to grow C positions buffer", ErrInternalPanic)
			}
			st.positions = newPtr
			st.positionsCap = n
		}
		dst := unsafe.Slice(st.positions, n)
		for i := 0; i < n; i++ {
			dst[i] = toCPositionEntry(&snap.Positions[i])
		}
		posPtr = st.positions
	}
	isolatedPtr, err := st.stageIsolated(snap.Isolated)
	if err != nil {
		return nil, err
	}
	*st.snapshot = C.risk_account_snapshot_t{
		struct_size:           C.uint32_t(C.sizeof_risk_account_snapshot_t),
		has_positions_version: boolToU8(snap.HasPositionsVersion),
		positions_version:     C.uint64_t(snap.PositionsVersion),
		cash_quanta:           toCI128(snap.CashQuanta),
		collateral_quanta:     toCI128(snap.CollateralQuanta),
		base_quanta:           toCI128(snap.BaseQuanta),
		positions:             posPtr,
		positions_len:         C.uintptr_t(n),
		pool_id:               C.uint64_t(snap.PoolID),
		isolated:              isolatedPtr,
		isolated_len:          C.uintptr_t(len(snap.Isolated)),
	}
	if err := st.stageLiquidation(snap.LiquidationPrice); err != nil {
		return nil, err
	}
	return st.snapshot, nil
}

func (st *admissionScratchState) stageScopes(scopes []ScopeExposure) (*C.risk_scope_exposure_t, C.uintptr_t, error) {
	newBuf, newCap, ptr, n, err := stageScopeExposures(st.scopes, st.scopesCap, scopes)
	if err != nil {
		return nil, 0, err
	}
	st.scopes = newBuf
	st.scopesCap = newCap
	return ptr, n, nil
}

// ---- PrivilegedCap & AdmissionGate ----

type privilegedCapState struct {
	ptr    *C.risk_privileged_cap_t
	closed bool
}

// PrivilegedCap is an uncloneable, copy-safe capability handle authorizing
// AdmissionGate.EvaluatePrivileged. It may be closed before or after its owning AdmissionGate.
type PrivilegedCap struct {
	state *privilegedCapState
}

// Close destroys the PrivilegedCap handle idempotently.
func (c *PrivilegedCap) Close() error {
	if c == nil || c.state == nil || c.state.closed {
		return nil
	}
	C.risk_privileged_cap_destroy(c.state.ptr)
	c.state.ptr = nil
	c.state.closed = true
	return nil
}

func (c *PrivilegedCap) activeState() (*privilegedCapState, error) {
	if c == nil || c.state == nil || c.state.closed || c.state.ptr == nil {
		return nil, ErrClosed
	}
	return c.state, nil
}

type admissionGateState struct {
	ptr          *C.risk_admission_gate_t
	errDetail    *C.risk_error_detail_t
	reconcile    *C.risk_scope_order_count_t
	reconcileCap int
	closed       bool
}

// AdmissionGate is a copy-safe wrapper around risk_admission_gate_t.
type AdmissionGate struct {
	state *admissionGateState
}

// NewAdmissionGate creates an AdmissionGate and optional PrivilegedCap (when cfg.EnablePrivilegedCap is true).
func NewAdmissionGate(cfg AdmissionGateConfig, tiers []LinearTier) (*AdmissionGate, *PrivilegedCap, error) {
	cCfg, err := admissionConfigToC(cfg)
	if err != nil {
		return nil, nil, err
	}

	var tiersPtr *C.risk_linear_tier_t
	if len(tiers) > 0 {
		if _, err := checkedCAllocBytes(len(tiers), C.sizeof_risk_linear_tier_t, "tiers length"); err != nil {
			return nil, nil, fmt.Errorf("%w: %v", ErrInvalidConfig, err)
		}
		tiersPtr = (*C.risk_linear_tier_t)(C.calloc(C.size_t(len(tiers)), C.sizeof_risk_linear_tier_t))
		if tiersPtr == nil {
			return nil, nil, fmt.Errorf("%w: failed to allocate C tiers buffer", ErrInternalPanic)
		}
		defer C.free(unsafe.Pointer(tiersPtr))
		dst := unsafe.Slice(tiersPtr, len(tiers))
		for i, t := range tiers {
			dst[i] = C.risk_linear_tier_t{
				floor_notional: toCU128(t.FloorNotional),
				im_bps:         C.uint32_t(t.ImBps),
				mm_bps:         C.uint32_t(t.MmBps),
			}
		}
	}

	res := C.risk_go_admission_gate_create(cCfg, tiersPtr, C.uintptr_t(len(tiers)))
	return admissionGateFromResult("NewAdmissionGate", &res)
}

// NewAdmissionGateRational creates an AdmissionGate like NewAdmissionGate, from
// tiers with exact fractional rates.
func NewAdmissionGateRational(cfg AdmissionGateConfig, tiers []RationalTier) (*AdmissionGate, *PrivilegedCap, error) {
	cCfg, err := admissionConfigToC(cfg)
	if err != nil {
		return nil, nil, err
	}

	var tiersPtr *C.risk_rational_tier_t
	if len(tiers) > 0 {
		if _, err := checkedCAllocBytes(len(tiers), C.sizeof_risk_rational_tier_t, "tiers length"); err != nil {
			return nil, nil, fmt.Errorf("%w: %v", ErrInvalidConfig, err)
		}
		tiersPtr = (*C.risk_rational_tier_t)(C.calloc(C.size_t(len(tiers)), C.sizeof_risk_rational_tier_t))
		if tiersPtr == nil {
			return nil, nil, fmt.Errorf("%w: failed to allocate C tiers buffer", ErrInternalPanic)
		}
		defer C.free(unsafe.Pointer(tiersPtr))
		dst := unsafe.Slice(tiersPtr, len(tiers))
		for i, t := range tiers {
			dst[i] = C.risk_rational_tier_t{
				floor_notional: toCU128(t.FloorNotional),
				im_num:         C.uint64_t(t.ImNum),
				im_den:         C.uint64_t(t.ImDen),
				mm_num:         C.uint64_t(t.MmNum),
				mm_den:         C.uint64_t(t.MmDen),
			}
		}
	}

	res := C.risk_go_admission_gate_create_rational(cCfg, tiersPtr, C.uintptr_t(len(tiers)))
	return admissionGateFromResult("NewAdmissionGateRational", &res)
}

// RationalTierFromLeverage builds the exact rates of a tier from its maximum
// leverage (leverageNum / leverageDen, at least 1) and the fraction of the
// initial rate required as maintenance. Leverage 15/1 and fraction 1/2 give
// 1/15 and 1/30.
func RationalTierFromLeverage(
	floorNotional U128,
	leverageNum, leverageDen uint64,
	maintenanceFractionNum, maintenanceFractionDen uint64,
) (RationalTier, error) {
	if err := ensureABIVersion(); err != nil {
		return RationalTier{}, err
	}
	res := C.risk_go_rational_tier_from_leverage(
		toCU128(floorNotional),
		C.uint64_t(leverageNum), C.uint64_t(leverageDen),
		C.uint64_t(maintenanceFractionNum), C.uint64_t(maintenanceFractionDen),
	)
	if res.status != C.RISK_STATUS_OK {
		return RationalTier{}, errorFromDetail("RationalTierFromLeverage", res.status, &res.err_detail)
	}
	return RationalTier{
		FloorNotional: floorNotional,
		ImNum:         uint64(res.tier.im_num),
		ImDen:         uint64(res.tier.im_den),
		MmNum:         uint64(res.tier.mm_num),
		MmDen:         uint64(res.tier.mm_den),
	}, nil
}

func admissionConfigToC(cfg AdmissionGateConfig) (C.risk_admission_gate_config_t, error) {
	if err := ensureABIVersion(); err != nil {
		return C.risk_admission_gate_config_t{}, err
	}
	if cfg.AccountsCapacity < 0 || cfg.LinesCapacity < 0 ||
		cfg.OrdersCapacity < 0 || cfg.PendingHoldsCapacity < 0 {
		return C.risk_admission_gate_config_t{}, fmt.Errorf("%w: negative capacity in AdmissionGateConfig", ErrInvalidConfig)
	}
	return C.risk_admission_gate_config_t{
		struct_size:                C.uint32_t(C.sizeof_risk_admission_gate_config_t),
		fill_subset_semantics:      C.risk_fill_subset_semantics_t(cfg.FillSubsetSemantics),
		fee_treatment:              C.risk_fee_treatment_t(cfg.FeeTreatment),
		option_buyback_policy:      C.risk_option_buyback_policy_t(cfg.OptionBuybackPolicy),
		strict_cash_default_policy: C.risk_strict_cash_default_policy_t(cfg.StrictCashDefaultPolicy),
		enable_privileged_cap:      boolToU8(cfg.EnablePrivilegedCap),
		has_logical_gate_id:        boolToU8(cfg.HasLogicalGateID),
		logical_gate_id:            C.uint64_t(cfg.LogicalGateID),
		cash_quantum:               toCU128(cfg.CashQuantum),
		accounts_capacity:          C.uintptr_t(cfg.AccountsCapacity),
		lines_capacity:             C.uintptr_t(cfg.LinesCapacity),
		orders_capacity:            C.uintptr_t(cfg.OrdersCapacity),
		pending_holds_capacity:     C.uintptr_t(cfg.PendingHoldsCapacity),
	}, nil
}

func admissionGateFromResult(op string, res *C.risk_go_create_admission_res_t) (*AdmissionGate, *PrivilegedCap, error) {
	if res.status != C.RISK_STATUS_OK {
		return nil, nil, errorFromDetail(op, res.status, &res.err_detail)
	}
	errDetail, err := allocErrDetail()
	if err != nil {
		C.risk_admission_gate_destroy(res.gate)
		C.risk_privileged_cap_destroy(res.cap)
		return nil, nil, err
	}

	gate := &AdmissionGate{
		state: &admissionGateState{
			ptr:       res.gate,
			errDetail: errDetail,
		},
	}
	var privCap *PrivilegedCap
	if res.cap != nil {
		privCap = &PrivilegedCap{
			state: &privilegedCapState{
				ptr: res.cap,
			},
		}
	}
	return gate, privCap, nil
}

// Close destroys the AdmissionGate, rolling back any unsettled holds, idempotently.
func (g *AdmissionGate) Close() error {
	if g == nil || g.state == nil || g.state.closed {
		return nil
	}
	C.risk_admission_gate_destroy(g.state.ptr)
	freeErrDetail(g.state.errDetail)
	if g.state.reconcile != nil {
		C.free(unsafe.Pointer(g.state.reconcile))
	}
	g.state.ptr = nil
	g.state.errDetail = nil
	g.state.reconcile = nil
	g.state.reconcileCap = 0
	g.state.closed = true
	return nil
}

func (g *AdmissionGate) activeState() (*admissionGateState, error) {
	if g == nil || g.state == nil || g.state.closed || g.state.ptr == nil {
		return nil, ErrClosed
	}
	return g.state, nil
}

// GateID returns the process-local unique gate_id of this AdmissionGate.
func (g *AdmissionGate) GateID() (uint64, error) {
	s, err := g.activeState()
	if err != nil {
		return 0, err
	}
	res := C.risk_go_admission_gate_id(s.ptr, s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return 0, errorFromDetail("AdmissionGate.GateID", res.status, s.errDetail)
	}
	return uint64(res.value), nil
}

// ActiveHolds returns the number of currently unsettled holds in the hold table.
func (g *AdmissionGate) ActiveHolds() (int, error) {
	s, err := g.activeState()
	if err != nil {
		return 0, err
	}
	res := C.risk_go_admission_gate_active_holds(s.ptr, s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return 0, errorFromDetail("AdmissionGate.ActiveHolds", res.status, s.errDetail)
	}
	return int(res.value), nil
}

// SetScopeLimits sets hierarchical limits for scope on the gate's embedded hierarchy.
func (g *AdmissionGate) SetScopeLimits(scope ScopeKey, limits ScopeLimits) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_admission_gate_set_scope_limits(
		s.ptr, toCScopeKey(scope), toCScopeLimits(limits), s.errDetail,
	)
	return errorFromDetail("AdmissionGate.SetScopeLimits", st, s.errDetail)
}

// SetScopeMode sets only the kill-switch mode for scope, preserving existing limits.
func (g *AdmissionGate) SetScopeMode(scope ScopeKey, mode KillSwitchMode) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_admission_gate_set_scope_mode(
		s.ptr, toCScopeKey(scope), C.risk_kill_switch_mode_t(mode), s.errDetail,
	)
	return errorFromDetail("AdmissionGate.SetScopeMode", st, s.errDetail)
}

// PreRegister pre-registers (account, scope_chain) entries for zero-alloc hot paths.
func (g *AdmissionGate) PreRegister(ctx Context) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_admission_gate_pre_register(s.ptr, toCContext(ctx), s.errDetail)
	return errorFromDetail("AdmissionGate.PreRegister", st, s.errDetail)
}

// UpdateMark updates the gate's observed mark and index prices for instrumentID.
func (g *AdmissionGate) UpdateMark(instrumentID uint64, markPriceTicks, indexPriceTicks U128) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_admission_gate_update_mark(
		s.ptr, C.uint64_t(instrumentID), toCU128(markPriceTicks), toCU128(indexPriceTicks), s.errDetail,
	)
	return errorFromDetail("AdmissionGate.UpdateMark", st, s.errDetail)
}

// Reserve evaluates and reserves collateral and risk limits for a candidate new order.
func (g *AdmissionGate) Reserve(
	ctx Context,
	order NewOrderInput,
	snap AccountSnapshot,
	scopeExposures []ScopeExposure,
	feeModel FeeModelConfig,
	quote *ReferenceQuote,
	nowNs uint64,
	scratch *AdmissionScratch,
) (HoldResult, error) {
	s, err := g.activeState()
	if err != nil {
		return HoldResult{}, err
	}
	sc, err := scratch.activeState()
	if err != nil {
		return HoldResult{}, err
	}
	cSnap, err := sc.stageSnapshot(snap)
	if err != nil {
		return HoldResult{}, err
	}
	scopePtr, scopeLen, err := sc.stageScopes(scopeExposures)
	if err != nil {
		return HoldResult{}, err
	}
	hasQuote, cQuote := toCReferenceQuote(quote)
	res := C.risk_go_admission_gate_reserve(
		s.ptr,
		toCContext(ctx),
		toCNewOrderInput(order),
		cSnap,
		scopePtr,
		scopeLen,
		toCFeeModelConfig(feeModel),
		hasQuote,
		cQuote,
		C.uint64_t(nowNs),
		s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return HoldResult{}, errorFromDetail("AdmissionGate.Reserve", res.status, s.errDetail)
	}
	return holdResultFromC(res.result), nil
}

// Resize evaluates an in-flight replace/resize from oldShape to newShape on live orderID.
func (g *AdmissionGate) Resize(
	ctx Context,
	orderID uint64,
	oldShape OrderShape,
	newShape OrderShape,
	snap AccountSnapshot,
	scopeExposures []ScopeExposure,
	feeModel FeeModelConfig,
	quote *ReferenceQuote,
	nowNs uint64,
	scratch *AdmissionScratch,
) (HoldResult, error) {
	s, err := g.activeState()
	if err != nil {
		return HoldResult{}, err
	}
	sc, err := scratch.activeState()
	if err != nil {
		return HoldResult{}, err
	}
	cSnap, err := sc.stageSnapshot(snap)
	if err != nil {
		return HoldResult{}, err
	}
	scopePtr, scopeLen, err := sc.stageScopes(scopeExposures)
	if err != nil {
		return HoldResult{}, err
	}
	hasQuote, cQuote := toCReferenceQuote(quote)
	res := C.risk_go_admission_gate_resize(
		s.ptr,
		toCContext(ctx),
		C.uint64_t(orderID),
		toCOrderShape(oldShape),
		toCOrderShape(newShape),
		cSnap,
		scopePtr,
		scopeLen,
		toCFeeModelConfig(feeModel),
		hasQuote,
		cQuote,
		C.uint64_t(nowNs),
		s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return HoldResult{}, errorFromDetail("AdmissionGate.Resize", res.status, s.errDetail)
	}
	return holdResultFromC(res.result), nil
}

// Commit commits an unsettled hold identified by token under orderID.
func (g *AdmissionGate) Commit(token HoldToken, orderID uint64) (CommitOutcome, error) {
	s, err := g.activeState()
	if err != nil {
		return 0, err
	}
	cTok := C.risk_hold_token_t{
		gate_id:   C.uint64_t(token.GateID),
		raw_token: C.uint64_t(token.RawToken),
	}
	res := C.risk_go_admission_gate_commit(s.ptr, cTok, C.uint64_t(orderID), s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return 0, errorFromDetail("AdmissionGate.Commit", res.status, s.errDetail)
	}
	return CommitOutcome(res.outcome), nil
}

// Rollback rolls back an unsettled hold identified by token.
func (g *AdmissionGate) Rollback(token HoldToken) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	cTok := C.risk_hold_token_t{
		gate_id:   C.uint64_t(token.GateID),
		raw_token: C.uint64_t(token.RawToken),
	}
	st := C.risk_go_admission_gate_rollback(s.ptr, cTok, s.errDetail)
	return errorFromDetail("AdmissionGate.Rollback", st, s.errDetail)
}

// RollbackReplayToken rolls back via a durable ReplayToken.
func (g *AdmissionGate) RollbackReplayToken(token ReplayToken) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	cTok := C.risk_replay_token_t{
		has_logical_gate_id: boolToU8(token.HasLogicalGateID),
		logical_gate_id:     C.uint64_t(token.LogicalGateID),
		raw_token:           C.uint64_t(token.RawToken),
	}
	st := C.risk_go_admission_gate_rollback_replay_token(s.ptr, cTok, s.errDetail)
	return errorFromDetail("AdmissionGate.RollbackReplayToken", st, s.errDetail)
}

// RebindReplayToken binds a durable ReplayToken to this gate's process-local GateID.
func (g *AdmissionGate) RebindReplayToken(token ReplayToken) (HoldToken, error) {
	s, err := g.activeState()
	if err != nil {
		return HoldToken{}, err
	}
	cTok := C.risk_replay_token_t{
		has_logical_gate_id: boolToU8(token.HasLogicalGateID),
		logical_gate_id:     C.uint64_t(token.LogicalGateID),
		raw_token:           C.uint64_t(token.RawToken),
	}
	res := C.risk_go_admission_gate_rebind_replay_token(s.ptr, cTok, s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return HoldToken{}, errorFromDetail("AdmissionGate.RebindReplayToken", res.status, s.errDetail)
	}
	return HoldToken{
		GateID:   uint64(res.token.gate_id),
		RawToken: uint64(res.token.raw_token),
	}, nil
}

// RollbackReplayedToken rolls back via an unbound rawToken (only valid when HasLogicalGateID == false).
func (g *AdmissionGate) RollbackReplayedToken(rawToken uint64) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_admission_gate_rollback_replayed_token(s.ptr, C.uint64_t(rawToken), s.errDetail)
	return errorFromDetail("AdmissionGate.RollbackReplayedToken", st, s.errDetail)
}

// MarkPendingCancel marks a committed resting order as PendingCancel while preserving reserves until Release.
func (g *AdmissionGate) MarkPendingCancel(orderID uint64) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_admission_gate_mark_pending_cancel(s.ptr, C.uint64_t(orderID), s.errDetail)
	return errorFromDetail("AdmissionGate.MarkPendingCancel", st, s.errDetail)
}

// OnFill records a partial or full fill against committed resting orderID.
func (g *AdmissionGate) OnFill(orderID uint64, filledLots uint64, fillCashQuanta, feeQuanta I128) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_admission_gate_on_fill(
		s.ptr,
		C.uint64_t(orderID),
		C.uint64_t(filledLots),
		toCI128(fillCashQuanta),
		toCI128(feeQuanta),
		s.errDetail,
	)
	return errorFromDetail("AdmissionGate.OnFill", st, s.errDetail)
}

// Release releases a terminal resting order and zeroes its remaining reserves.
func (g *AdmissionGate) Release(orderID uint64) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_admission_gate_release(s.ptr, C.uint64_t(orderID), s.errDetail)
	return errorFromDetail("AdmissionGate.Release", st, s.errDetail)
}

// ReconcileScopeOrders reconciles admission-owned open-order counts against hostCounts.
func (g *AdmissionGate) ReconcileScopeOrders(hostCounts []ScopeOrderCount) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	n := len(hostCounts)
	var ptr *C.risk_scope_order_count_t
	if n > 0 {
		if n > s.reconcileCap {
			bytes, err := checkedCAllocBytes(n, C.sizeof_risk_scope_order_count_t, "reconcile hostCounts length")
			if err != nil {
				return err
			}
			newPtr := (*C.risk_scope_order_count_t)(C.realloc(unsafe.Pointer(s.reconcile), bytes))
			if newPtr == nil {
				return fmt.Errorf("%w: failed to grow C reconcile buffer", ErrInternalPanic)
			}
			s.reconcile = newPtr
			s.reconcileCap = n
		}
		dst := unsafe.Slice(s.reconcile, n)
		for i := 0; i < n; i++ {
			dst[i] = C.risk_scope_order_count_t{
				scope: toCScopeKey(hostCounts[i].Scope),
				count: C.uint32_t(hostCounts[i].Count),
			}
		}
		ptr = s.reconcile
	}
	st := C.risk_go_admission_gate_reconcile_scope_orders(s.ptr, ptr, C.uintptr_t(n), s.errDetail)
	return errorFromDetail("AdmissionGate.ReconcileScopeOrders", st, s.errDetail)
}

// EvaluatePrivileged evaluates a privileged closeout / ADL / intervention order authorized by cap.
func (g *AdmissionGate) EvaluatePrivileged(
	cap *PrivilegedCap,
	origin PrivilegedOrigin,
	ctx Context,
	order NewOrderInput,
	snap AccountSnapshot,
	feeModel FeeModelConfig,
	scratch *AdmissionScratch,
) (HoldResult, error) {
	s, err := g.activeState()
	if err != nil {
		return HoldResult{}, err
	}
	cs, err := cap.activeState()
	if err != nil {
		return HoldResult{}, err
	}
	sc, err := scratch.activeState()
	if err != nil {
		return HoldResult{}, err
	}
	cSnap, err := sc.stageSnapshot(snap)
	if err != nil {
		return HoldResult{}, err
	}
	res := C.risk_go_admission_gate_evaluate_privileged(
		s.ptr,
		cs.ptr,
		C.risk_privileged_origin_t(origin),
		toCContext(ctx),
		toCNewOrderInput(order),
		cSnap,
		toCFeeModelConfig(feeModel),
		s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return HoldResult{}, errorFromDetail("AdmissionGate.EvaluatePrivileged", res.status, s.errDetail)
	}
	return holdResultFromC(res.result), nil
}

// AccountReserved returns total currently reserved (cash, base) for accountID.
func (g *AdmissionGate) AccountReserved(accountID uint64) (I128, U128, error) {
	s, err := g.activeState()
	if err != nil {
		return I128{}, U128{}, err
	}
	res := C.risk_go_admission_gate_account_reserved(s.ptr, C.uint64_t(accountID), s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return I128{}, U128{}, errorFromDetail("AdmissionGate.AccountReserved", res.status, s.errDetail)
	}
	return fromCI128(res.cash), fromCU128(res.base), nil
}

// ScopeOpenOrders returns the committed open-order count recorded in the gate's ScopeOrderLedger.
func (g *AdmissionGate) ScopeOpenOrders(scope ScopeKey) (uint32, error) {
	s, err := g.activeState()
	if err != nil {
		return 0, err
	}
	res := C.risk_go_admission_gate_scope_open_orders(s.ptr, toCScopeKey(scope), s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return 0, errorFromDetail("AdmissionGate.ScopeOpenOrders", res.status, s.errDetail)
	}
	return uint32(res.value), nil
}
