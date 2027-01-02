package risk

/*
#include "risk.h"
#include "risk_go_shims.h"
*/
import "C"

// OpenInterestUnit is the unit of the open interest figures of an instrument.
type OpenInterestUnit uint32

const (
	OpenInterestLots     OpenInterestUnit = C.RISK_OPEN_INTEREST_UNIT_LOTS
	OpenInterestNotional OpenInterestUnit = C.RISK_OPEN_INTEREST_UNIT_NOTIONAL
)

// OpenInterestSource is the figure that bounds the orders of an instrument.
type OpenInterestSource uint32

const (
	// OpenInterestConservativeEstimate uses the open interest and the cap of the market.
	OpenInterestConservativeEstimate OpenInterestSource = C.RISK_OPEN_INTEREST_SOURCE_CONSERVATIVE_ESTIMATE
	// OpenInterestAccountCapacity uses the authoritative capacity of the account.
	OpenInterestAccountCapacity OpenInterestSource = C.RISK_OPEN_INTEREST_SOURCE_ACCOUNT_CAPACITY
)

// OpenInterestConfig configures the open interest limit of an instrument.
type OpenInterestConfig struct {
	Unit         OpenInterestUnit
	Source       OpenInterestSource
	MaxDataAgeNs uint64
}

// OpenInterestUsage is the estimated capacity in use, in lots.
type OpenInterestUsage struct {
	RestingLots         U128
	UnconfirmedFillLots U128
}

// SetOpenInterestLimit sets the open interest limit of instrumentID, or removes it when cfg is nil.
func (g *AdmissionGate) SetOpenInterestLimit(instrumentID uint64, cfg *OpenInterestConfig) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	var c C.risk_open_interest_config_t
	if cfg != nil {
		c.unit = C.risk_open_interest_unit_t(cfg.Unit)
		c.source = C.risk_open_interest_source_t(cfg.Source)
		c.max_data_age_ns = C.uint64_t(cfg.MaxDataAgeNs)
	}
	st := C.risk_go_admission_gate_set_open_interest_limit(
		s.ptr, C.uint64_t(instrumentID), boolToU8(cfg != nil), c, s.errDetail,
	)
	return errorFromDetail("AdmissionGate.SetOpenInterestLimit", st, s.errDetail)
}

// UpdateOpenInterest supplies the open interest and the cap of a market. It returns false when the
// data is older than the current one and is ignored.
func (g *AdmissionGate) UpdateOpenInterest(instrumentID uint64, openInterest, limit U128, timestampNs uint64) (bool, error) {
	s, err := g.activeState()
	if err != nil {
		return false, err
	}
	res := C.risk_go_admission_gate_update_open_interest(
		s.ptr, C.uint64_t(instrumentID), toCU128(openInterest), toCU128(limit),
		C.uint64_t(timestampNs), s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return false, errorFromDetail("AdmissionGate.UpdateOpenInterest", res.status, s.errDetail)
	}
	return res.value == 1, nil
}

// UpdateAccountOpenInterestCapacity supplies the authoritative capacity of an account in a market.
// It returns false when the data is older than the current one and is ignored.
func (g *AdmissionGate) UpdateAccountOpenInterestCapacity(accountID, instrumentID uint64, available U128, timestampNs uint64) (bool, error) {
	s, err := g.activeState()
	if err != nil {
		return false, err
	}
	res := C.risk_go_admission_gate_update_account_open_interest_capacity(
		s.ptr, C.uint64_t(accountID), C.uint64_t(instrumentID), toCU128(available),
		C.uint64_t(timestampNs), s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return false, errorFromDetail("AdmissionGate.UpdateAccountOpenInterestCapacity", res.status, s.errDetail)
	}
	return res.value == 1, nil
}

// ClearOpenInterestData discards the data of instrumentID and keeps its unconfirmed fills.
func (g *AdmissionGate) ClearOpenInterestData(instrumentID uint64) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_admission_gate_clear_open_interest_data(s.ptr, C.uint64_t(instrumentID), s.errDetail)
	return errorFromDetail("AdmissionGate.ClearOpenInterestData", st, s.errDetail)
}

// AcknowledgeUntimedOpenInterestFills declares that the current data already includes every fill
// reported through OnFill, which carries no time.
func (g *AdmissionGate) AcknowledgeUntimedOpenInterestFills(instrumentID uint64) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_admission_gate_acknowledge_untimed_open_interest_fills(
		s.ptr, C.uint64_t(instrumentID), s.errDetail,
	)
	return errorFromDetail("AdmissionGate.AcknowledgeUntimedOpenInterestFills", st, s.errDetail)
}

// OpenInterestUsage returns the estimated capacity in use by accountID, or by the whole gate when
// accountID is nil.
func (g *AdmissionGate) OpenInterestUsage(instrumentID uint64, accountID *uint64) (OpenInterestUsage, error) {
	s, err := g.activeState()
	if err != nil {
		return OpenInterestUsage{}, err
	}
	var account C.uint64_t
	if accountID != nil {
		account = C.uint64_t(*accountID)
	}
	res := C.risk_go_admission_gate_open_interest_usage(
		s.ptr, C.uint64_t(instrumentID), boolToU8(accountID != nil), account, s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return OpenInterestUsage{}, errorFromDetail("AdmissionGate.OpenInterestUsage", res.status, s.errDetail)
	}
	return OpenInterestUsage{
		RestingLots:         fromCU128(res.usage.resting_lots),
		UnconfirmedFillLots: fromCU128(res.usage.unconfirmed_fill_lots),
	}, nil
}

// OnFillAt records a fill like OnFill, with the time of the fill, which an open interest limit needs.
func (g *AdmissionGate) OnFillAt(orderID, filledLots uint64, fillCashQuanta, feeQuanta I128, fillTimeNs uint64) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_admission_gate_on_fill_at(
		s.ptr, C.uint64_t(orderID), C.uint64_t(filledLots), toCI128(fillCashQuanta),
		toCI128(feeQuanta), C.uint64_t(fillTimeNs), s.errDetail,
	)
	return errorFromDetail("AdmissionGate.OnFillAt", st, s.errDetail)
}
