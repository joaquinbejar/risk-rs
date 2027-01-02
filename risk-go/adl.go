package risk

/*
#cgo pkg-config: risk_ffi
#include <stdlib.h>
#include "risk.h"
#include "risk_go_adl_shims.h"
*/
import "C"

// AdlFormula is the formula of the auto-deleveraging (ADL) exposure indicator.
type AdlFormula uint32

const (
	// AdlMarkToEntry is (mark / entry) * (notional / account value), for long positions only: the
	// index that a venue publishes. A short gives AdlNotDefined.
	AdlMarkToEntry AdlFormula = C.RISK_ADL_FORMULA_MARK_TO_ENTRY
	// AdlProfitToEntry is (profit / entry notional) * (notional / account value), for both sides.
	// It is not official and no venue has confirmed it.
	AdlProfitToEntry AdlFormula = C.RISK_ADL_FORMULA_PROFIT_TO_ENTRY
)

// AdlIndicatorKind is the kind of an AdlIndicator.
type AdlIndicatorKind uint32

const (
	// AdlFlat means that there is no position.
	AdlFlat AdlIndicatorKind = C.RISK_ADL_FLAT
	// AdlZeroEntryPrice means that the basis is zero.
	AdlZeroEntryPrice AdlIndicatorKind = C.RISK_ADL_ZERO_ENTRY_PRICE
	// AdlNotDefined means that the formula does not cover the side of the position.
	AdlNotDefined AdlIndicatorKind = C.RISK_ADL_NOT_DEFINED
	// AdlNotInProfit means that the position has no profit at the mark price.
	AdlNotInProfit AdlIndicatorKind = C.RISK_ADL_NOT_IN_PROFIT
	// AdlNonPositiveAccountValue means that the account value is zero or negative.
	AdlNonPositiveAccountValue AdlIndicatorKind = C.RISK_ADL_NON_POSITIVE_ACCOUNT_VALUE
	// AdlIndex means that there is an exact index.
	AdlIndex AdlIndicatorKind = C.RISK_ADL_INDEX
)

// AdlIndicator is an exposure indicator, not a probability: the place in the queue of the venue
// also depends on other accounts.
//
// With AdlIndex the exact index is (PriceNum / PriceDen) * (LeverageNum / LeverageDen). With any
// other kind the four fields are zero.
type AdlIndicator struct {
	Kind        AdlIndicatorKind
	PriceNum    U128
	PriceDen    U128
	LeverageNum U128
	LeverageDen U128
}

// AdlThresholds raises an alert when index >= Raise and re-arms it when index <= Clear. Both are
// fractions, and Clear must be below Raise.
type AdlThresholds struct {
	RaiseNum uint64
	RaiseDen uint64
	ClearNum uint64
	ClearDen uint64
}

// AdlMonitorConfig holds the parameters of an AdlMonitor.
type AdlMonitorConfig struct {
	Formula    AdlFormula
	Thresholds AdlThresholds
	// MaxRaised is the largest number of alerts raised at the same time. The number of open
	// positions is always enough.
	MaxRaised uint32
}

// AdlExposure is one position next to the equity that backs it.
type AdlExposure struct {
	AccountID uint64
	// PoolID is the collateral pool of the instrument (0 is the default pool).
	PoolID uint64
	// Position has zero lots once it is closed. BasisQuanta must be the entry notional without
	// fees, funding, or realized profit.
	Position PositionEntry
	// AccountValueQuanta is the equity of the pool in cross margin, or of an isolated position.
	AccountValueQuanta I128
}

// AdlUpdate is the result of one observation.
type AdlUpdate struct {
	Indicator AdlIndicator
	// Raised is the state of the alert after the observation.
	Raised bool
	// Alert is true only in the observation that raises the alert.
	Alert bool
}

// AdlRaisedPosition is a position whose alert is raised.
type AdlRaisedPosition struct {
	AccountID    uint64
	PoolID       uint64
	InstrumentID uint64
	// Side is SideBuy for a long and SideSell for a short.
	Side Side
}

func (t AdlThresholds) toC() C.risk_adl_thresholds_t {
	return C.risk_adl_thresholds_t{
		raise_num: C.uint64_t(t.RaiseNum),
		raise_den: C.uint64_t(t.RaiseDen),
		clear_num: C.uint64_t(t.ClearNum),
		clear_den: C.uint64_t(t.ClearDen),
	}
}

func adlIndicatorFromC(v *C.risk_adl_indicator_t) AdlIndicator {
	return AdlIndicator{
		Kind:        AdlIndicatorKind(v.kind),
		PriceNum:    fromCU128(v.price_num),
		PriceDen:    fromCU128(v.price_den),
		LeverageNum: fromCU128(v.leverage_num),
		LeverageDen: fromCU128(v.leverage_den),
	}
}

// ComputeAdlIndicator computes the indicator of one position without any state. The position and
// the account value follow AdlExposure.
func ComputeAdlIndicator(formula AdlFormula, position PositionEntry, accountValueQuanta I128) (AdlIndicator, error) {
	if err := ensureABIVersion(); err != nil {
		return AdlIndicator{}, err
	}
	res := C.risk_go_adl_indicator(
		C.risk_adl_formula_t(formula), toCPositionEntry(&position), toCI128(accountValueQuanta),
	)
	if res.status != C.RISK_STATUS_OK {
		return AdlIndicator{}, errorFromDetail("ComputeAdlIndicator", res.status, &res.err_detail)
	}
	return adlIndicatorFromC(&res.value), nil
}

type adlMonitorState struct {
	ptr       *C.risk_adl_monitor_t
	errDetail *C.risk_error_detail_t
	closed    bool
}

// AdlMonitor keeps one alert per account, pool, and instrument. It only reports: it never rejects
// or sends an order. It is a copy-safe wrapper around risk_adl_monitor_t.
type AdlMonitor struct {
	state *adlMonitorState
}

// NewAdlMonitor creates a monitor without raised alerts.
func NewAdlMonitor(cfg AdlMonitorConfig) (*AdlMonitor, error) {
	if err := ensureABIVersion(); err != nil {
		return nil, err
	}
	res := C.risk_go_adl_monitor_create(C.risk_adl_monitor_config_t{
		formula:    C.risk_adl_formula_t(cfg.Formula),
		thresholds: cfg.Thresholds.toC(),
		max_raised: C.uint32_t(cfg.MaxRaised),
	})
	if res.status != C.RISK_STATUS_OK {
		return nil, errorFromDetail("NewAdlMonitor", res.status, &res.err_detail)
	}
	errDetail, err := allocErrDetail()
	if err != nil {
		C.risk_adl_monitor_destroy(res.ptr)
		return nil, err
	}
	return &AdlMonitor{state: &adlMonitorState{ptr: res.ptr, errDetail: errDetail}}, nil
}

// Close destroys the AdlMonitor handle idempotently.
func (m *AdlMonitor) Close() error {
	if m == nil || m.state == nil || m.state.closed {
		return nil
	}
	C.risk_adl_monitor_destroy(m.state.ptr)
	freeErrDetail(m.state.errDetail)
	m.state.ptr = nil
	m.state.errDetail = nil
	m.state.closed = true
	return nil
}

func (m *AdlMonitor) activeState() (*adlMonitorState, error) {
	if m == nil || m.state == nil || m.state.closed || m.state.ptr == nil {
		return nil, ErrClosed
	}
	return m.state, nil
}

// Observe evaluates a position with the thresholds of the configuration and updates its alert.
// Report each close with a zero position or with Reset.
func (m *AdlMonitor) Observe(exposure AdlExposure) (AdlUpdate, error) {
	return m.observe(&exposure, nil)
}

// ObserveWith is Observe with thresholds of its own for this position. The monitor does not store
// them.
func (m *AdlMonitor) ObserveWith(exposure AdlExposure, thresholds AdlThresholds) (AdlUpdate, error) {
	return m.observe(&exposure, &thresholds)
}

func (m *AdlMonitor) observe(e *AdlExposure, thresholds *AdlThresholds) (AdlUpdate, error) {
	s, err := m.activeState()
	if err != nil {
		return AdlUpdate{}, err
	}
	var own C.risk_adl_thresholds_t
	if thresholds != nil {
		own = thresholds.toC()
	}
	res := C.risk_go_adl_monitor_observe(s.ptr, C.risk_adl_exposure_t{
		account_id:           C.uint64_t(e.AccountID),
		pool_id:              C.uint64_t(e.PoolID),
		position:             toCPositionEntry(&e.Position),
		account_value_quanta: toCI128(e.AccountValueQuanta),
	}, boolToU8(thresholds != nil), own, s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return AdlUpdate{}, errorFromDetail("AdlMonitor.Observe", res.status, s.errDetail)
	}
	return AdlUpdate{
		Indicator: adlIndicatorFromC(&res.value.indicator),
		Raised:    res.value.raised != 0,
		Alert:     res.value.alert != 0,
	}, nil
}

// IsRaised returns whether the alert of a position is raised.
func (m *AdlMonitor) IsRaised(accountID, poolID, instrumentID uint64) (bool, error) {
	s, err := m.activeState()
	if err != nil {
		return false, err
	}
	res := C.risk_go_adl_monitor_is_raised(
		s.ptr, C.uint64_t(accountID), C.uint64_t(poolID), C.uint64_t(instrumentID), s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return false, errorFromDetail("AdlMonitor.IsRaised", res.status, s.errDetail)
	}
	return res.value != 0, nil
}

// Reset discards the state of a position and returns whether its alert was raised.
func (m *AdlMonitor) Reset(accountID, poolID, instrumentID uint64) (bool, error) {
	s, err := m.activeState()
	if err != nil {
		return false, err
	}
	res := C.risk_go_adl_monitor_reset(
		s.ptr, C.uint64_t(accountID), C.uint64_t(poolID), C.uint64_t(instrumentID), s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return false, errorFromDetail("AdlMonitor.Reset", res.status, s.errDetail)
	}
	return res.value != 0, nil
}

// Raised returns the raised alerts in order of account, pool, and instrument. Save them and pass
// each one to Restore to rebuild the monitor.
func (m *AdlMonitor) Raised() ([]AdlRaisedPosition, error) {
	s, err := m.activeState()
	if err != nil {
		return nil, err
	}
	n := C.risk_go_adl_monitor_raised_len(s.ptr, s.errDetail)
	if n.status != C.RISK_STATUS_OK {
		return nil, errorFromDetail("AdlMonitor.Raised", n.status, s.errDetail)
	}
	out := make([]AdlRaisedPosition, 0, int(n.value))
	for i := C.uintptr_t(0); i < n.value; i++ {
		res := C.risk_go_adl_monitor_raised_at(s.ptr, i, s.errDetail)
		if res.status != C.RISK_STATUS_OK {
			return nil, errorFromDetail("AdlMonitor.Raised", res.status, s.errDetail)
		}
		out = append(out, AdlRaisedPosition{
			AccountID:    uint64(res.value.account_id),
			PoolID:       uint64(res.value.pool_id),
			InstrumentID: uint64(res.value.instrument_id),
			Side:         Side(res.value.side),
		})
	}
	return out, nil
}

// Restore marks an alert as raised without reporting it. Use it only to restore saved state.
func (m *AdlMonitor) Restore(p AdlRaisedPosition) error {
	s, err := m.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_adl_monitor_restore(s.ptr, C.risk_adl_raised_position_t{
		account_id:    C.uint64_t(p.AccountID),
		pool_id:       C.uint64_t(p.PoolID),
		instrument_id: C.uint64_t(p.InstrumentID),
		side:          C.risk_side_t(p.Side),
	}, s.errDetail)
	if st != C.RISK_STATUS_OK {
		return errorFromDetail("AdlMonitor.Restore", st, s.errDetail)
	}
	return nil
}
