package risk

/*
#include <stdlib.h>
#include "risk.h"
#include "risk_go_shims.h"
*/
import "C"

import (
	"fmt"
	"unsafe"
)

// Leverage is an exact fraction Num / Den of at least 1, so 2.5 is {5, 2}.
type Leverage struct {
	Num uint64
	Den uint64
}

// AccountLeverage is the leverage that one account chose for one instrument.
type AccountLeverage struct {
	AccountID    uint64
	InstrumentID uint64
	Leverage     Leverage
}

func toCLeverage(l *Leverage) (C.uint8_t, C.risk_leverage_t) {
	if l == nil {
		return 0, C.risk_leverage_t{}
	}
	return 1, C.risk_leverage_t{num: C.uint64_t(l.Num), den: C.uint64_t(l.Den)}
}

// SetLeverage chooses the leverage of accountID on instrumentID, or returns it
// to the tier table when leverage is nil.
//
// The initial margin of positions, resting orders and later candidates becomes
// notional / leverage; the maintenance margin stays on the tiers. The verdict
// carries RejectLeverageAboveMaximum when the tier does not allow the leverage,
// or RejectInsufficientCollateral when the free collateral does not cover the
// new requirement; both keep the previous leverage.
func (g *AdmissionGate) SetLeverage(
	accountID, instrumentID uint64,
	leverage *Leverage,
	snap AccountSnapshot,
	feeModel FeeModelConfig,
	scratch *AdmissionScratch,
) (Verdict, error) {
	s, err := g.activeState()
	if err != nil {
		return Verdict{}, err
	}
	sc, err := scratch.activeState()
	if err != nil {
		return Verdict{}, err
	}
	cSnap, err := sc.stageSnapshot(snap)
	if err != nil {
		return Verdict{}, err
	}
	has, cLev := toCLeverage(leverage)
	res := C.risk_go_admission_gate_set_leverage(
		s.ptr, C.uint64_t(accountID), C.uint64_t(instrumentID), has, cLev, cSnap,
		toCFeeModelConfig(feeModel), s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return Verdict{}, errorFromDetail("AdmissionGate.SetLeverage", res.status, s.errDetail)
	}
	return verdictFromC(res.verdict), nil
}

// RestoreLeverage sets a leverage without checks (nil clears it). Use it only to
// restore saved state or to replay a change that was already accepted.
func (g *AdmissionGate) RestoreLeverage(accountID, instrumentID uint64, leverage *Leverage) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	has, cLev := toCLeverage(leverage)
	status := C.risk_go_admission_gate_restore_leverage(
		s.ptr, C.uint64_t(accountID), C.uint64_t(instrumentID), has, cLev, s.errDetail,
	)
	if status != C.RISK_STATUS_OK {
		return errorFromDetail("AdmissionGate.RestoreLeverage", status, s.errDetail)
	}
	return nil
}

// Leverage returns the leverage that accountID chose for instrumentID; the
// boolean is false when the tier table applies.
func (g *AdmissionGate) Leverage(accountID, instrumentID uint64) (Leverage, bool, error) {
	s, err := g.activeState()
	if err != nil {
		return Leverage{}, false, err
	}
	res := C.risk_go_admission_gate_get_leverage(
		s.ptr, C.uint64_t(accountID), C.uint64_t(instrumentID), s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return Leverage{}, false, errorFromDetail("AdmissionGate.Leverage", res.status, s.errDetail)
	}
	return Leverage{Num: uint64(res.leverage.num), Den: uint64(res.leverage.den)}, res.has_leverage != 0, nil
}

// Leverages returns every chosen leverage, to save the state of the gate.
func (g *AdmissionGate) Leverages() ([]AccountLeverage, error) {
	s, err := g.activeState()
	if err != nil {
		return nil, err
	}
	res := C.risk_go_admission_gate_leverages(s.ptr, nil, 0, s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return nil, errorFromDetail("AdmissionGate.Leverages", res.status, s.errDetail)
	}
	n := int(res.len)
	if n == 0 {
		return nil, nil
	}
	bytes, err := checkedCAllocBytes(n, C.sizeof_risk_account_leverage_t, "leverages length")
	if err != nil {
		return nil, err
	}
	buf := (*C.risk_account_leverage_t)(C.malloc(bytes))
	if buf == nil {
		return nil, fmt.Errorf("%w: failed to allocate C leverages buffer", ErrInternalPanic)
	}
	defer C.free(unsafe.Pointer(buf))
	res = C.risk_go_admission_gate_leverages(s.ptr, buf, C.uintptr_t(n), s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return nil, errorFromDetail("AdmissionGate.Leverages", res.status, s.errDetail)
	}
	out := make([]AccountLeverage, n)
	for i, e := range unsafe.Slice(buf, n) {
		out[i] = AccountLeverage{
			AccountID:    uint64(e.account_id),
			InstrumentID: uint64(e.instrument_id),
			Leverage:     Leverage{Num: uint64(e.leverage.num), Den: uint64(e.leverage.den)},
		}
	}
	return out, nil
}
