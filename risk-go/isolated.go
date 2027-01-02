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

// MarginMode tells what backs the position of an account on an instrument.
type MarginMode uint32

const (
	// MarginCross shares the collateral of the pool.
	MarginCross MarginMode = C.RISK_MARGIN_MODE_CROSS
	// MarginIsolated has its own collateral, which can be added and withdrawn.
	MarginIsolated MarginMode = C.RISK_MARGIN_MODE_ISOLATED
	// MarginIsolatedNoWithdrawal has its own collateral, which cannot be withdrawn by hand.
	MarginIsolatedNoWithdrawal MarginMode = C.RISK_MARGIN_MODE_ISOLATED_NO_WITHDRAWAL
)

// MarginBucketKind is the kind of a MarginBucket.
type MarginBucketKind uint32

const (
	// BucketPool is the cross margin of a pool.
	BucketPool MarginBucketKind = C.RISK_MARGIN_BUCKET_POOL
	// BucketIsolated is the own collateral of an isolated position.
	BucketIsolated MarginBucketKind = C.RISK_MARGIN_BUCKET_ISOLATED
)

// MarginBucket backs the position and the orders of an account on an instrument.
type MarginBucket struct {
	Kind MarginBucketKind
	// ID is the pool for BucketPool and the instrument for BucketIsolated.
	ID uint64
}

// IsolatedMargin is the balance and the position of an instrument in an isolated margin mode.
type IsolatedMargin struct {
	InstrumentID uint64
	// CollateralQuanta is the assigned margin plus the unrealized profit and loss.
	CollateralQuanta I128
	HasPosition      bool
	Position         PositionEntry
}

// AccountMarginMode is an instrument in an isolated margin mode.
type AccountMarginMode struct {
	AccountID    uint64
	InstrumentID uint64
	Mode         MarginMode
}

// BucketMargin is the collateral and the margin of one bucket, in cash quanta of its pool.
type BucketMargin struct {
	Bucket           MarginBucket
	PoolID           uint64
	CollateralQuanta I128
	// ReservedQuanta is, for a pool, its spot reservations plus what the orders of its isolated
	// positions take from it, and for an isolated position the part that its own orders take.
	ReservedQuanta I128
	// FreeQuanta is the collateral available for more exposure, negative when it is short.
	FreeQuanta                 I128
	InitialMarginPositionsOnly I128
	MaintenanceMargin          I128
	RequiredWithOrders         I128
}

// IsolatedFill is a fill on an isolated instrument, with the host figures from just before it.
type IsolatedFill struct {
	InstrumentID   uint64
	Side           Side
	QtyLots        uint64
	PriceTicks     U128
	MarkPriceTicks U128
	LotSize        U128
	ContractNum    U128
	ContractDen    U128
	PositionLots   int64
	// MarginQuanta is the margin assigned before the fill, without unrealized profit and loss.
	MarginQuanta      I128
	RealizedPnlQuanta I128
	// FeeQuanta is negative for a rebate.
	FeeQuanta I128
}

// IsolatedSettlement has the transfers that a fill causes between an isolated position and its pool.
type IsolatedSettlement struct {
	ClosedLots      uint64
	OpenedLots      uint64
	FromPoolQuanta  I128
	ToPoolQuanta    I128
	MarginQuanta    I128
	ShortfallQuanta I128
}

func toCPositionEntry(p *PositionEntry) C.risk_position_entry_t {
	return C.risk_position_entry_t{
		instrument_id:     C.uint64_t(p.InstrumentID),
		kind:              C.risk_instrument_kind_t(p.Kind),
		position_lots:     C.int64_t(p.PositionLots),
		basis_quanta:      toCI128(p.BasisQuanta),
		mark_price_ticks:  toCU128(p.MarkPriceTicks),
		index_price_ticks: toCU128(p.IndexPriceTicks),
		lot_size:          toCU128(p.LotSize),
		contract_num:      toCU128(p.ContractNum),
		contract_den:      toCU128(p.ContractDen),
		tick_size:         toCU128(p.TickSize),
	}
}

func (st *admissionScratchState) stageIsolated(rows []IsolatedMargin) (*C.risk_isolated_margin_t, error) {
	n := len(rows)
	if n == 0 {
		return nil, nil
	}
	if n > st.isolatedCap {
		bytes, err := checkedCAllocBytes(n, C.sizeof_risk_isolated_margin_t, "isolated length")
		if err != nil {
			return nil, err
		}
		newPtr := (*C.risk_isolated_margin_t)(C.realloc(unsafe.Pointer(st.isolated), bytes))
		if newPtr == nil {
			return nil, fmt.Errorf("%w: failed to grow C isolated buffer", ErrInternalPanic)
		}
		st.isolated = newPtr
		st.isolatedCap = n
	}
	dst := unsafe.Slice(st.isolated, n)
	for i := range rows {
		r := &rows[i]
		dst[i] = C.risk_isolated_margin_t{
			instrument_id:     C.uint64_t(r.InstrumentID),
			has_position:      boolToU8(r.HasPosition),
			collateral_quanta: toCI128(r.CollateralQuanta),
		}
		if r.HasPosition {
			dst[i].position = toCPositionEntry(&r.Position)
		}
	}
	return st.isolated, nil
}

func bucketMarginFromC(m *C.risk_bucket_margin_t) BucketMargin {
	return BucketMargin{
		Bucket:                     MarginBucket{Kind: MarginBucketKind(m.kind), ID: uint64(m.id)},
		PoolID:                     uint64(m.pool_id),
		CollateralQuanta:           fromCI128(m.collateral_quanta),
		ReservedQuanta:             fromCI128(m.reserved_quanta),
		FreeQuanta:                 fromCI128(m.free_quanta),
		InitialMarginPositionsOnly: fromCI128(m.initial_margin_positions_only),
		MaintenanceMargin:          fromCI128(m.maintenance_margin),
		RequiredWithOrders:         fromCI128(m.required_with_orders),
	}
}

// SetMarginMode changes the margin mode of accountID on instrumentID. A position, an isolated balance,
// a live order, a cancel not yet confirmed or a hold gives RejectMarginModeInUse.
func (g *AdmissionGate) SetMarginMode(
	accountID, instrumentID uint64,
	mode MarginMode,
	snap AccountSnapshot,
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
	res := C.risk_go_admission_gate_set_margin_mode(
		s.ptr, C.uint64_t(accountID), C.uint64_t(instrumentID), C.risk_margin_mode_t(mode), cSnap, s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return Verdict{}, errorFromDetail("AdmissionGate.SetMarginMode", res.status, s.errDetail)
	}
	return verdictFromC(res.verdict), nil
}

// RestoreMarginMode sets a margin mode without the host figures. Use it only to restore saved state,
// after the pools and before the orders, or to replay a change that was already accepted.
func (g *AdmissionGate) RestoreMarginMode(accountID, instrumentID uint64, mode MarginMode) (Verdict, error) {
	s, err := g.activeState()
	if err != nil {
		return Verdict{}, err
	}
	res := C.risk_go_admission_gate_restore_margin_mode(
		s.ptr, C.uint64_t(accountID), C.uint64_t(instrumentID), C.risk_margin_mode_t(mode), s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return Verdict{}, errorFromDetail("AdmissionGate.RestoreMarginMode", res.status, s.errDetail)
	}
	return verdictFromC(res.verdict), nil
}

// CheckIsolatedDeposit checks that amount can move from the pool to an isolated position.
// The host moves it.
func (g *AdmissionGate) CheckIsolatedDeposit(
	accountID, instrumentID uint64,
	amount I128,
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
	res := C.risk_go_admission_gate_check_isolated_deposit(
		s.ptr, C.uint64_t(accountID), C.uint64_t(instrumentID), toCI128(amount), cSnap,
		toCFeeModelConfig(feeModel), s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return Verdict{}, errorFromDetail("AdmissionGate.CheckIsolatedDeposit", res.status, s.errDetail)
	}
	return verdictFromC(res.verdict), nil
}

// CheckIsolatedWithdrawal checks that amount can move from an isolated position to the pool. The
// position has to keep the greater of its initial margin and transferRequirement.
func (g *AdmissionGate) CheckIsolatedWithdrawal(
	accountID, instrumentID uint64,
	amount, transferRequirement I128,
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
	res := C.risk_go_admission_gate_check_isolated_withdrawal(
		s.ptr, C.uint64_t(accountID), C.uint64_t(instrumentID), toCI128(amount),
		toCI128(transferRequirement), cSnap, toCFeeModelConfig(feeModel), s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return Verdict{}, errorFromDetail("AdmissionGate.CheckIsolatedWithdrawal", res.status, s.errDetail)
	}
	return verdictFromC(res.verdict), nil
}

// MarginMode returns the margin mode of accountID on instrumentID.
func (g *AdmissionGate) MarginMode(accountID, instrumentID uint64) (MarginMode, error) {
	s, err := g.activeState()
	if err != nil {
		return MarginCross, err
	}
	res := C.risk_go_admission_gate_get_margin_mode(
		s.ptr, C.uint64_t(accountID), C.uint64_t(instrumentID), s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return MarginCross, errorFromDetail("AdmissionGate.MarginMode", res.status, s.errDetail)
	}
	return MarginMode(res.value), nil
}

// MarginModes returns every instrument in an isolated mode, to save the state of the gate.
func (g *AdmissionGate) MarginModes() ([]AccountMarginMode, error) {
	s, err := g.activeState()
	if err != nil {
		return nil, err
	}
	res := C.risk_go_admission_gate_margin_modes(s.ptr, nil, 0, s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return nil, errorFromDetail("AdmissionGate.MarginModes", res.status, s.errDetail)
	}
	n := int(res.len)
	if n == 0 {
		return nil, nil
	}
	bytes, err := checkedCAllocBytes(n, C.sizeof_risk_account_margin_mode_t, "margin modes length")
	if err != nil {
		return nil, err
	}
	buf := (*C.risk_account_margin_mode_t)(C.malloc(bytes))
	if buf == nil {
		return nil, fmt.Errorf("%w: failed to allocate C margin modes buffer", ErrInternalPanic)
	}
	defer C.free(unsafe.Pointer(buf))
	res = C.risk_go_admission_gate_margin_modes(s.ptr, buf, C.uintptr_t(n), s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return nil, errorFromDetail("AdmissionGate.MarginModes", res.status, s.errDetail)
	}
	out := make([]AccountMarginMode, n)
	for i, e := range unsafe.Slice(buf, n) {
		out[i] = AccountMarginMode{
			AccountID:    uint64(e.account_id),
			InstrumentID: uint64(e.instrument_id),
			Mode:         MarginMode(e.mode),
		}
	}
	return out, nil
}

// MarginBucket returns what backs instrumentID for accountID. ok is false when it needs a pool.
func (g *AdmissionGate) MarginBucket(accountID, instrumentID uint64) (bucket MarginBucket, ok bool, err error) {
	s, err := g.activeState()
	if err != nil {
		return MarginBucket{}, false, err
	}
	res := C.risk_go_admission_gate_margin_bucket(
		s.ptr, C.uint64_t(accountID), C.uint64_t(instrumentID), s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return MarginBucket{}, false, errorFromDetail("AdmissionGate.MarginBucket", res.status, s.errDetail)
	}
	return MarginBucket{Kind: MarginBucketKind(res.kind), ID: uint64(res.id)}, res.assigned != 0, nil
}

// IsolatedReserved returns the (cash, base) reserved by the orders of an isolated instrument, without
// their margin. BucketMargin.ReservedQuanta has what they take from the pool.
func (g *AdmissionGate) IsolatedReserved(accountID, instrumentID uint64) (I128, U128, error) {
	s, err := g.activeState()
	if err != nil {
		return I128{}, U128{}, err
	}
	res := C.risk_go_admission_gate_isolated_reserved(
		s.ptr, C.uint64_t(accountID), C.uint64_t(instrumentID), s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return I128{}, U128{}, errorFromDetail("AdmissionGate.IsolatedReserved", res.status, s.errDetail)
	}
	return fromCI128(res.cash), fromCU128(res.base), nil
}

// BucketMargin returns the collateral and the margin of one bucket of accountID. It is zero when the
// verdict is a rejection.
func (g *AdmissionGate) BucketMargin(
	accountID uint64,
	bucket MarginBucket,
	snap AccountSnapshot,
	feeModel FeeModelConfig,
	scratch *AdmissionScratch,
) (BucketMargin, Verdict, error) {
	s, err := g.activeState()
	if err != nil {
		return BucketMargin{}, Verdict{}, err
	}
	sc, err := scratch.activeState()
	if err != nil {
		return BucketMargin{}, Verdict{}, err
	}
	cSnap, err := sc.stageSnapshot(snap)
	if err != nil {
		return BucketMargin{}, Verdict{}, err
	}
	res := C.risk_go_admission_gate_bucket_margin(
		s.ptr, C.uint64_t(accountID), C.risk_margin_bucket_t(bucket.Kind), C.uint64_t(bucket.ID), cSnap,
		toCFeeModelConfig(feeModel), s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return BucketMargin{}, Verdict{}, errorFromDetail("AdmissionGate.BucketMargin", res.status, s.errDetail)
	}
	verdict := verdictFromC(res.verdict)
	if !verdict.Approved {
		return BucketMargin{}, verdict, nil
	}
	return bucketMarginFromC(&res.margin), verdict, nil
}

// AccountMargins returns the margin of every isolated instrument of accountID in the pool of snap and,
// as the last entry, of the cross bucket of that pool. It is nil when the verdict is a rejection.
func (g *AdmissionGate) AccountMargins(
	accountID uint64,
	snap AccountSnapshot,
	feeModel FeeModelConfig,
	scratch *AdmissionScratch,
) ([]BucketMargin, Verdict, error) {
	s, err := g.activeState()
	if err != nil {
		return nil, Verdict{}, err
	}
	sc, err := scratch.activeState()
	if err != nil {
		return nil, Verdict{}, err
	}
	cSnap, err := sc.stageSnapshot(snap)
	if err != nil {
		return nil, Verdict{}, err
	}
	// Every isolated instrument of the pool needs a row in snap.
	n := len(snap.Isolated) + 1
	bytes, err := checkedCAllocBytes(n, C.sizeof_risk_bucket_margin_t, "margins length")
	if err != nil {
		return nil, Verdict{}, err
	}
	buf := (*C.risk_bucket_margin_t)(C.malloc(bytes))
	if buf == nil {
		return nil, Verdict{}, fmt.Errorf("%w: failed to allocate C margins buffer", ErrInternalPanic)
	}
	defer C.free(unsafe.Pointer(buf))
	res := C.risk_go_admission_gate_account_margins(
		s.ptr, C.uint64_t(accountID), cSnap, toCFeeModelConfig(feeModel), buf, C.uintptr_t(n), s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return nil, Verdict{}, errorFromDetail("AdmissionGate.AccountMargins", res.status, s.errDetail)
	}
	verdict := verdictFromC(res.verdict)
	if !verdict.Approved {
		return nil, verdict, nil
	}
	if int(res.len) > n {
		return nil, Verdict{}, fmt.Errorf("%w: %d margins for a buffer of %d", ErrInternalPanic, int(res.len), n)
	}
	rows := unsafe.Slice(buf, int(res.len))
	out := make([]BucketMargin, len(rows))
	for i := range rows {
		out[i] = bucketMarginFromC(&rows[i])
	}
	return out, verdict, nil
}

// SettleIsolatedFill computes the transfers between an isolated position and its pool that fill causes.
// The gate does not change: the host applies the result to its balances, updates the position and calls
// OnFill as one step. The settlement is zero when the verdict is a rejection.
func (g *AdmissionGate) SettleIsolatedFill(accountID uint64, fill IsolatedFill) (IsolatedSettlement, Verdict, error) {
	s, err := g.activeState()
	if err != nil {
		return IsolatedSettlement{}, Verdict{}, err
	}
	res := C.risk_go_admission_gate_settle_isolated_fill(s.ptr, C.uint64_t(accountID), C.risk_isolated_fill_t{
		side:                C.risk_side_t(fill.Side),
		instrument_id:       C.uint64_t(fill.InstrumentID),
		qty_lots:            C.uint64_t(fill.QtyLots),
		position_lots:       C.int64_t(fill.PositionLots),
		price_ticks:         toCU128(fill.PriceTicks),
		mark_price_ticks:    toCU128(fill.MarkPriceTicks),
		lot_size:            toCU128(fill.LotSize),
		contract_num:        toCU128(fill.ContractNum),
		contract_den:        toCU128(fill.ContractDen),
		margin_quanta:       toCI128(fill.MarginQuanta),
		realized_pnl_quanta: toCI128(fill.RealizedPnlQuanta),
		fee_quanta:          toCI128(fill.FeeQuanta),
	}, s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return IsolatedSettlement{}, Verdict{}, errorFromDetail("AdmissionGate.SettleIsolatedFill", res.status, s.errDetail)
	}
	return IsolatedSettlement{
		ClosedLots:      uint64(res.settlement.closed_lots),
		OpenedLots:      uint64(res.settlement.opened_lots),
		FromPoolQuanta:  fromCI128(res.settlement.from_pool_quanta),
		ToPoolQuanta:    fromCI128(res.settlement.to_pool_quanta),
		MarginQuanta:    fromCI128(res.settlement.margin_quanta),
		ShortfallQuanta: fromCI128(res.settlement.shortfall_quanta),
	}, verdictFromC(res.verdict), nil
}
