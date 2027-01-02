package risk

/*
#include "risk.h"
#include "risk_go_funding_shims.h"
*/
import "C"

// FundingRate is the funding rate of one payment as an exact signed fraction. With a positive rate
// longs pay and shorts receive.
type FundingRate struct {
	Num int64
	Den uint64
}

// FundingPaidMode says how the payments of a position are added for its limit.
type FundingPaidMode uint32

const (
	// FundingPaidNet is the funding paid less the funding received.
	FundingPaidNet FundingPaidMode = C.RISK_FUNDING_PAID_MODE_NET
	// FundingPaidGross is the funding paid only.
	FundingPaidGross FundingPaidMode = C.RISK_FUNDING_PAID_MODE_GROSS
)

// FundingPaidLimit is the limit on the funding paid by a position since it was opened.
type FundingPaidLimit struct {
	Mode FundingPaidMode
	// MaxQuanta is the amount, in cash quanta of the pool, at which the limit is reached.
	MaxQuanta U128
}

// FundingConfig holds the funding reserve and the funding limits of an instrument.
type FundingConfig struct {
	// ReservePayments is the number of payments that the reserve covers; 0 disables it.
	ReservePayments   uint32
	PaymentIntervalNs uint64
	// MaxRate, if not nil, is the rate at which the side that pays takes no more exposure.
	MaxRate *FundingRate
	// MaxPaid, if not nil, is the limit on the funding paid by each position.
	MaxPaid       *FundingPaidLimit
	MaxRateAgeNs  uint64
	MaxIndexAgeNs uint64
}

// FundingData is the current funding rate of an instrument and its index price.
type FundingData struct {
	Rate        FundingRate
	TimestampNs uint64
	// NextPaymentNs is the first payment that the reserve covers. Move it forward only after
	// reporting the payments before it.
	NextPaymentNs uint64
	IndexPrice    TimedPrice
}

// FundingPayment is one funding payment that the host has already applied to the balance.
type FundingPayment struct {
	// ID increases with each payment of the position.
	ID           uint64
	TimestampNs  uint64
	PositionLots int64
	// AmountQuanta is positive when paid and negative when received.
	AmountQuanta I128
}

// FundingPaid is the funding of a position since it was opened.
type FundingPaid struct {
	PaidQuanta     U128
	ReceivedQuanta U128
	// LastPaymentID is meaningful only when HasLastPayment is true.
	LastPaymentID  uint64
	HasLastPayment bool
}

// FundingTerms is what sets the reserve of an account: Payments counts those not reported yet.
type FundingTerms struct {
	Rate            FundingRate
	Payments        uint32
	IndexPriceTicks U128
}

func toCFundingRate(r FundingRate) C.risk_funding_rate_t {
	return C.risk_funding_rate_t{num: C.int64_t(r.Num), den: C.uint64_t(r.Den)}
}

func toCFundingData(d FundingData) C.risk_funding_data_t {
	return C.risk_funding_data_t{
		rate:               toCFundingRate(d.Rate),
		timestamp_ns:       C.uint64_t(d.TimestampNs),
		next_payment_ns:    C.uint64_t(d.NextPaymentNs),
		index_timestamp_ns: C.uint64_t(d.IndexPrice.TimestampNs),
		index_price_ticks:  toCU128(d.IndexPrice.PriceTicks),
	}
}

// SetFunding sets the funding reserve and limits of instrumentID with its first data. It keeps the
// counters of the positions.
func (g *AdmissionGate) SetFunding(instrumentID uint64, cfg FundingConfig, data FundingData) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	c := C.risk_funding_config_t{
		reserve_payments:    C.uint32_t(cfg.ReservePayments),
		payment_interval_ns: C.uint64_t(cfg.PaymentIntervalNs),
		max_rate_age_ns:     C.uint64_t(cfg.MaxRateAgeNs),
		max_index_age_ns:    C.uint64_t(cfg.MaxIndexAgeNs),
		has_max_rate:        boolToU8(cfg.MaxRate != nil),
		has_max_paid:        boolToU8(cfg.MaxPaid != nil),
	}
	if cfg.MaxRate != nil {
		c.max_rate = toCFundingRate(*cfg.MaxRate)
	}
	if cfg.MaxPaid != nil {
		c.max_paid_mode = C.risk_funding_paid_mode_t(cfg.MaxPaid.Mode)
		c.max_paid_quanta = toCU128(cfg.MaxPaid.MaxQuanta)
	}
	st := C.risk_go_admission_gate_set_funding(
		s.ptr, C.uint64_t(instrumentID), c, toCFundingData(data), s.errDetail,
	)
	return errorFromDetail("AdmissionGate.SetFunding", st, s.errDetail)
}

// ClearFunding removes the reserve, the limits and the counters of instrumentID. It returns false
// if the instrument had none.
func (g *AdmissionGate) ClearFunding(instrumentID uint64) (bool, error) {
	s, err := g.activeState()
	if err != nil {
		return false, err
	}
	res := C.risk_go_admission_gate_clear_funding(s.ptr, C.uint64_t(instrumentID), s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return false, errorFromDetail("AdmissionGate.ClearFunding", res.status, s.errDetail)
	}
	return res.value == 1, nil
}

// UpdateFunding supplies a new rate and index price; each one replaces the current one only if it
// is not older. It returns false when the rate is older and is ignored.
func (g *AdmissionGate) UpdateFunding(instrumentID uint64, data FundingData) (bool, error) {
	s, err := g.activeState()
	if err != nil {
		return false, err
	}
	res := C.risk_go_admission_gate_update_funding(
		s.ptr, C.uint64_t(instrumentID), toCFundingData(data), s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return false, errorFromDetail("AdmissionGate.UpdateFunding", res.status, s.errDetail)
	}
	return res.value == 1, nil
}

// RecordFundingPayment records a payment already applied to the balance, which the reserve stops
// covering. It returns false, and changes nothing, when its ID is not greater than the last one.
func (g *AdmissionGate) RecordFundingPayment(accountID, instrumentID uint64, p FundingPayment) (bool, error) {
	s, err := g.activeState()
	if err != nil {
		return false, err
	}
	payment := C.risk_funding_payment_t{
		id:            C.uint64_t(p.ID),
		timestamp_ns:  C.uint64_t(p.TimestampNs),
		position_lots: C.int64_t(p.PositionLots),
		amount_quanta: toCI128(p.AmountQuanta),
	}
	res := C.risk_go_admission_gate_record_funding_payment(
		s.ptr, C.uint64_t(accountID), C.uint64_t(instrumentID), payment, s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return false, errorFromDetail("AdmissionGate.RecordFundingPayment", res.status, s.errDetail)
	}
	return res.value == 1, nil
}

// RestartFundingCounters restarts the counters of a position whose close the gate did not see. It
// returns false if the position had none.
func (g *AdmissionGate) RestartFundingCounters(accountID, instrumentID uint64) (bool, error) {
	s, err := g.activeState()
	if err != nil {
		return false, err
	}
	res := C.risk_go_admission_gate_restart_funding_counters(
		s.ptr, C.uint64_t(accountID), C.uint64_t(instrumentID), s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return false, errorFromDetail("AdmissionGate.RestartFundingCounters", res.status, s.errDetail)
	}
	return res.value == 1, nil
}

// ReserveFundingPositions reserves memory for the counters of additional more positions.
func (g *AdmissionGate) ReserveFundingPositions(additional uint32) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_admission_gate_reserve_funding_positions(s.ptr, C.uint32_t(additional), s.errDetail)
	return errorFromDetail("AdmissionGate.ReserveFundingPositions", st, s.errDetail)
}

// FundingPaid returns the funding of a position since it was opened.
func (g *AdmissionGate) FundingPaid(accountID, instrumentID uint64) (FundingPaid, error) {
	s, err := g.activeState()
	if err != nil {
		return FundingPaid{}, err
	}
	res := C.risk_go_admission_gate_funding_paid(
		s.ptr, C.uint64_t(accountID), C.uint64_t(instrumentID), s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return FundingPaid{}, errorFromDetail("AdmissionGate.FundingPaid", res.status, s.errDetail)
	}
	return FundingPaid{
		PaidQuanta:     fromCU128(res.paid.paid_quanta),
		ReceivedQuanta: fromCU128(res.paid.received_quanta),
		LastPaymentID:  uint64(res.paid.last_payment_id),
		HasLastPayment: res.paid.has_last_payment == 1,
	}, nil
}

// FundingTerms returns the terms that the reserve of accountID uses now. It fails if the instrument
// has no reserve.
func (g *AdmissionGate) FundingTerms(accountID, instrumentID uint64) (FundingTerms, error) {
	s, err := g.activeState()
	if err != nil {
		return FundingTerms{}, err
	}
	res := C.risk_go_admission_gate_funding_terms(
		s.ptr, C.uint64_t(accountID), C.uint64_t(instrumentID), s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return FundingTerms{}, errorFromDetail("AdmissionGate.FundingTerms", res.status, s.errDetail)
	}
	return FundingTerms{
		Rate:            FundingRate{Num: int64(res.terms.rate.num), Den: uint64(res.terms.rate.den)},
		Payments:        uint32(res.terms.payments),
		IndexPriceTicks: fromCU128(res.terms.index_price_ticks),
	}, nil
}
