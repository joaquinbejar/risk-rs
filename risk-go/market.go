package risk

/*
#include "risk.h"
#include "risk_go_shims.h"
*/
import "C"

import "unsafe"

// ReduceOnlyCauses is one reduce-only cause of a market, or the OR of several.
type ReduceOnlyCauses uint32

const (
	// ReduceOnlyCauseSessionClosed means that the trading session is closed.
	ReduceOnlyCauseSessionClosed ReduceOnlyCauses = C.RISK_REDUCE_ONLY_CAUSE_SESSION_CLOSED
	// ReduceOnlyCauseVenueNotice means that the venue announced a restriction.
	ReduceOnlyCauseVenueNotice ReduceOnlyCauses = C.RISK_REDUCE_ONLY_CAUSE_VENUE_NOTICE
	// ReduceOnlyCauseRulesExpired means that the market rules have expired (read only).
	ReduceOnlyCauseRulesExpired ReduceOnlyCauses = C.RISK_REDUCE_ONLY_CAUSE_RULES_EXPIRED
	// ReduceOnlyCauseHostDefined is any other cause owned by the host.
	ReduceOnlyCauseHostDefined ReduceOnlyCauses = C.RISK_REDUCE_ONLY_CAUSE_HOST_DEFINED
)

// Has reports whether every cause in other is active.
func (c ReduceOnlyCauses) Has(other ReduceOnlyCauses) bool {
	return c&other == other
}

// AccountPosition is the signed position of one account on the queried instrument.
type AccountPosition struct {
	AccountID    uint64
	PositionLots int64
}

// ExposureAddingOrder is a resting order that adds exposure.
type ExposureAddingOrder struct {
	OrderID       uint64
	AccountID     uint64
	RemainingLots uint64
	Side          Side
	PendingCancel bool
}

// SetReduceOnlyCause activates or clears one reduce-only cause of a market.
// Other causes and the kill switch are not touched. ReduceOnlyCauseRulesExpired
// is derived from the expiry and returns ErrInvalidInput.
func (g *HierarchicalGate) SetReduceOnlyCause(instrumentID uint64, cause ReduceOnlyCauses, active bool) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_hierarchical_gate_set_reduce_only_cause(
		s.ptr, C.uint64_t(instrumentID), C.risk_reduce_only_cause_t(cause), boolToU8(active), s.errDetail,
	)
	return errorFromDetail("HierarchicalGate.SetReduceOnlyCause", st, s.errDetail)
}

// SetMarketRulesExpiry sets when the rules of a market expire. From expiresAtNs on
// the market is in reduce-only, without any other call.
func (g *HierarchicalGate) SetMarketRulesExpiry(instrumentID, expiresAtNs uint64) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_hierarchical_gate_set_market_rules_expiry(
		s.ptr, C.uint64_t(instrumentID), 1, C.uint64_t(expiresAtNs), s.errDetail,
	)
	return errorFromDetail("HierarchicalGate.SetMarketRulesExpiry", st, s.errDetail)
}

// ClearMarketRulesExpiry removes the expiry of the rules of a market.
func (g *HierarchicalGate) ClearMarketRulesExpiry(instrumentID uint64) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_hierarchical_gate_set_market_rules_expiry(s.ptr, C.uint64_t(instrumentID), 0, 0, s.errDetail)
	return errorFromDetail("HierarchicalGate.ClearMarketRulesExpiry", st, s.errDetail)
}

// ReduceOnlyCauses returns every cause active on a market at nowNs.
func (g *HierarchicalGate) ReduceOnlyCauses(instrumentID, nowNs uint64) (ReduceOnlyCauses, error) {
	s, err := g.activeState()
	if err != nil {
		return 0, err
	}
	res := C.risk_go_hierarchical_gate_reduce_only_causes(
		s.ptr, C.uint64_t(instrumentID), C.uint64_t(nowNs), s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return 0, errorFromDetail("HierarchicalGate.ReduceOnlyCauses", res.status, s.errDetail)
	}
	return ReduceOnlyCauses(res.value), nil
}

// SetReduceOnlyCause activates or clears one reduce-only cause of a market.
// Other causes and the kill switch are not touched. ReduceOnlyCauseRulesExpired
// is derived from the expiry and returns ErrInvalidInput.
func (g *AdmissionGate) SetReduceOnlyCause(instrumentID uint64, cause ReduceOnlyCauses, active bool) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_admission_gate_set_reduce_only_cause(
		s.ptr, C.uint64_t(instrumentID), C.risk_reduce_only_cause_t(cause), boolToU8(active), s.errDetail,
	)
	return errorFromDetail("AdmissionGate.SetReduceOnlyCause", st, s.errDetail)
}

// SetMarketRulesExpiry sets when the rules of a market expire. From expiresAtNs on
// the market is in reduce-only, without any other call.
func (g *AdmissionGate) SetMarketRulesExpiry(instrumentID, expiresAtNs uint64) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_admission_gate_set_market_rules_expiry(
		s.ptr, C.uint64_t(instrumentID), 1, C.uint64_t(expiresAtNs), s.errDetail,
	)
	return errorFromDetail("AdmissionGate.SetMarketRulesExpiry", st, s.errDetail)
}

// ClearMarketRulesExpiry removes the expiry of the rules of a market.
func (g *AdmissionGate) ClearMarketRulesExpiry(instrumentID uint64) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_admission_gate_set_market_rules_expiry(s.ptr, C.uint64_t(instrumentID), 0, 0, s.errDetail)
	return errorFromDetail("AdmissionGate.ClearMarketRulesExpiry", st, s.errDetail)
}

// ReduceOnlyCauses returns every cause active on a market at nowNs.
func (g *AdmissionGate) ReduceOnlyCauses(instrumentID, nowNs uint64) (ReduceOnlyCauses, error) {
	s, err := g.activeState()
	if err != nil {
		return 0, err
	}
	res := C.risk_go_admission_gate_reduce_only_causes(
		s.ptr, C.uint64_t(instrumentID), C.uint64_t(nowNs), s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return 0, errorFromDetail("AdmissionGate.ReduceOnlyCauses", res.status, s.errDetail)
	}
	return ReduceOnlyCauses(res.value), nil
}

// ExposureAddingOrders returns the resting orders of a market that add exposure, in
// every account, so that the host can cancel them. positions must have one entry for
// each account with resting orders in the market. It allocates the result.
func (g *AdmissionGate) ExposureAddingOrders(
	instrumentID uint64,
	positions []AccountPosition,
) ([]ExposureAddingOrder, error) {
	s, err := g.activeState()
	if err != nil {
		return nil, err
	}
	cPositions := make([]C.risk_account_position_t, len(positions))
	for i, p := range positions {
		cPositions[i].account_id = C.uint64_t(p.AccountID)
		cPositions[i].position_lots = C.int64_t(p.PositionLots)
	}
	buf := make([]C.risk_exposure_adding_order_t, 32)
	for {
		res := C.risk_go_admission_gate_exposure_adding_orders(
			s.ptr,
			C.uint64_t(instrumentID),
			unsafe.SliceData(cPositions),
			C.uintptr_t(len(cPositions)),
			unsafe.SliceData(buf),
			C.uintptr_t(len(buf)),
			s.errDetail,
		)
		if res.status != C.RISK_STATUS_OK {
			return nil, errorFromDetail("AdmissionGate.ExposureAddingOrders", res.status, s.errDetail)
		}
		total := int(res.value)
		if total > len(buf) {
			buf = make([]C.risk_exposure_adding_order_t, total)
			continue
		}
		out := make([]ExposureAddingOrder, total)
		for i := range out {
			out[i] = ExposureAddingOrder{
				OrderID:       uint64(buf[i].order_id),
				AccountID:     uint64(buf[i].account_id),
				RemainingLots: uint64(buf[i].remaining_lots),
				Side:          Side(buf[i].side),
				PendingCancel: buf[i].pending_cancel != 0,
			}
		}
		return out, nil
	}
}
