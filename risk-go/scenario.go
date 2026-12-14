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

// CheckXM313bReducing evaluates the XM3-13b portfolio risk-reducing condition
// orderCostTerm + bAfter <= bBefore.
func CheckXM313bReducing(orderCostTerm, bBefore, bAfter I128) (bool, error) {
	if err := ensureABIVersion(); err != nil {
		return false, err
	}
	res := C.risk_go_check_xm3_13b_reducing(
		toCI128(orderCostTerm), toCI128(bBefore), toCI128(bAfter),
	)
	if res.status != C.RISK_STATUS_OK {
		return false, errorFromStatelessU8("CheckXM313bReducing", res)
	}
	return res.value != 0, nil
}

type denseScenarioCacheState struct {
	ptr       *C.risk_dense_scenario_cache_t
	errDetail *C.risk_error_detail_t
	bufA      *C.risk_i128_t
	bufACap   int
	bufB      *C.risk_i128_t
	bufBCap   int
	bufC      *C.risk_i128_t
	bufCCap   int
	closed    bool
}

// DenseScenarioCache is a copy-safe wrapper around risk_dense_scenario_cache_t.
type DenseScenarioCache struct {
	state *denseScenarioCacheState
}

// NewDenseScenarioCache creates a DenseScenarioCache from cfg.
func NewDenseScenarioCache(cfg DenseScenarioConfig) (*DenseScenarioCache, error) {
	if err := ensureABIVersion(); err != nil {
		return nil, err
	}
	if cfg.NumScenarios < 0 {
		return nil, fmt.Errorf("%w: negative NumScenarios %d", ErrInvalidConfig, cfg.NumScenarios)
	}

	var gridPtr *C.int32_t
	if len(cfg.GridMovesBps) > 0 {
		if _, err := checkedCAllocBytes(len(cfg.GridMovesBps), C.sizeof_int32_t, "GridMovesBps length"); err != nil {
			return nil, fmt.Errorf("%w: %v", ErrInvalidConfig, err)
		}
		gridPtr = (*C.int32_t)(C.calloc(C.size_t(len(cfg.GridMovesBps)), C.sizeof_int32_t))
		if gridPtr == nil {
			return nil, fmt.Errorf("%w: failed to allocate C grid buffer", ErrInternalPanic)
		}
		defer C.free(unsafe.Pointer(gridPtr))
		dst := unsafe.Slice(gridPtr, len(cfg.GridMovesBps))
		for i, g := range cfg.GridMovesBps {
			dst[i] = C.int32_t(g)
		}
	}

	cCfg := C.risk_dense_scenario_config_t{
		struct_size:            C.uint32_t(C.sizeof_risk_dense_scenario_config_t),
		cash_dp:                C.uint32_t(cfg.CashDp),
		product_scale_k:        C.uint32_t(cfg.ProductScaleK),
		short_option_floor_bps: C.uint32_t(cfg.ShortOptionFloorBps),
		linear_floor_bps:       C.uint32_t(cfg.LinearFloorBps),
		fee_treatment:          C.risk_fee_treatment_t(cfg.FeeTreatment),
		num_scenarios:          C.uintptr_t(cfg.NumScenarios),
		grid_moves_bps:         gridPtr,
		grid_moves_len:         C.uintptr_t(len(cfg.GridMovesBps)),
	}
	res := C.risk_go_dense_scenario_cache_create(cCfg)
	if res.status != C.RISK_STATUS_OK {
		return nil, errorFromDetail("NewDenseScenarioCache", res.status, &res.err_detail)
	}
	errDetail, err := allocErrDetail()
	if err != nil {
		C.risk_dense_scenario_cache_destroy(res.ptr)
		return nil, err
	}
	return &DenseScenarioCache{
		state: &denseScenarioCacheState{
			ptr:       res.ptr,
			errDetail: errDetail,
		},
	}, nil
}

// Close destroys the DenseScenarioCache and its C scratch buffers idempotently.
func (c *DenseScenarioCache) Close() error {
	if c == nil || c.state == nil || c.state.closed {
		return nil
	}
	C.risk_dense_scenario_cache_destroy(c.state.ptr)
	freeErrDetail(c.state.errDetail)
	if c.state.bufA != nil {
		C.free(unsafe.Pointer(c.state.bufA))
	}
	if c.state.bufB != nil {
		C.free(unsafe.Pointer(c.state.bufB))
	}
	if c.state.bufC != nil {
		C.free(unsafe.Pointer(c.state.bufC))
	}
	c.state.ptr = nil
	c.state.errDetail = nil
	c.state.bufA = nil
	c.state.bufACap = 0
	c.state.bufB = nil
	c.state.bufBCap = 0
	c.state.bufC = nil
	c.state.bufCCap = 0
	c.state.closed = true
	return nil
}

func (c *DenseScenarioCache) activeState() (*denseScenarioCacheState, error) {
	if c == nil || c.state == nil || c.state.closed || c.state.ptr == nil {
		return nil, ErrClosed
	}
	return c.state, nil
}

func stageI128Slice(
	buf *C.risk_i128_t,
	cap int,
	src []I128,
) (*C.risk_i128_t, int, *C.risk_i128_t, C.uintptr_t, error) {
	n := len(src)
	if n == 0 {
		return buf, cap, nil, 0, nil
	}
	if n > cap {
		bytes, err := checkedCAllocBytes(n, C.sizeof_risk_i128_t, "scenario slice length")
		if err != nil {
			return buf, cap, nil, 0, err
		}
		newPtr := (*C.risk_i128_t)(C.realloc(unsafe.Pointer(buf), bytes))
		if newPtr == nil {
			return buf, cap, nil, 0, fmt.Errorf("%w: failed to grow C scenario buffer", ErrInternalPanic)
		}
		buf = newPtr
		cap = n
	}
	dst := unsafe.Slice(buf, n)
	for i := 0; i < n; i++ {
		dst[i] = toCI128(src[i])
	}
	return buf, cap, buf, C.uintptr_t(n), nil
}

// Reset zeroes the scenario slab and cached d_adm / floor totals.
func (c *DenseScenarioCache) Reset() error {
	s, err := c.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_dense_scenario_cache_reset(s.ptr, s.errDetail)
	return errorFromDetail("DenseScenarioCache.Reset", st, s.errDetail)
}

// NumScenarios returns the configured number of scenarios S.
func (c *DenseScenarioCache) NumScenarios() (int, error) {
	s, err := c.activeState()
	if err != nil {
		return 0, err
	}
	res := C.risk_go_dense_scenario_cache_num_scenarios(s.ptr, s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return 0, errorFromDetail("DenseScenarioCache.NumScenarios", res.status, s.errDetail)
	}
	return int(res.value), nil
}

// ApplyLegDelta applies an incremental leg delta (oldLeg, newLeg) in O(S).
// Passing nil or empty slice represents None.
func (c *DenseScenarioCache) ApplyLegDelta(oldLeg, newLeg []I128) error {
	s, err := c.activeState()
	if err != nil {
		return err
	}
	newA, capA, oldPtr, oldLen, err := stageI128Slice(s.bufA, s.bufACap, oldLeg)
	if err != nil {
		return err
	}
	s.bufA, s.bufACap = newA, capA

	newB, capB, newPtr, newLen, err := stageI128Slice(s.bufB, s.bufBCap, newLeg)
	if err != nil {
		return err
	}
	s.bufB, s.bufBCap = newB, capB

	st := C.risk_go_dense_scenario_cache_apply_leg_delta(
		s.ptr, oldPtr, oldLen, newPtr, newLen, s.errDetail,
	)
	return errorFromDetail("DenseScenarioCache.ApplyLegDelta", st, s.errDetail)
}

// ApplyOrderDelta incrementally applies an order delta in O(S).
func (c *DenseScenarioCache) ApplyOrderDelta(
	oldOrderLosses []I128,
	oldDAdm I128,
	newOrderLosses []I128,
	newDAdm I128,
) error {
	s, err := c.activeState()
	if err != nil {
		return err
	}
	newA, capA, oldPtr, oldLen, err := stageI128Slice(s.bufA, s.bufACap, oldOrderLosses)
	if err != nil {
		return err
	}
	s.bufA, s.bufACap = newA, capA

	newB, capB, newPtr, newLen, err := stageI128Slice(s.bufB, s.bufBCap, newOrderLosses)
	if err != nil {
		return err
	}
	s.bufB, s.bufBCap = newB, capB

	st := C.risk_go_dense_scenario_cache_apply_order_delta(
		s.ptr, oldPtr, oldLen, toCI128(oldDAdm), newPtr, newLen, toCI128(newDAdm), s.errDetail,
	)
	return errorFromDetail("DenseScenarioCache.ApplyOrderDelta", st, s.errDetail)
}

// SetFloors sets cached short_option_floor and linear_floor totals.
func (c *DenseScenarioCache) SetFloors(shortOptionFloor, linearFloor I128) error {
	s, err := c.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_dense_scenario_cache_set_floors(
		s.ptr, toCI128(shortOptionFloor), toCI128(linearFloor), s.errDetail,
	)
	return errorFromDetail("DenseScenarioCache.SetFloors", st, s.errDetail)
}

// AddFloorDeltas adjusts cached floors by signed deltas.
func (c *DenseScenarioCache) AddFloorDeltas(shortDelta, linearDelta I128) error {
	s, err := c.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_dense_scenario_cache_add_floor_deltas(
		s.ptr, toCI128(shortDelta), toCI128(linearDelta), s.errDetail,
	)
	return errorFromDetail("DenseScenarioCache.AddFloorDeltas", st, s.errDetail)
}

// CurrentB returns the current portfolio B(P, O) in O(S).
func (c *DenseScenarioCache) CurrentB() (I128, error) {
	s, err := c.activeState()
	if err != nil {
		return I128{}, err
	}
	res := C.risk_go_dense_scenario_cache_current_b(s.ptr, s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return I128{}, errorFromDetail("DenseScenarioCache.CurrentB", res.status, s.errDetail)
	}
	return fromCI128(res.value), nil
}

// EvaluateCandidateDelta evaluates projected B(P, O U {cand}) in O(S) without mutating cached state.
func (c *DenseScenarioCache) EvaluateCandidateDelta(
	candOrderLosses []I128,
	candDAdm, candShortFloorDelta, candLinearFloorDelta I128,
) (I128, error) {
	s, err := c.activeState()
	if err != nil {
		return I128{}, err
	}
	newA, capA, candPtr, candLen, err := stageI128Slice(s.bufA, s.bufACap, candOrderLosses)
	if err != nil {
		return I128{}, err
	}
	s.bufA, s.bufACap = newA, capA

	res := C.risk_go_dense_scenario_cache_evaluate_candidate_delta(
		s.ptr,
		candPtr,
		candLen,
		toCI128(candDAdm),
		toCI128(candShortFloorDelta),
		toCI128(candLinearFloorDelta),
		s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return I128{}, errorFromDetail("DenseScenarioCache.EvaluateCandidateDelta", res.status, s.errDetail)
	}
	return fromCI128(res.value), nil
}

// EvaluatePortfolioB atomically evaluates portfolio B(P, O) over flat stride-S leg and order vectors.
func (c *DenseScenarioCache) EvaluatePortfolioB(
	legLossesByScenario []I128,
	orderLossesByScenario []I128,
	orderDAdmTerms []I128,
	shortOptionFloor, linearFloor I128,
) (I128, error) {
	s, err := c.activeState()
	if err != nil {
		return I128{}, err
	}
	newA, capA, legPtr, legLen, err := stageI128Slice(s.bufA, s.bufACap, legLossesByScenario)
	if err != nil {
		return I128{}, err
	}
	s.bufA, s.bufACap = newA, capA

	newB, capB, ordPtr, ordLen, err := stageI128Slice(s.bufB, s.bufBCap, orderLossesByScenario)
	if err != nil {
		return I128{}, err
	}
	s.bufB, s.bufBCap = newB, capB

	newC, capC, dadmPtr, dadmLen, err := stageI128Slice(s.bufC, s.bufCCap, orderDAdmTerms)
	if err != nil {
		return I128{}, err
	}
	s.bufC, s.bufCCap = newC, capC

	res := C.risk_go_dense_scenario_cache_evaluate_portfolio_b(
		s.ptr,
		legPtr, legLen,
		ordPtr, ordLen,
		dadmPtr, dadmLen,
		toCI128(shortOptionFloor),
		toCI128(linearFloor),
		s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return I128{}, errorFromDetail("DenseScenarioCache.EvaluatePortfolioB", res.status, s.errDetail)
	}
	return fromCI128(res.value), nil
}
