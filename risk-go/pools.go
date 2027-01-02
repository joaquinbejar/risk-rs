package risk

/*
#include "risk.h"
#include "risk_go_shims.h"
*/
import "C"

// CollateralPool is an independent margin bucket of every account.
type CollateralPool struct {
	// ID identifies the pool. 0 is the default pool, which always exists.
	ID          uint64
	AssetID     uint64
	CashQuantum U128
}

// AccountPosition is the position of one account on the instrument given to ChangeInstrumentPool
// or ExposureAddingOrders.
type AccountPosition struct {
	AccountID    uint64
	PositionLots int64
}

// RegisterPool registers a collateral pool with its own margin tiers. From then on, an order on an
// instrument without a pool is rejected with RejectInstrumentPoolUnassigned.
func (g *AdmissionGate) RegisterPool(pool CollateralPool, tiers []LinearTier) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	rows := make([]C.risk_linear_tier_t, len(tiers))
	for i, t := range tiers {
		rows[i] = C.risk_linear_tier_t{
			floor_notional: toCU128(t.FloorNotional),
			im_bps:         C.uint32_t(t.ImBps),
			mm_bps:         C.uint32_t(t.MmBps),
		}
	}
	var ptr *C.risk_linear_tier_t
	if len(rows) > 0 {
		ptr = &rows[0]
	}
	st := C.risk_go_admission_gate_register_pool(s.ptr, toCCollateralPool(pool), ptr, C.size_t(len(rows)), s.errDetail)
	return errorFromDetail("AdmissionGate.RegisterPool", st, s.errDetail)
}

// RegisterPoolRational registers a collateral pool like RegisterPool, from tiers with exact
// fractional rates such as 1/15 and 1/30.
func (g *AdmissionGate) RegisterPoolRational(pool CollateralPool, tiers []RationalTier) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	rows := make([]C.risk_rational_tier_t, len(tiers))
	for i, t := range tiers {
		rows[i] = C.risk_rational_tier_t{
			floor_notional: toCU128(t.FloorNotional),
			im_num:         C.uint64_t(t.ImNum),
			im_den:         C.uint64_t(t.ImDen),
			mm_num:         C.uint64_t(t.MmNum),
			mm_den:         C.uint64_t(t.MmDen),
		}
	}
	var ptr *C.risk_rational_tier_t
	if len(rows) > 0 {
		ptr = &rows[0]
	}
	st := C.risk_go_admission_gate_register_pool_rational(
		s.ptr, toCCollateralPool(pool), ptr, C.size_t(len(rows)), s.errDetail)
	return errorFromDetail("AdmissionGate.RegisterPoolRational", st, s.errDetail)
}

func toCCollateralPool(pool CollateralPool) C.risk_collateral_pool_t {
	return C.risk_collateral_pool_t{
		struct_size:  C.uint32_t(C.sizeof_risk_collateral_pool_t),
		pool_id:      C.uint64_t(pool.ID),
		asset_id:     C.uint64_t(pool.AssetID),
		cash_quantum: toCU128(pool.CashQuantum),
	}
}

// SetDefaultPoolAsset sets the asset of the default pool, the unit of monetary scope limits.
func (g *AdmissionGate) SetDefaultPoolAsset(assetID uint64) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_admission_gate_set_default_pool_asset(s.ptr, C.uint64_t(assetID), s.errDetail)
	return errorFromDetail("AdmissionGate.SetDefaultPoolAsset", st, s.errDetail)
}

// AssignInstrumentPool assigns instrumentID to poolID for every account.
func (g *AdmissionGate) AssignInstrumentPool(instrumentID, poolID uint64) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_admission_gate_assign_instrument_pool(
		s.ptr, C.uint64_t(instrumentID), C.uint64_t(poolID), s.errDetail)
	return errorFromDetail("AdmissionGate.AssignInstrumentPool", st, s.errDetail)
}

// ChangeInstrumentPool moves an instrument that is not in use to another pool. positions lists the
// position of every account on the instrument, zeros included. An instrument in an isolated margin
// mode must return to cross margin first.
func (g *AdmissionGate) ChangeInstrumentPool(instrumentID, poolID uint64, positions []AccountPosition) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	rows := make([]C.risk_account_position_t, len(positions))
	for i, p := range positions {
		rows[i] = C.risk_account_position_t{
			account_id:    C.uint64_t(p.AccountID),
			position_lots: C.int64_t(p.PositionLots),
		}
	}
	var ptr *C.risk_account_position_t
	if len(rows) > 0 {
		ptr = &rows[0]
	}
	st := C.risk_go_admission_gate_change_instrument_pool(
		s.ptr, C.uint64_t(instrumentID), C.uint64_t(poolID), ptr, C.size_t(len(rows)), s.errDetail)
	return errorFromDetail("AdmissionGate.ChangeInstrumentPool", st, s.errDetail)
}

// SetPoolValuation sets the value of one cash unit of poolID in cash units of the default pool.
func (g *AdmissionGate) SetPoolValuation(poolID uint64, numerator, denominator U128) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_admission_gate_set_pool_valuation(
		s.ptr, C.uint64_t(poolID), toCU128(numerator), toCU128(denominator), s.errDetail)
	return errorFromDetail("AdmissionGate.SetPoolValuation", st, s.errDetail)
}

// ClearPoolValuation removes the valuation of poolID.
func (g *AdmissionGate) ClearPoolValuation(poolID uint64) error {
	s, err := g.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_admission_gate_clear_pool_valuation(s.ptr, C.uint64_t(poolID), s.errDetail)
	return errorFromDetail("AdmissionGate.ClearPoolValuation", st, s.errDetail)
}

// InstrumentPool returns the pool of instrumentID. ok is false when it needs an assignment.
func (g *AdmissionGate) InstrumentPool(instrumentID uint64) (poolID uint64, ok bool, err error) {
	s, err := g.activeState()
	if err != nil {
		return 0, false, err
	}
	res := C.risk_go_admission_gate_instrument_pool(s.ptr, C.uint64_t(instrumentID), s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return 0, false, errorFromDetail("AdmissionGate.InstrumentPool", res.status, s.errDetail)
	}
	return uint64(res.pool_id), res.assigned != 0, nil
}

// PoolReserved returns total currently reserved (cash, base) of accountID in poolID.
func (g *AdmissionGate) PoolReserved(accountID, poolID uint64) (I128, U128, error) {
	s, err := g.activeState()
	if err != nil {
		return I128{}, U128{}, err
	}
	res := C.risk_go_admission_gate_pool_reserved(
		s.ptr, C.uint64_t(accountID), C.uint64_t(poolID), s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return I128{}, U128{}, errorFromDetail("AdmissionGate.PoolReserved", res.status, s.errDetail)
	}
	return fromCI128(res.cash), fromCU128(res.base), nil
}
