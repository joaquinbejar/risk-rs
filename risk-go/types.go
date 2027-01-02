package risk

/*
#cgo pkg-config: risk_ffi
#include <stdlib.h>
#include "risk.h"
#include "risk_go_shims.h"
*/
import "C"

import (
	"encoding/binary"
	"fmt"
	"math"
	"math/big"
	"sync"
	"unsafe"
)

const (
	// ExpectedABIMajor is the C ABI major version targeted by this package.
	ExpectedABIMajor uint32 = 0
	// ExpectedABIMinor is the C ABI minor version targeted by this package.
	ExpectedABIMinor uint32 = 2
	// MaxMonitorActions is the maximum number of actions emitted per RiskMonitor call.
	MaxMonitorActions = int(C.RISK_MONITOR_MAX_ACTIONS)
)

var (
	abiOnce sync.Once
	abiErr  error
)

func checkABICompat(expectedMajor, expectedMinor, actualMajor, actualMinor uint32) error {
	if expectedMajor == 0 {
		if actualMajor != 0 || actualMinor != expectedMinor {
			return &ABIMismatchError{
				ExpectedMajor: expectedMajor,
				ExpectedMinor: expectedMinor,
				ActualMajor:   actualMajor,
				ActualMinor:   actualMinor,
			}
		}
		return nil
	}
	if actualMajor != expectedMajor || actualMinor < expectedMinor {
		return &ABIMismatchError{
			ExpectedMajor: expectedMajor,
			ExpectedMinor: expectedMinor,
			ActualMajor:   actualMajor,
			ActualMinor:   actualMinor,
		}
	}
	return nil
}

func ensureABIVersion() error {
	abiOnce.Do(func() {
		ver := C.risk_abi_version()
		abiErr = checkABICompat(
			ExpectedABIMajor,
			ExpectedABIMinor,
			uint32(ver.major),
			uint32(ver.minor),
		)
	})
	return abiErr
}

// ABIVersionInfo describes the linked risk-ffi C ABI version.
type ABIVersionInfo struct {
	Major        uint32
	Minor        uint32
	Patch        uint32
	FeatureFlags uint32
}

// ABIVersion returns the C ABI version descriptor advertised by risk-ffi.
func ABIVersion() ABIVersionInfo {
	v := C.risk_abi_version()
	return ABIVersionInfo{
		Major:        uint32(v.major),
		Minor:        uint32(v.minor),
		Patch:        uint32(v.patch),
		FeatureFlags: uint32(v.feature_flags),
	}
}

// CrateVersion returns the risk-ffi crate version string.
func CrateVersion() string {
	return C.GoString(C.risk_crate_version())
}

// U128 is an unsigned 128-bit integer (Lo + Hi * 2^64).
type U128 struct {
	Lo uint64
	Hi uint64
}

// I128 is a signed two's-complement 128-bit integer (Lo + Hi * 2^64, Hi < 0 iff negative).
type I128 struct {
	Lo uint64
	Hi int64
}

var (
	twoPow128 = new(big.Int).Lsh(big.NewInt(1), 128)
	minI128   = new(big.Int).Neg(new(big.Int).Lsh(big.NewInt(1), 127))
	maxI128   = new(big.Int).Sub(new(big.Int).Lsh(big.NewInt(1), 127), big.NewInt(1))
)

// U128FromUint64 constructs a U128 from a uint64.
func U128FromUint64(v uint64) U128 {
	return U128{Lo: v, Hi: 0}
}

// U128FromParts constructs a U128 from explicit low and high 64-bit halves.
func U128FromParts(lo, hi uint64) U128 {
	return U128{Lo: lo, Hi: hi}
}

// U128FromBigInt converts a non-negative *big.Int fitting in 128 bits into a U128.
func U128FromBigInt(v *big.Int) (U128, error) {
	if v == nil {
		return U128{}, fmt.Errorf("%w: nil *big.Int for U128", ErrInvalidInput)
	}
	if v.Sign() < 0 {
		return U128{}, fmt.Errorf("%w: negative value for U128", ErrInvalidInput)
	}
	if v.BitLen() > 128 {
		return U128{}, fmt.Errorf("%w: value exceeds 128 bits for U128", ErrArithmeticOverflow)
	}
	var buf [16]byte
	v.FillBytes(buf[:])
	return U128{
		Lo: binary.BigEndian.Uint64(buf[8:16]),
		Hi: binary.BigEndian.Uint64(buf[0:8]),
	}, nil
}

// ToBigInt returns the exact mathematical value of u as a *big.Int.
func (u U128) ToBigInt() *big.Int {
	var buf [16]byte
	binary.BigEndian.PutUint64(buf[0:8], u.Hi)
	binary.BigEndian.PutUint64(buf[8:16], u.Lo)
	return new(big.Int).SetBytes(buf[:])
}

// Uint64 narrows u to uint64, returning false if u exceeds math.MaxUint64.
func (u U128) Uint64() (uint64, bool) {
	if u.Hi != 0 {
		return 0, false
	}
	return u.Lo, true
}

// String returns the base-10 string representation of u.
func (u U128) String() string {
	return u.ToBigInt().String()
}

// I128FromInt64 constructs a sign-extended I128 from an int64.
func I128FromInt64(v int64) I128 {
	var hi int64
	if v < 0 {
		hi = -1
	}
	return I128{Lo: uint64(v), Hi: hi}
}

// I128FromParts constructs an I128 from explicit low unsigned and high signed halves.
func I128FromParts(lo uint64, hi int64) I128 {
	return I128{Lo: lo, Hi: hi}
}

// I128FromBigInt converts a *big.Int in [-2^127, 2^127-1] into an I128.
func I128FromBigInt(v *big.Int) (I128, error) {
	if v == nil {
		return I128{}, fmt.Errorf("%w: nil *big.Int for I128", ErrInvalidInput)
	}
	if v.Cmp(maxI128) > 0 || v.Cmp(minI128) < 0 {
		return I128{}, fmt.Errorf("%w: value out of I128 range", ErrArithmeticOverflow)
	}
	var buf [16]byte
	if v.Sign() >= 0 {
		v.FillBytes(buf[:])
	} else {
		tc := new(big.Int).Add(twoPow128, v)
		tc.FillBytes(buf[:])
	}
	return I128{
		Lo: binary.BigEndian.Uint64(buf[8:16]),
		Hi: int64(binary.BigEndian.Uint64(buf[0:8])),
	}, nil
}

// ToBigInt returns the exact mathematical value of i as a *big.Int.
func (i I128) ToBigInt() *big.Int {
	var buf [16]byte
	binary.BigEndian.PutUint64(buf[0:8], uint64(i.Hi))
	binary.BigEndian.PutUint64(buf[8:16], i.Lo)
	n := new(big.Int).SetBytes(buf[:])
	if i.Hi < 0 {
		n.Sub(n, twoPow128)
	}
	return n
}

// Int64 narrows i to int64, returning false if i falls outside [math.MinInt64, math.MaxInt64].
func (i I128) Int64() (int64, bool) {
	if i.Hi == 0 && i.Lo <= math.MaxInt64 {
		return int64(i.Lo), true
	}
	if i.Hi == -1 && i.Lo >= 1<<63 {
		return int64(i.Lo), true
	}
	return 0, false
}

// String returns the base-10 string representation of i.
func (i I128) String() string {
	return i.ToBigInt().String()
}

func toCU128(v U128) C.risk_u128_t {
	return C.risk_u128_t{lo: C.uint64_t(v.Lo), hi: C.uint64_t(v.Hi)}
}

func fromCU128(v C.risk_u128_t) U128 {
	return U128{Lo: uint64(v.lo), Hi: uint64(v.hi)}
}

func toCI128(v I128) C.risk_i128_t {
	return C.risk_i128_t{lo: C.uint64_t(v.Lo), hi: C.int64_t(v.Hi)}
}

func fromCI128(v C.risk_i128_t) I128 {
	return I128{Lo: uint64(v.lo), Hi: int64(v.hi)}
}

func boolToU8(b bool) C.uint8_t {
	if b {
		return 1
	}
	return 0
}

func allocErrDetail() (*C.risk_error_detail_t, error) {
	p := (*C.risk_error_detail_t)(C.calloc(1, C.sizeof_risk_error_detail_t))
	if p == nil {
		return nil, fmt.Errorf("%w: failed to allocate C error detail buffer", ErrInternalPanic)
	}
	return p, nil
}

func freeErrDetail(p *C.risk_error_detail_t) {
	if p != nil {
		C.free(unsafe.Pointer(p))
	}
}

const maxSafeCAllocBytes = C.size_t(math.MaxInt)

func checkedCAllocBytes(count int, elemSize C.size_t, label string) (C.size_t, error) {
	if count < 0 {
		return 0, fmt.Errorf("%w: negative %s", ErrInvalidInput, label)
	}
	if elemSize == 0 {
		return 0, nil
	}
	maxCount := maxSafeCAllocBytes / elemSize
	if C.size_t(count) > maxCount {
		return 0, fmt.Errorf("%w: %s %d exceeds max safe capacity %d", ErrInvalidInput, label, count, uint64(maxCount))
	}
	return C.size_t(count) * elemSize, nil
}

// Side represents trade direction.
type Side uint32

const (
	SideBuy  Side = C.RISK_SIDE_BUY
	SideSell Side = C.RISK_SIDE_SELL
)

// InstrumentKind represents instrument asset class.
type InstrumentKind uint32

const (
	InstrumentSpot               InstrumentKind = C.RISK_INSTRUMENT_SPOT
	InstrumentLinearFutureOrPerp InstrumentKind = C.RISK_INSTRUMENT_LINEAR_FUTURE_OR_PERP
	InstrumentOption             InstrumentKind = C.RISK_INSTRUMENT_OPTION
)

// KillSwitchMode represents the operational kill-switch mode.
type KillSwitchMode uint32

const (
	KillSwitchActive     KillSwitchMode = C.RISK_KILL_SWITCH_ACTIVE
	KillSwitchReduceOnly KillSwitchMode = C.RISK_KILL_SWITCH_REDUCE_ONLY
	KillSwitchHalted     KillSwitchMode = C.RISK_KILL_SWITCH_HALTED
)

// ScopeKind identifies a hierarchical risk scope level.
type ScopeKind uint32

const (
	ScopeGlobal     ScopeKind = C.RISK_SCOPE_GLOBAL
	ScopeVenue      ScopeKind = C.RISK_SCOPE_VENUE
	ScopeAccount    ScopeKind = C.RISK_SCOPE_ACCOUNT
	ScopeStrategy   ScopeKind = C.RISK_SCOPE_STRATEGY
	ScopeUnderlying ScopeKind = C.RISK_SCOPE_UNDERLYING
	ScopeInstrument ScopeKind = C.RISK_SCOPE_INSTRUMENT
)

// ScopeKey identifies a specific hierarchical scope instance.
type ScopeKey struct {
	Kind ScopeKind
	ID   uint64
}

func toCScopeKey(k ScopeKey) C.risk_scope_key_t {
	return C.risk_scope_key_t{
		kind: C.risk_scope_kind_t(k.Kind),
		id:   C.uint64_t(k.ID),
	}
}

// PrivilegedOrigin identifies an authorized privileged intervention source.
type PrivilegedOrigin uint32

const (
	PrivilegedLiquidationCloseout PrivilegedOrigin = C.RISK_PRIVILEGED_LIQUIDATION_CLOSEOUT
	PrivilegedAdlForcedMatch      PrivilegedOrigin = C.RISK_PRIVILEGED_ADL_FORCED_MATCH
	PrivilegedAdminIntervention   PrivilegedOrigin = C.RISK_PRIVILEGED_ADMIN_INTERVENTION
)

// FillSubsetSemantics configures resting-order fill subset risk aggregation.
type FillSubsetSemantics uint32

const (
	FillSubsetWorstCase       FillSubsetSemantics = C.RISK_FILL_SUBSET_WORST_CASE
	FillSubsetAllOrdersFilled FillSubsetSemantics = C.RISK_FILL_SUBSET_ALL_ORDERS_FILLED
)

// FeeTreatment configures resting fee accounting semantics.
type FeeTreatment uint32

const (
	FeeTreatmentRestingFeesIncluded FeeTreatment = C.RISK_FEE_TREATMENT_RESTING_FEES_INCLUDED
	FeeTreatmentAdr0014             FeeTreatment = C.RISK_FEE_TREATMENT_ADR0014
)

// OptionBuybackPolicy configures short-option buyback collateral policy.
type OptionBuybackPolicy uint32

const (
	OptionBuybackCollateralDelta        OptionBuybackPolicy = C.RISK_OPTION_BUYBACK_COLLATERAL_DELTA
	OptionBuybackStrictCash             OptionBuybackPolicy = C.RISK_OPTION_BUYBACK_STRICT_CASH
	OptionBuybackPerInstrumentExemption OptionBuybackPolicy = C.RISK_OPTION_BUYBACK_PER_INSTRUMENT_EXEMPTION
)

// StrictCashDefaultPolicy configures default exemption behavior for StrictCash.
type StrictCashDefaultPolicy uint32

const (
	StrictCashAllowPrivilegedOnly StrictCashDefaultPolicy = C.RISK_STRICT_CASH_ALLOW_PRIVILEGED_ONLY
	StrictCashAllowInReduceOnly   StrictCashDefaultPolicy = C.RISK_STRICT_CASH_ALLOW_IN_REDUCE_ONLY
	StrictCashDenyAlways          StrictCashDefaultPolicy = C.RISK_STRICT_CASH_DENY_ALWAYS
)

// KillSwitchActionFilter filters resting orders targeted by CancelAllResting.
type KillSwitchActionFilter uint32

const (
	ActionFilterRiskIncreasingOnly KillSwitchActionFilter = C.RISK_ACTION_FILTER_RISK_INCREASING_ONLY
	ActionFilterAll                KillSwitchActionFilter = C.RISK_ACTION_FILTER_ALL
)

// CommitOutcome describes the 4-way settlement result of AdmissionGate.Commit.
type CommitOutcome uint32

const (
	CommitCommitted                     CommitOutcome = C.RISK_COMMIT_COMMITTED
	CommitRolledBackStale               CommitOutcome = C.RISK_COMMIT_ROLLED_BACK_STALE
	CommitRolledBackResizeTargetMissing CommitOutcome = C.RISK_COMMIT_ROLLED_BACK_RESIZE_TARGET_MISSING
	CommitRolledBackDuplicateOrderID    CommitOutcome = C.RISK_COMMIT_ROLLED_BACK_DUPLICATE_ORDER_ID
)

// FeeModelKind identifies a built-in deterministic fee model.
type FeeModelKind uint32

const (
	FeeZero             FeeModelKind = C.RISK_FEE_ZERO
	FeeProportional     FeeModelKind = C.RISK_FEE_PROPORTIONAL
	FeeUnderlyingCapped FeeModelKind = C.RISK_FEE_UNDERLYING_CAPPED
)

// ActionKind identifies the kind of action emitted by RiskMonitor.
type ActionKind uint32

const (
	ActionSetKillSwitch    ActionKind = C.RISK_ACTION_SET_KILL_SWITCH
	ActionCancelAllResting ActionKind = C.RISK_ACTION_CANCEL_ALL_RESTING
	ActionEmitAlert        ActionKind = C.RISK_ACTION_EMIT_ALERT
)

// AlertCode identifies a RiskMonitor telemetry alert code.
type AlertCode uint32

const (
	AlertNone                   AlertCode = C.RISK_ALERT_NONE
	AlertIntradayDrawdownBreach AlertCode = C.RISK_ALERT_INTRADAY_DRAWDOWN_BREACH
	AlertDailyLossBreach        AlertCode = C.RISK_ALERT_DAILY_LOSS_BREACH
	AlertConsecutiveLosses      AlertCode = C.RISK_ALERT_CONSECUTIVE_LOSSES
	AlertRejectBurst            AlertCode = C.RISK_ALERT_REJECT_BURST
	AlertDeadmanTimeout         AlertCode = C.RISK_ALERT_DEADMAN_TIMEOUT
)

// String returns the canonical static string name of the alert code.
func (c AlertCode) String() string {
	return C.GoString(C.risk_alert_code_str(C.risk_alert_code_t(c)))
}

// RejectReason identifies a domain rejection reason (0 = RejectNone).
type RejectReason uint32

const (
	RejectNone                       RejectReason = C.RISK_REJECT_NONE
	RejectZeroQuantity               RejectReason = C.RISK_REJECT_ZERO_QUANTITY
	RejectKillSwitchHalted           RejectReason = C.RISK_REJECT_KILL_SWITCH_HALTED
	RejectReduceOnlyRequired         RejectReason = C.RISK_REJECT_REDUCE_ONLY_REQUIRED
	RejectOrderQtyExceeded           RejectReason = C.RISK_REJECT_ORDER_QTY_EXCEEDED
	RejectPositionLimitExceeded      RejectReason = C.RISK_REJECT_POSITION_LIMIT_EXCEEDED
	RejectMaxOpenOrdersExceeded      RejectReason = C.RISK_REJECT_MAX_OPEN_ORDERS_EXCEEDED
	RejectArithmeticOverflow         RejectReason = C.RISK_REJECT_ARITHMETIC_OVERFLOW
	RejectOrderNotionalExceeded      RejectReason = C.RISK_REJECT_ORDER_NOTIONAL_EXCEEDED
	RejectGrossNotionalExceeded      RejectReason = C.RISK_REJECT_GROSS_NOTIONAL_EXCEEDED
	RejectNetNotionalExceeded        RejectReason = C.RISK_REJECT_NET_NOTIONAL_EXCEEDED
	RejectLeverageExceeded           RejectReason = C.RISK_REJECT_LEVERAGE_EXCEEDED
	RejectRateLimitExceeded          RejectReason = C.RISK_REJECT_RATE_LIMIT_EXCEEDED
	RejectOtrLimitExceeded           RejectReason = C.RISK_REJECT_OTR_LIMIT_EXCEEDED
	RejectPriceBandExceeded          RejectReason = C.RISK_REJECT_PRICE_BAND_EXCEEDED
	RejectCircuitBreakerTripped      RejectReason = C.RISK_REJECT_CIRCUIT_BREAKER_TRIPPED
	RejectStaleMarketData            RejectReason = C.RISK_REJECT_STALE_MARKET_DATA
	RejectLookAheadMarketData        RejectReason = C.RISK_REJECT_LOOK_AHEAD_MARKET_DATA
	RejectShortLocateInsufficient    RejectReason = C.RISK_REJECT_SHORT_LOCATE_INSUFFICIENT
	RejectInsufficientCollateral     RejectReason = C.RISK_REJECT_INSUFFICIENT_COLLATERAL
	RejectInsufficientCash           RejectReason = C.RISK_REJECT_INSUFFICIENT_CASH
	RejectGreeksLimitExceeded        RejectReason = C.RISK_REJECT_GREEKS_LIMIT_EXCEEDED
	RejectConcentrationLimitExceeded RejectReason = C.RISK_REJECT_CONCENTRATION_LIMIT_EXCEEDED
	RejectStressBudgetExceeded       RejectReason = C.RISK_REJECT_STRESS_BUDGET_EXCEEDED
	RejectFeeUncertified             RejectReason = C.RISK_REJECT_FEE_UNCERTIFIED
	RejectInvalidState               RejectReason = C.RISK_REJECT_INVALID_STATE
	RejectInstrumentRestricted       RejectReason = C.RISK_REJECT_INSTRUMENT_RESTRICTED
	RejectLeverageAboveMaximum       RejectReason = C.RISK_REJECT_LEVERAGE_ABOVE_MAXIMUM
	RejectInstrumentPoolUnassigned   RejectReason = C.RISK_REJECT_INSTRUMENT_POOL_UNASSIGNED
	RejectPoolValuationMissing       RejectReason = C.RISK_REJECT_POOL_VALUATION_MISSING
	RejectCollateralPoolMismatch     RejectReason = C.RISK_REJECT_COLLATERAL_POOL_MISMATCH
	RejectActionQuotaExceeded        RejectReason = C.RISK_REJECT_ACTION_QUOTA_EXCEEDED
	// RejectOpenOrderLimitExceeded: the volume dependent open order limit is reached.
	RejectOpenOrderLimitExceeded RejectReason = C.RISK_REJECT_OPEN_ORDER_LIMIT_EXCEEDED
	// RejectProtectiveOrderLimitExceeded: the lower threshold for reduce-only and trigger orders is reached.
	RejectProtectiveOrderLimitExceeded RejectReason = C.RISK_REJECT_PROTECTIVE_ORDER_LIMIT_EXCEEDED
	RejectOraclePriceMissing           RejectReason = C.RISK_REJECT_ORACLE_PRICE_MISSING
	RejectMarkPriceMissing             RejectReason = C.RISK_REJECT_MARK_PRICE_MISSING
	RejectLookAheadOraclePrice         RejectReason = C.RISK_REJECT_LOOK_AHEAD_ORACLE_PRICE
	RejectLookAheadMarkPrice           RejectReason = C.RISK_REJECT_LOOK_AHEAD_MARK_PRICE
	RejectStaleOraclePrice             RejectReason = C.RISK_REJECT_STALE_ORACLE_PRICE
	RejectStaleMarkPrice               RejectReason = C.RISK_REJECT_STALE_MARK_PRICE
	RejectMarkOracleBandExceeded       RejectReason = C.RISK_REJECT_MARK_ORACLE_BAND_EXCEEDED
	RejectOracleBandExceeded           RejectReason = C.RISK_REJECT_ORACLE_BAND_EXCEEDED
	RejectMarkBandExceeded             RejectReason = C.RISK_REJECT_MARK_BAND_EXCEEDED
	RejectReduceOnlySessionClosed      RejectReason = C.RISK_REJECT_REDUCE_ONLY_SESSION_CLOSED
	RejectReduceOnlyVenueNotice        RejectReason = C.RISK_REJECT_REDUCE_ONLY_VENUE_NOTICE
	RejectReduceOnlyRulesExpired       RejectReason = C.RISK_REJECT_REDUCE_ONLY_RULES_EXPIRED
	RejectReduceOnlyHostDefined        RejectReason = C.RISK_REJECT_REDUCE_ONLY_HOST_DEFINED
	RejectOpenInterestCapExceeded      RejectReason = C.RISK_REJECT_OPEN_INTEREST_CAP_EXCEEDED
	RejectOpenInterestDataUnavailable  RejectReason = C.RISK_REJECT_OPEN_INTEREST_DATA_UNAVAILABLE
	RejectOpenInterestDataFromFuture   RejectReason = C.RISK_REJECT_OPEN_INTEREST_DATA_FROM_FUTURE
	// RejectMarginModeInUse: the margin mode cannot change while the instrument is in use.
	RejectMarginModeInUse RejectReason = C.RISK_REJECT_MARGIN_MODE_IN_USE
	// RejectMarginModeUnsupported: the operation needs another margin mode.
	RejectMarginModeUnsupported RejectReason = C.RISK_REJECT_MARGIN_MODE_UNSUPPORTED
	// RejectIsolatedWithdrawalNotAllowed: the margin mode does not allow withdrawals.
	RejectIsolatedWithdrawalNotAllowed RejectReason = C.RISK_REJECT_ISOLATED_WITHDRAWAL_NOT_ALLOWED
	// RejectIsolatedMarginInsufficient: the balance of the isolated position does not cover it.
	RejectIsolatedMarginInsufficient RejectReason = C.RISK_REJECT_ISOLATED_MARGIN_INSUFFICIENT
	// RejectLiquidationTooClose: a position would be closer to its liquidation price than allowed.
	RejectLiquidationTooClose RejectReason = C.RISK_REJECT_LIQUIDATION_TOO_CLOSE
	// RejectLiquidationPriceUnknown: the host did not give a liquidation price that is needed.
	RejectLiquidationPriceUnknown RejectReason = C.RISK_REJECT_LIQUIDATION_PRICE_UNKNOWN
	// RejectBeyondLiquidationPrice: a position is, or would be, beyond its liquidation price.
	RejectBeyondLiquidationPrice RejectReason = C.RISK_REJECT_BEYOND_LIQUIDATION_PRICE
	// RejectFundingRateExceeded: the side that pays has reached the maximum funding rate.
	RejectFundingRateExceeded RejectReason = C.RISK_REJECT_FUNDING_RATE_EXCEEDED
	// RejectFundingPaidExceeded: the position has reached the maximum funding paid.
	RejectFundingPaidExceeded RejectReason = C.RISK_REJECT_FUNDING_PAID_EXCEEDED
	// RejectStaleFundingRate: the funding rate is too old.
	RejectStaleFundingRate RejectReason = C.RISK_REJECT_STALE_FUNDING_RATE
	// RejectLookAheadFundingRate: the funding rate is later than the evaluation time.
	RejectLookAheadFundingRate RejectReason = C.RISK_REJECT_LOOK_AHEAD_FUNDING_RATE
)

// String returns the canonical static string name of the reject reason.
func (r RejectReason) String() string {
	return C.GoString(C.risk_reject_reason_str(C.risk_reject_reason_t(r)))
}

// Verdict represents a domain risk check result.
type Verdict struct {
	Approved bool
	Reason   RejectReason
}

func verdictFromC(v C.risk_verdict_t) Verdict {
	return Verdict{
		Approved: v.approved != 0,
		Reason:   RejectReason(v.reject_reason),
	}
}

// Action represents a deterministic action emitted by RiskMonitor.
type Action struct {
	Kind      ActionKind
	Mode      KillSwitchMode
	Filter    KillSwitchActionFilter
	AlertCode AlertCode
	Scope     ScopeKey
}

func actionFromC(a C.risk_action_t) Action {
	return Action{
		Kind:      ActionKind(a.kind),
		Mode:      KillSwitchMode(a.mode),
		Filter:    KillSwitchActionFilter(a.filter),
		AlertCode: AlertCode(a.alert_code),
		Scope: ScopeKey{
			Kind: ScopeKind(a.scope.kind),
			ID:   uint64(a.scope.id),
		},
	}
}

// HoldToken is a process-local, gate-bound admission hold token.
type HoldToken struct {
	GateID   uint64
	RawToken uint64
}

// ReplayToken is a durable recovery token optionally bound to a logical gate ID.
type ReplayToken struct {
	HasLogicalGateID bool
	LogicalGateID    uint64
	RawToken         uint64
}

// OrderLimits configures per-instrument limits for PreTradeGate.
type OrderLimits struct {
	HasMaxOrderQty    bool
	MaxOrderQty       uint64
	HasMaxPositionAbs bool
	MaxPositionAbs    I128
	HasMaxOpenOrders  bool
	MaxOpenOrders     uint32
}

// OrderCheckInput is the order snapshot evaluated by PreTradeGate.
type OrderCheckInput struct {
	Side            Side
	InstrumentID    uint64
	Qty             uint64
	CurrentPosition I128
	OpenOrders      uint32
	RestingReducing uint64
}

// Context specifies the six-level hierarchical scope context.
type Context struct {
	VenueID      uint64
	AccountID    uint64
	StrategyID   uint64
	UnderlyingID uint64
	InstrumentID uint64
}

func toCContext(c Context) C.risk_context_t {
	return C.risk_context_t{
		struct_size:   C.uint32_t(C.sizeof_risk_context_t),
		venue_id:      C.uint64_t(c.VenueID),
		account_id:    C.uint64_t(c.AccountID),
		strategy_id:   C.uint64_t(c.StrategyID),
		underlying_id: C.uint64_t(c.UnderlyingID),
		instrument_id: C.uint64_t(c.InstrumentID),
	}
}

// ScopeAggregateThresholds configures scope-level aggregate thresholds inside ScopeLimits.
type ScopeAggregateThresholds struct {
	HasMaxOpenOrders    bool
	MaxOpenOrders       uint32
	HasMaxPositionAbs   bool
	MaxPositionAbs      I128
	HasMaxGrossNotional bool
	MaxGrossNotional    U128
	HasMaxNetNotional   bool
	MaxNetNotional      U128
	HasMaxLeverageBps   bool
	MaxLeverageBps      uint32
	// HasOpenOrderLimit enables OpenOrderLimit, usually from OpenOrderSchedule.LimitAt.
	HasOpenOrderLimit bool
	OpenOrderLimit    uint32
	// ProtectiveOrderThreshold is the open order count from which reduce-only and trigger orders are rejected.
	HasProtectiveOrderThreshold bool
	ProtectiveOrderThreshold    uint32
	// ReservedProtectiveSlots keeps slots free for reduce-only and trigger orders (0 turns this off).
	ReservedProtectiveSlots uint32
}

// PriceBand limits the distance between an order price and a reference price. The adverse side is
// a buy above the reference or a sell below it; the passive side is the opposite. Values are in
// basis points and must be below 10,000.
type PriceBand struct {
	HasAdverseBps bool
	AdverseBps    uint32
	HasPassiveBps bool
	PassiveBps    uint32
}

// ReferencePriceLimits configures separate limits against the oracle and mark prices of a
// ReferenceQuote. The zero value sets no limit.
type ReferencePriceLimits struct {
	OracleBand           PriceBand
	MarkBand             PriceBand
	HasMarkOracleBandBps bool
	MarkOracleBandBps    uint32
	HasMaxOracleAgeNs    bool
	MaxOracleAgeNs       uint64
	HasMaxMarkAgeNs      bool
	MaxMarkAgeNs         uint64
}

func toCReferencePriceLimits(l ReferencePriceLimits) C.risk_reference_price_limits_t {
	return C.risk_reference_price_limits_t{
		has_oracle_adverse_bps:   boolToU8(l.OracleBand.HasAdverseBps),
		has_oracle_passive_bps:   boolToU8(l.OracleBand.HasPassiveBps),
		has_mark_adverse_bps:     boolToU8(l.MarkBand.HasAdverseBps),
		has_mark_passive_bps:     boolToU8(l.MarkBand.HasPassiveBps),
		has_mark_oracle_band_bps: boolToU8(l.HasMarkOracleBandBps),
		has_max_oracle_age_ns:    boolToU8(l.HasMaxOracleAgeNs),
		has_max_mark_age_ns:      boolToU8(l.HasMaxMarkAgeNs),
		oracle_adverse_bps:       C.uint32_t(l.OracleBand.AdverseBps),
		oracle_passive_bps:       C.uint32_t(l.OracleBand.PassiveBps),
		mark_adverse_bps:         C.uint32_t(l.MarkBand.AdverseBps),
		mark_passive_bps:         C.uint32_t(l.MarkBand.PassiveBps),
		mark_oracle_band_bps:     C.uint32_t(l.MarkOracleBandBps),
		max_oracle_age_ns:        C.uint64_t(l.MaxOracleAgeNs),
		max_mark_age_ns:          C.uint64_t(l.MaxMarkAgeNs),
	}
}

// ScopeLimits configures limits assignable to any scope of HierarchicalGate or AdmissionGate.
type ScopeLimits struct {
	KillSwitch          KillSwitchMode
	HasMaxOrderQty      bool
	MaxOrderQty         uint64
	HasMaxOrderNotional bool
	MaxOrderNotional    U128
	HasPriceBandBps     bool
	PriceBandBps        uint32
	HasMaxMdAgeNs       bool
	MaxMdAgeNs          uint64
	HasOtr              bool
	OtrExemptReduceOnly bool
	OtrFreeAllowance    uint64
	OtrMaxRatio         uint64
	Restricted          bool
	Aggregates          ScopeAggregateThresholds
	ReferencePrices     ReferencePriceLimits
	// HasMinLiquidationDistanceBps turns on MinLiquidationDistanceBps, the minimum distance from
	// the mark to the liquidation price. Only AdmissionGate can check it, with
	// AccountSnapshot.LiquidationPrice.
	HasMinLiquidationDistanceBps bool
	MinLiquidationDistanceBps    uint32
}

func toCScopeLimits(l ScopeLimits) C.risk_scope_limits_t {
	return C.risk_scope_limits_t{
		struct_size:            C.uint32_t(C.sizeof_risk_scope_limits_t),
		kill_switch:            C.risk_kill_switch_mode_t(l.KillSwitch),
		has_max_order_qty:      boolToU8(l.HasMaxOrderQty),
		has_max_order_notional: boolToU8(l.HasMaxOrderNotional),
		has_price_band_bps:     boolToU8(l.HasPriceBandBps),
		has_max_md_age_ns:      boolToU8(l.HasMaxMdAgeNs),
		has_otr:                boolToU8(l.HasOtr),
		restricted:             boolToU8(l.Restricted),
		otr_exempt_reduce_only: boolToU8(l.OtrExemptReduceOnly),
		price_band_bps:         C.uint32_t(l.PriceBandBps),
		max_order_qty:          C.uint64_t(l.MaxOrderQty),
		max_md_age_ns:          C.uint64_t(l.MaxMdAgeNs),
		otr_free_allowance:     C.uint64_t(l.OtrFreeAllowance),
		otr_max_ratio:          C.uint64_t(l.OtrMaxRatio),
		max_order_notional:     toCU128(l.MaxOrderNotional),
		aggregates: C.risk_scope_aggregate_thresholds_t{
			has_max_open_orders:            boolToU8(l.Aggregates.HasMaxOpenOrders),
			has_max_position_abs:           boolToU8(l.Aggregates.HasMaxPositionAbs),
			has_max_gross_notional:         boolToU8(l.Aggregates.HasMaxGrossNotional),
			has_max_net_notional:           boolToU8(l.Aggregates.HasMaxNetNotional),
			has_max_leverage_bps:           boolToU8(l.Aggregates.HasMaxLeverageBps),
			max_open_orders:                C.uint32_t(l.Aggregates.MaxOpenOrders),
			max_leverage_bps:               C.uint32_t(l.Aggregates.MaxLeverageBps),
			max_position_abs:               toCI128(l.Aggregates.MaxPositionAbs),
			max_gross_notional:             toCU128(l.Aggregates.MaxGrossNotional),
			max_net_notional:               toCU128(l.Aggregates.MaxNetNotional),
			has_open_order_limit:           boolToU8(l.Aggregates.HasOpenOrderLimit),
			has_protective_order_threshold: boolToU8(l.Aggregates.HasProtectiveOrderThreshold),
			open_order_limit:               C.uint32_t(l.Aggregates.OpenOrderLimit),
			protective_order_threshold:     C.uint32_t(l.Aggregates.ProtectiveOrderThreshold),
			reserved_protective_slots:      C.uint32_t(l.Aggregates.ReservedProtectiveSlots),
		},
		reference_prices:                 toCReferencePriceLimits(l.ReferencePrices),
		has_min_liquidation_distance_bps: boolToU8(l.HasMinLiquidationDistanceBps),
		min_liquidation_distance_bps:     C.uint32_t(l.MinLiquidationDistanceBps),
	}
}

// ScopeExposure represents a host-provided scope exposure snapshot.
type ScopeExposure struct {
	Scope           ScopeKey
	PositionLots    int64
	GrossNotional   I128
	NetNotional     I128
	HasEquityQuanta bool
	EquityQuanta    I128
}

// NewOrderInput describes an incoming new order for HierarchicalGate and AdmissionGate.
type NewOrderInput struct {
	Kind            InstrumentKind
	Side            Side
	IsCancel        bool
	InstrumentID    uint64
	QtyLots         uint64
	LimitPriceTicks U128
	LotSize         U128
	ContractNum     U128
	ContractDen     U128
	MarkPriceTicks  U128
	IndexPriceTicks U128
	TickSize        U128
	// ReduceOnly and Trigger are the flags the order carries to the venue.
	ReduceOnly bool
	Trigger    bool
}

func toCNewOrderInput(o NewOrderInput) C.risk_new_order_input_t {
	return C.risk_new_order_input_t{
		struct_size:       C.uint32_t(C.sizeof_risk_new_order_input_t),
		kind:              C.risk_instrument_kind_t(o.Kind),
		side:              C.risk_side_t(o.Side),
		is_cancel:         boolToU8(o.IsCancel),
		reduce_only:       boolToU8(o.ReduceOnly),
		trigger:           boolToU8(o.Trigger),
		instrument_id:     C.uint64_t(o.InstrumentID),
		qty_lots:          C.uint64_t(o.QtyLots),
		limit_price_ticks: toCU128(o.LimitPriceTicks),
		lot_size:          toCU128(o.LotSize),
		contract_num:      toCU128(o.ContractNum),
		contract_den:      toCU128(o.ContractDen),
		mark_price_ticks:  toCU128(o.MarkPriceTicks),
		index_price_ticks: toCU128(o.IndexPriceTicks),
		tick_size:         toCU128(o.TickSize),
	}
}

// TimedPrice is a price that always travels with the time it was observed.
type TimedPrice struct {
	PriceTicks  U128
	TimestampNs uint64
}

func toCTimedPrice(present bool, p TimedPrice) C.risk_timed_price_t {
	return C.risk_timed_price_t{
		is_present:   boolToU8(present),
		timestamp_ns: C.uint64_t(p.TimestampNs),
		price_ticks:  toCU128(p.PriceTicks),
	}
}

// ReferenceQuote is a freshness-tagged market reference quote. OraclePrice and MarkPrice carry
// their own timestamps and are used only by ReferencePriceLimits.
type ReferenceQuote struct {
	HasMarkTicks    bool
	HasBestBidTicks bool
	HasBestAskTicks bool
	IndexTicks      U128
	MarkTicks       U128
	BestBidTicks    U128
	BestAskTicks    U128
	TimestampNs     uint64
	HasOraclePrice  bool
	OraclePrice     TimedPrice
	HasMarkPrice    bool
	MarkPrice       TimedPrice
}

func toCReferenceQuote(q *ReferenceQuote) (C.uint8_t, C.risk_reference_quote_t) {
	if q == nil {
		return 0, C.risk_reference_quote_t{}
	}
	return 1, C.risk_reference_quote_t{
		struct_size:        C.uint32_t(C.sizeof_risk_reference_quote_t),
		has_mark_ticks:     boolToU8(q.HasMarkTicks),
		has_best_bid_ticks: boolToU8(q.HasBestBidTicks),
		has_best_ask_ticks: boolToU8(q.HasBestAskTicks),
		index_ticks:        toCU128(q.IndexTicks),
		mark_ticks:         toCU128(q.MarkTicks),
		best_bid_ticks:     toCU128(q.BestBidTicks),
		best_ask_ticks:     toCU128(q.BestAskTicks),
		timestamp_ns:       C.uint64_t(q.TimestampNs),
		oracle_price:       toCTimedPrice(q.HasOraclePrice, q.OraclePrice),
		mark_price:         toCTimedPrice(q.HasMarkPrice, q.MarkPrice),
	}
}

// PositionEntry represents one open position in an AccountSnapshot.
type PositionEntry struct {
	InstrumentID    uint64
	Kind            InstrumentKind
	PositionLots    int64
	BasisQuanta     I128
	MarkPriceTicks  U128
	IndexPriceTicks U128
	LotSize         U128
	ContractNum     U128
	ContractDen     U128
	TickSize        U128
}

// AccountSnapshot represents the host account exposure snapshot for AdmissionGate.
type AccountSnapshot struct {
	HasPositionsVersion bool
	PositionsVersion    uint64
	CashQuanta          I128
	CollateralQuanta    I128
	BaseQuanta          I128
	Positions           []PositionEntry
	// PoolID is the collateral pool of every figure and position above (0 is the default pool).
	PoolID uint64
	// Isolated has one row per instrument in an isolated margin mode. The figures and Positions
	// above must not include them. Without its row, the orders of an isolated instrument are rejected.
	Isolated []IsolatedMargin
	// LiquidationPrice answers for ScopeLimits.MinLiquidationDistanceBps. Without it every price
	// is unknown, so orders that add risk are rejected under that limit.
	LiquidationPrice LiquidationPriceFunc
}

// LinearTier defines one progressive linear margin tier.
type LinearTier struct {
	FloorNotional U128
	ImBps         uint32
	MmBps         uint32
}

// RationalTier defines one progressive margin tier with exact fractional rates,
// such as 1/15 and 1/30. Each rate must satisfy 0 < num <= den.
type RationalTier struct {
	FloorNotional U128
	ImNum         uint64
	ImDen         uint64
	MmNum         uint64
	MmDen         uint64
}

// AdmissionGateConfig configures NewAdmissionGate and NewAdmissionGateRational.
type AdmissionGateConfig struct {
	FillSubsetSemantics     FillSubsetSemantics
	FeeTreatment            FeeTreatment
	OptionBuybackPolicy     OptionBuybackPolicy
	StrictCashDefaultPolicy StrictCashDefaultPolicy
	EnablePrivilegedCap     bool
	HasLogicalGateID        bool
	LogicalGateID           uint64
	CashQuantum             U128
	AccountsCapacity        int
	LinesCapacity           int
	OrdersCapacity          int
	PendingHoldsCapacity    int
}

// FeeModelConfig configures the fee schedule for AdmissionGate calls.
type FeeModelConfig struct {
	Kind               FeeModelKind
	RateBps            uint32
	CapBps             uint32
	TruncateWholeOrder bool
	FlatPerFillQuanta  U128
	LotSize            U128
	ContractNum        U128
	ContractDen        U128
	CashQuantum        U128
}

func toCFeeModelConfig(f FeeModelConfig) C.risk_fee_model_config_t {
	return C.risk_fee_model_config_t{
		struct_size:          C.uint32_t(C.sizeof_risk_fee_model_config_t),
		kind:                 C.risk_fee_model_kind_t(f.Kind),
		rate_bps:             C.uint32_t(f.RateBps),
		cap_bps:              C.uint32_t(f.CapBps),
		truncate_whole_order: boolToU8(f.TruncateWholeOrder),
		flat_per_fill_quanta: toCU128(f.FlatPerFillQuanta),
		lot_size:             toCU128(f.LotSize),
		contract_num:         toCU128(f.ContractNum),
		contract_den:         toCU128(f.ContractDen),
		cash_quantum:         toCU128(f.CashQuantum),
	}
}

// OrderShape defines immutable order attributes passed to AdmissionGate.Resize.
type OrderShape struct {
	Side            Side
	QtyLots         uint64
	LimitPriceTicks U128
	ReduceOnly      bool
	Trigger         bool
}

func toCOrderShape(s OrderShape) C.risk_order_shape_t {
	return C.risk_order_shape_t{
		struct_size:       C.uint32_t(C.sizeof_risk_order_shape_t),
		side:              C.risk_side_t(s.Side),
		qty_lots:          C.uint64_t(s.QtyLots),
		limit_price_ticks: toCU128(s.LimitPriceTicks),
		reduce_only:       boolToU8(s.ReduceOnly),
		trigger:           boolToU8(s.Trigger),
	}
}

// HoldResult is returned by AdmissionGate.Reserve, Resize, and EvaluatePrivileged.
type HoldResult struct {
	Approved     bool
	IsResize     bool
	Reason       RejectReason
	HoldToken    HoldToken
	ReplayToken  ReplayToken
	ReservedCash I128
	ReservedBase U128
}

func holdResultFromC(r C.risk_hold_result_t) HoldResult {
	return HoldResult{
		Approved: r.approved != 0,
		IsResize: r.is_resize != 0,
		Reason:   RejectReason(r.reject_reason),
		HoldToken: HoldToken{
			GateID:   uint64(r.hold_token.gate_id),
			RawToken: uint64(r.hold_token.raw_token),
		},
		ReplayToken: ReplayToken{
			HasLogicalGateID: r.replay_token.has_logical_gate_id != 0,
			LogicalGateID:    uint64(r.replay_token.logical_gate_id),
			RawToken:         uint64(r.replay_token.raw_token),
		},
		ReservedCash: fromCI128(r.reserved_cash),
		ReservedBase: fromCU128(r.reserved_base),
	}
}

// ScopeOrderCount pairs a scope with its host-authoritative open-order count.
type ScopeOrderCount struct {
	Scope ScopeKey
	Count uint32
}

// MonitorConfig configures NewRiskMonitor.
type MonitorConfig struct {
	LossTripMode                 KillSwitchMode
	Scope                        ScopeKey
	HasMaxIntradayDrawdownQuanta bool
	MaxIntradayDrawdownQuanta    I128
	HasMaxDailyLossQuanta        bool
	MaxDailyLossQuanta           I128
	HasMaxConsecutiveLosses      bool
	MaxConsecutiveLosses         uint32
	HasRejectBurstLimit          bool
	RejectBurstLimit             uint32
	RejectBurstWindowNs          uint64
	HasDeadmanTimeoutNs          bool
	DeadmanTimeoutNs             uint64
	CancelIncreasingOnLossTrip   bool
	PreallocRejectWindowRuns     int
}

// OTRConfig configures CheckOTR.
type OTRConfig struct {
	ExemptReduceOnly bool
	FreeAllowance    uint64
	MaxRatio         uint64
}

// DenseScenarioConfig configures NewDenseScenarioCache.
type DenseScenarioConfig struct {
	CashDp              uint32
	ProductScaleK       uint32
	ShortOptionFloorBps uint32
	LinearFloorBps      uint32
	FeeTreatment        FeeTreatment
	NumScenarios        int
	GridMovesBps        []int32
}
