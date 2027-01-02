package risk

/*
#include <stdlib.h>
#include "risk.h"

risk_liquidation_answer_t riskGoLiquidationPrice(void *user_data, risk_liquidation_query_t *query,
                                                 risk_u128_t *out_price_ticks);

// The exported function cannot declare the query as const.
static inline void risk_go_set_liquidation_price(risk_account_snapshot_t *snapshot, void *user_data) {
    snapshot->liquidation_price = (risk_liquidation_price_fn)riskGoLiquidationPrice;
    snapshot->liquidation_user_data = user_data;
}
*/
import "C"

import (
	"fmt"
	"runtime/cgo"
	"unsafe"
)

// LiquidationAnswer tells what the host knows about a liquidation price.
type LiquidationAnswer uint32

const (
	// LiquidationUnknown means that the host does not know the price now.
	LiquidationUnknown LiquidationAnswer = C.RISK_LIQUIDATION_UNKNOWN
	// LiquidationAtPrice means that the position is liquidated at the returned price.
	LiquidationAtPrice LiquidationAnswer = C.RISK_LIQUIDATION_AT_PRICE
	// LiquidationNotLiquidatable means that no price of the instrument liquidates the position.
	LiquidationNotLiquidatable LiquidationAnswer = C.RISK_LIQUIDATION_NOT_LIQUIDATABLE
	// LiquidationError means that the price could not be computed.
	LiquidationError LiquidationAnswer = C.RISK_LIQUIDATION_ERROR
)

// RestingOrder is an order or a hold of a LiquidationQuery.
type RestingOrder struct {
	InstrumentID    uint64
	Kind            InstrumentKind
	Side            Side
	QtyLots         uint64
	LimitPriceTicks U128
	MarkPriceTicks  U128
	IndexPriceTicks U128
}

// LiquidationQuery is the state whose liquidation price is asked for: one bucket and one of its
// positions. CollateralQuanta is the equity at the marks of Positions, after the fills that the
// state assumes and their cost, OrderCostQuanta. BasisQuanta is zero in every position. The
// query and its slices are valid only during the call.
type LiquidationQuery struct {
	AccountID        uint64
	Bucket           MarginBucket
	PoolID           uint64
	AssetID          uint64
	CashQuantum      U128
	CollateralQuanta I128
	OrderCostQuanta  I128
	FeeTreatment     FeeTreatment
	Positions        []PositionEntry
	// Target is the index in Positions of the position whose price is asked for.
	Target int
	// RestingOrders is for reference: the fills that matter are already in Positions.
	RestingOrders []RestingOrder
	Leverages     []AccountLeverage
}

// LiquidationPriceFunc computes the liquidation price of q.Positions[q.Target]. The price counts
// only with LiquidationAtPrice and is rounded toward the mark. It must not use the gate that is
// evaluating nor the scratch of the call. A panic counts as LiquidationError.
type LiquidationPriceFunc func(q *LiquidationQuery) (price U128, answer LiquidationAnswer)

// liquidationSource keeps the function of the last staged snapshot and the buffers of its query.
type liquidationSource struct {
	price LiquidationPriceFunc
	query LiquidationQuery
	// handle is C memory with the cgo.Handle of this value.
	handle *C.uintptr_t
}

func newLiquidationSource() (*liquidationSource, error) {
	handle := (*C.uintptr_t)(C.malloc(C.sizeof_uintptr_t))
	if handle == nil {
		return nil, fmt.Errorf("%w: failed to allocate C handle", ErrInternalPanic)
	}
	s := &liquidationSource{handle: handle}
	*handle = C.uintptr_t(cgo.NewHandle(s))
	return s, nil
}

func (s *liquidationSource) free() {
	cgo.Handle(*s.handle).Delete()
	C.free(unsafe.Pointer(s.handle))
}

// stageLiquidation sets the callback of the staged snapshot. The Go side is created on first use.
func (st *admissionScratchState) stageLiquidation(price LiquidationPriceFunc) error {
	if price == nil {
		if st.liquidation != nil {
			st.liquidation.price = nil
		}
		return nil
	}
	if st.liquidation == nil {
		source, err := newLiquidationSource()
		if err != nil {
			return err
		}
		st.liquidation = source
	}
	st.liquidation.price = price
	C.risk_go_set_liquidation_price(st.snapshot, unsafe.Pointer(st.liquidation.handle))
	return nil
}

func (s *liquidationSource) load(c *C.risk_liquidation_query_t) *LiquidationQuery {
	q := &s.query
	q.AccountID = uint64(c.account_id)
	q.Bucket = MarginBucket{Kind: MarginBucketKind(c.bucket_kind), ID: uint64(c.bucket_id)}
	q.PoolID = uint64(c.pool_id)
	q.AssetID = uint64(c.asset_id)
	q.CashQuantum = fromCU128(c.cash_quantum)
	q.CollateralQuanta = fromCI128(c.collateral_quanta)
	q.OrderCostQuanta = fromCI128(c.order_cost_quanta)
	q.FeeTreatment = FeeTreatment(c.fee_treatment)
	q.Target = int(c.target)
	q.Positions = q.Positions[:0]
	for _, p := range unsafe.Slice(c.positions, int(c.positions_len)) {
		q.Positions = append(q.Positions, PositionEntry{
			InstrumentID:    uint64(p.instrument_id),
			Kind:            InstrumentKind(p.kind),
			PositionLots:    int64(p.position_lots),
			BasisQuanta:     fromCI128(p.basis_quanta),
			MarkPriceTicks:  fromCU128(p.mark_price_ticks),
			IndexPriceTicks: fromCU128(p.index_price_ticks),
			LotSize:         fromCU128(p.lot_size),
			ContractNum:     fromCU128(p.contract_num),
			ContractDen:     fromCU128(p.contract_den),
			TickSize:        fromCU128(p.tick_size),
		})
	}
	q.RestingOrders = q.RestingOrders[:0]
	for _, o := range unsafe.Slice(c.resting_orders, int(c.resting_orders_len)) {
		q.RestingOrders = append(q.RestingOrders, RestingOrder{
			InstrumentID:    uint64(o.instrument_id),
			Kind:            InstrumentKind(o.kind),
			Side:            Side(o.side),
			QtyLots:         uint64(o.qty_lots),
			LimitPriceTicks: fromCU128(o.limit_price_ticks),
			MarkPriceTicks:  fromCU128(o.mark_price_ticks),
			IndexPriceTicks: fromCU128(o.index_price_ticks),
		})
	}
	q.Leverages = q.Leverages[:0]
	for _, l := range unsafe.Slice(c.leverages, int(c.leverages_len)) {
		q.Leverages = append(q.Leverages, AccountLeverage{
			AccountID:    uint64(l.account_id),
			InstrumentID: uint64(l.instrument_id),
			Leverage:     Leverage{Num: uint64(l.leverage.num), Den: uint64(l.leverage.den)},
		})
	}
	return q
}

//export riskGoLiquidationPrice
func riskGoLiquidationPrice(
	userData unsafe.Pointer,
	query *C.risk_liquidation_query_t,
	outPriceTicks *C.risk_u128_t,
) (answer C.risk_liquidation_answer_t) {
	// A panic must not unwind through the gate.
	defer func() {
		if recover() != nil {
			answer = C.RISK_LIQUIDATION_ERROR
		}
	}()
	source, ok := cgo.Handle(*(*C.uintptr_t)(userData)).Value().(*liquidationSource)
	if !ok || source.price == nil {
		return C.RISK_LIQUIDATION_UNKNOWN
	}
	price, known := source.price(source.load(query))
	*outPriceTicks = toCU128(price)
	return C.risk_liquidation_answer_t(known)
}
