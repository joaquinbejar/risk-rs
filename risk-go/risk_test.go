package risk

import (
	"errors"
	"math"
	"math/big"
	"runtime"
	"strings"
	"sync"
	"testing"
)

func testContext(accountID, instrumentID uint64) Context {
	return Context{
		VenueID:      1,
		AccountID:    accountID,
		StrategyID:   10,
		UnderlyingID: 100,
		InstrumentID: instrumentID,
	}
}

func testPerpOrder(instID uint64, side Side, qty, limitPx, markPx uint64) NewOrderInput {
	return NewOrderInput{
		Kind:            InstrumentLinearFutureOrPerp,
		Side:            side,
		InstrumentID:    instID,
		QtyLots:         qty,
		LimitPriceTicks: U128FromUint64(limitPx),
		LotSize:         U128FromUint64(1),
		ContractNum:     U128FromUint64(1),
		ContractDen:     U128FromUint64(1),
		MarkPriceTicks:  U128FromUint64(markPx),
		IndexPriceTicks: U128FromUint64(markPx),
		TickSize:        U128FromUint64(1),
	}
}

func testGateConfig(pendingCap int, enableCap bool, hasLogical bool, logicalID uint64) AdmissionGateConfig {
	return AdmissionGateConfig{
		FillSubsetSemantics:     FillSubsetWorstCase,
		FeeTreatment:            FeeTreatmentRestingFeesIncluded,
		OptionBuybackPolicy:     OptionBuybackCollateralDelta,
		StrictCashDefaultPolicy: StrictCashAllowPrivilegedOnly,
		EnablePrivilegedCap:     enableCap,
		HasLogicalGateID:        hasLogical,
		LogicalGateID:           logicalID,
		CashQuantum:             U128FromUint64(1),
		AccountsCapacity:        16,
		LinesCapacity:           16,
		OrdersCapacity:          16,
		PendingHoldsCapacity:    pendingCap,
	}
}

func TestABIVersionAndCompatGuard(t *testing.T) {
	info := ABIVersion()
	if info.Major != ExpectedABIMajor || info.Minor != ExpectedABIMinor {
		t.Fatalf("unexpected ABI version: %+v", info)
	}
	if info.FeatureFlags != 0 {
		t.Fatalf("unexpected feature flags: %d", info.FeatureFlags)
	}
	if CrateVersion() == "" {
		t.Fatal("expected non-empty CrateVersion")
	}

	// Pre-1.0: minor must match exactly.
	if err := checkABICompat(0, 2, 0, 2); err != nil {
		t.Fatalf("0.2 vs 0.2 should succeed, got %v", err)
	}
	for _, tc := range [][2]uint32{{0, 0}, {0, 1}, {0, 3}, {1, 0}, {1, 2}} {
		err := checkABICompat(0, 2, tc[0], tc[1])
		if !errors.Is(err, ErrABIMismatch) {
			t.Fatalf("expected ErrABIMismatch for actual=%v, got %v", tc, err)
		}
		var abiMismatch *ABIMismatchError
		if !errors.As(err, &abiMismatch) {
			t.Fatalf("expected *ABIMismatchError, got %T", err)
		}
		if abiMismatch.ActualMajor != tc[0] || abiMismatch.ActualMinor != tc[1] {
			t.Fatalf("mismatch fields wrong: %+v", abiMismatch)
		}
	}

	// Post-1.0: same major and minor >= expected.
	if err := checkABICompat(1, 1, 1, 2); err != nil {
		t.Fatalf("1.2 vs 1.1 should succeed, got %v", err)
	}
	if err := checkABICompat(1, 1, 1, 0); !errors.Is(err, ErrABIMismatch) {
		t.Fatalf("1.0 vs 1.1 should fail, got %v", err)
	}
	if err := checkABICompat(1, 1, 2, 1); !errors.Is(err, ErrABIMismatch) {
		t.Fatalf("2.1 vs 1.1 should fail, got %v", err)
	}
}

func TestU128AndI128Boundaries(t *testing.T) {
	// U128 round-trips
	uMax := U128FromParts(math.MaxUint64, math.MaxUint64)
	uCases := []struct {
		v        U128
		narrowOK bool
		narrow   uint64
	}{
		{U128FromUint64(0), true, 0},
		{U128FromUint64(1), true, 1},
		{U128FromUint64(math.MaxUint64), true, math.MaxUint64},
		{U128FromParts(0, 1), false, 0},
		{U128FromParts(123, 456), false, 0},
		{uMax, false, 0},
	}
	for _, tc := range uCases {
		got, ok := tc.v.Uint64()
		if ok != tc.narrowOK || (ok && got != tc.narrow) {
			t.Fatalf("U128(%+v).Uint64() = (%d, %v), want (%d, %v)", tc.v, got, ok, tc.narrow, tc.narrowOK)
		}
		bi := tc.v.ToBigInt()
		round, err := U128FromBigInt(bi)
		if err != nil || round != tc.v {
			t.Fatalf("U128 round-trip failed for %+v: bi=%s round=%+v err=%v", tc.v, bi, round, err)
		}
		if tc.v.String() != bi.String() {
			t.Fatalf("U128.String mismatch: %q != %q", tc.v.String(), bi.String())
		}
	}

	if _, err := U128FromBigInt(nil); !errors.Is(err, ErrInvalidInput) {
		t.Fatalf("nil U128FromBigInt expected ErrInvalidInput, got %v", err)
	}
	if _, err := U128FromBigInt(big.NewInt(-1)); !errors.Is(err, ErrInvalidInput) {
		t.Fatalf("negative U128FromBigInt expected ErrInvalidInput, got %v", err)
	}
	overU := new(big.Int).Lsh(big.NewInt(1), 128)
	if _, err := U128FromBigInt(overU); !errors.Is(err, ErrArithmeticOverflow) {
		t.Fatalf("2^128 U128FromBigInt expected ErrArithmeticOverflow, got %v", err)
	}

	// I128 round-trips including 2^64 carries, i64::MIN/MAX, i128::MIN/MAX
	iMin := I128FromParts(0, math.MinInt64)
	iMax := I128FromParts(math.MaxUint64, math.MaxInt64)
	iCases := []struct {
		v        I128
		narrowOK bool
		narrow   int64
	}{
		{I128FromInt64(0), true, 0},
		{I128FromInt64(1), true, 1},
		{I128FromInt64(-1), true, -1},
		{I128FromInt64(math.MinInt64), true, math.MinInt64},
		{I128FromInt64(math.MaxInt64), true, math.MaxInt64},
		{I128FromParts(1<<63, 0), false, 0},      // MaxInt64 + 1
		{I128FromParts((1<<63)-1, -1), false, 0}, // MinInt64 - 1
		{I128FromParts(0, 1), false, 0},          // 2^64
		{I128FromParts(0, -1), false, 0},         // -2^64
		{I128FromParts(1, -1), false, 0},         // -2^64 + 1
		{iMin, false, 0},
		{iMax, false, 0},
	}
	for _, tc := range iCases {
		got, ok := tc.v.Int64()
		if ok != tc.narrowOK || (ok && got != tc.narrow) {
			t.Fatalf("I128(%+v).Int64() = (%d, %v), want (%d, %v)", tc.v, got, ok, tc.narrow, tc.narrowOK)
		}
		bi := tc.v.ToBigInt()
		round, err := I128FromBigInt(bi)
		if err != nil || round != tc.v {
			t.Fatalf("I128 round-trip failed for %+v: bi=%s round=%+v err=%v", tc.v, bi, round, err)
		}
	}

	if _, err := I128FromBigInt(nil); !errors.Is(err, ErrInvalidInput) {
		t.Fatalf("nil I128FromBigInt expected ErrInvalidInput, got %v", err)
	}
	tooLow := new(big.Int).Sub(iMin.ToBigInt(), big.NewInt(1))
	if _, err := I128FromBigInt(tooLow); !errors.Is(err, ErrArithmeticOverflow) {
		t.Fatalf("below i128::MIN expected ErrArithmeticOverflow, got %v", err)
	}
	tooHigh := new(big.Int).Add(iMax.ToBigInt(), big.NewInt(1))
	if _, err := I128FromBigInt(tooHigh); !errors.Is(err, ErrArithmeticOverflow) {
		t.Fatalf("above i128::MAX expected ErrArithmeticOverflow, got %v", err)
	}
}

func TestRejectReasonAndCommitOutcomeCoverage(t *testing.T) {
	reasons := []RejectReason{
		RejectNone,
		RejectZeroQuantity,
		RejectKillSwitchHalted,
		RejectReduceOnlyRequired,
		RejectOrderQtyExceeded,
		RejectPositionLimitExceeded,
		RejectMaxOpenOrdersExceeded,
		RejectArithmeticOverflow,
		RejectOrderNotionalExceeded,
		RejectGrossNotionalExceeded,
		RejectNetNotionalExceeded,
		RejectLeverageExceeded,
		RejectRateLimitExceeded,
		RejectOtrLimitExceeded,
		RejectPriceBandExceeded,
		RejectCircuitBreakerTripped,
		RejectStaleMarketData,
		RejectLookAheadMarketData,
		RejectShortLocateInsufficient,
		RejectInsufficientCollateral,
		RejectInsufficientCash,
		RejectGreeksLimitExceeded,
		RejectConcentrationLimitExceeded,
		RejectStressBudgetExceeded,
		RejectFeeUncertified,
		RejectInvalidState,
		RejectInstrumentRestricted,
		RejectLeverageAboveMaximum,
	}
	if len(reasons) != 28 {
		t.Fatalf("expected 28 consecutive reject reasons (0..27), got %d", len(reasons))
	}
	codes := make([]int, 0, len(reasons)+22)
	for i := range reasons {
		codes = append(codes, i)
	}
	// Codes 28, 32..34, 47, 52 and 53 are not assigned.
	reasons = append(reasons,
		RejectInstrumentPoolUnassigned,
		RejectPoolValuationMissing,
		RejectCollateralPoolMismatch,
		RejectActionQuotaExceeded,
		RejectOpenOrderLimitExceeded,
		RejectProtectiveOrderLimitExceeded,
		RejectOraclePriceMissing,
		RejectMarkPriceMissing,
		RejectLookAheadOraclePrice,
		RejectLookAheadMarkPrice,
		RejectStaleOraclePrice,
		RejectStaleMarkPrice,
		RejectMarkOracleBandExceeded,
		RejectOracleBandExceeded,
		RejectMarkBandExceeded,
		RejectReduceOnlySessionClosed,
		RejectReduceOnlyVenueNotice,
		RejectReduceOnlyRulesExpired,
		RejectReduceOnlyHostDefined,
		RejectOpenInterestCapExceeded,
		RejectOpenInterestDataUnavailable,
		RejectOpenInterestDataFromFuture,
		RejectMarginModeInUse,
		RejectMarginModeUnsupported,
		RejectIsolatedWithdrawalNotAllowed,
		RejectIsolatedMarginInsufficient,
		RejectLiquidationTooClose,
		RejectLiquidationPriceUnknown,
		RejectBeyondLiquidationPrice,
		RejectFundingRateExceeded,
		RejectFundingPaidExceeded,
		RejectStaleFundingRate,
		RejectLookAheadFundingRate,
	)
	codes = append(codes, 29, 30, 31, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 48, 49, 50, 51, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67)
	for i, r := range reasons {
		if int(r) != codes[i] {
			t.Fatalf("expected reason[%d] == %d, got %d", i, codes[i], r)
		}
		s := r.String()
		if s == "" || s == "UNKNOWN" {
			t.Fatalf("invalid string for RejectReason(%d): %q", r, s)
		}
	}
	if CommitCommitted != 0 || CommitRolledBackStale != 1 ||
		CommitRolledBackResizeTargetMissing != 2 || CommitRolledBackDuplicateOrderID != 3 {
		t.Fatal("CommitOutcome constants out of sync with C ABI")
	}
}

func TestZeroValueAndCopyThenDoubleClose(t *testing.T) {
	// 1. Zero-value handles: Close() is nil, use returns ErrClosed.
	var zPre PreTradeGate
	if err := zPre.Close(); err != nil {
		t.Fatalf("zero PreTradeGate.Close: %v", err)
	}
	if _, err := zPre.GlobalMode(); !errors.Is(err, ErrClosed) {
		t.Fatalf("zero PreTradeGate.GlobalMode: %v", err)
	}

	var zHG HierarchicalGate
	if err := zHG.Close(); err != nil {
		t.Fatalf("zero HierarchicalGate.Close: %v", err)
	}
	if _, err := zHG.ConfigEpoch(); !errors.Is(err, ErrClosed) {
		t.Fatalf("zero HierarchicalGate.ConfigEpoch: %v", err)
	}

	var zGate AdmissionGate
	if err := zGate.Close(); err != nil {
		t.Fatalf("zero AdmissionGate.Close: %v", err)
	}
	if _, err := zGate.GateID(); !errors.Is(err, ErrClosed) {
		t.Fatalf("zero AdmissionGate.GateID: %v", err)
	}

	var zCap PrivilegedCap
	if err := zCap.Close(); err != nil {
		t.Fatalf("zero PrivilegedCap.Close: %v", err)
	}

	var zScratch AdmissionScratch
	if err := zScratch.Close(); err != nil {
		t.Fatalf("zero AdmissionScratch.Close: %v", err)
	}
	if err := zScratch.EnsureCapacity(1, 1); !errors.Is(err, ErrClosed) {
		t.Fatalf("zero AdmissionScratch.EnsureCapacity: %v", err)
	}

	var zMon RiskMonitor
	if err := zMon.Close(); err != nil {
		t.Fatalf("zero RiskMonitor.Close: %v", err)
	}
	if _, err := zMon.CurrentMode(); !errors.Is(err, ErrClosed) {
		t.Fatalf("zero RiskMonitor.CurrentMode: %v", err)
	}

	var zSC DenseScenarioCache
	if err := zSC.Close(); err != nil {
		t.Fatalf("zero DenseScenarioCache.Close: %v", err)
	}
	if _, err := zSC.CurrentB(); !errors.Is(err, ErrClosed) {
		t.Fatalf("zero DenseScenarioCache.CurrentB: %v", err)
	}

	var zTB TokenBucket
	if err := zTB.Close(); err != nil {
		t.Fatalf("zero TokenBucket.Close: %v", err)
	}
	if _, err := zTB.WholeTokens(); !errors.Is(err, ErrClosed) {
		t.Fatalf("zero TokenBucket.WholeTokens: %v", err)
	}

	var zRW RingWindow
	if err := zRW.Close(); err != nil {
		t.Fatalf("zero RingWindow.Close: %v", err)
	}
	if _, err := zRW.CurrentCount(); !errors.Is(err, ErrClosed) {
		t.Fatalf("zero RingWindow.CurrentCount: %v", err)
	}

	var zBW BucketedWindow
	if err := zBW.Close(); err != nil {
		t.Fatalf("zero BucketedWindow.Close: %v", err)
	}
	if _, err := zBW.Check(1, false); !errors.Is(err, ErrClosed) {
		t.Fatalf("zero BucketedWindow.Check: %v", err)
	}

	var zBT BorrowTracker
	if err := zBT.Close(); err != nil {
		t.Fatalf("zero BorrowTracker.Close: %v", err)
	}
	if _, err := zBT.AllocatedBorrow(1, 1); !errors.Is(err, ErrClosed) {
		t.Fatalf("zero BorrowTracker.AllocatedBorrow: %v", err)
	}

	var zLB LuldBreaker
	if err := zLB.Close(); err != nil {
		t.Fatalf("zero LuldBreaker.Close: %v", err)
	}
	if _, err := zLB.IsHalted(1); !errors.Is(err, ErrClosed) {
		t.Fatalf("zero LuldBreaker.IsHalted: %v", err)
	}

	// 2. Copy-then-double-close + use-after-close on PreTradeGate
	preA, err := NewPreTradeGate()
	if err != nil {
		t.Fatalf("NewPreTradeGate: %v", err)
	}
	preB := *preA
	if err := preA.Close(); err != nil {
		t.Fatalf("preA.Close: %v", err)
	}
	if err := preB.Close(); err != nil {
		t.Fatalf("preB.Close: %v", err)
	}
	if _, err := preB.Evaluate(OrderCheckInput{Side: SideBuy, InstrumentID: 1, Qty: 1}); !errors.Is(err, ErrClosed) {
		t.Fatalf("expected ErrClosed on copied PreTradeGate after Close, got %v", err)
	}

	// 3. Copy-then-double-close + use-after-close on RiskMonitor
	monA, err := NewRiskMonitor(MonitorConfig{
		LossTripMode: KillSwitchReduceOnly,
		Scope:        ScopeKey{Kind: ScopeGlobal},
	}, I128FromInt64(1000), 0)
	if err != nil {
		t.Fatalf("NewRiskMonitor: %v", err)
	}
	monB := *monA
	if err := monA.Close(); err != nil {
		t.Fatalf("monA.Close: %v", err)
	}
	if err := monB.Close(); err != nil {
		t.Fatalf("monB.Close: %v", err)
	}
	if _, _, err := monB.OnReject(10); !errors.Is(err, ErrClosed) {
		t.Fatalf("expected ErrClosed on copied RiskMonitor after Close, got %v", err)
	}

	// 4. Copy-then-double-close + use-after-close on AdmissionScratch
	scA, err := NewAdmissionScratch(4, 4)
	if err != nil {
		t.Fatalf("NewAdmissionScratch: %v", err)
	}
	scB := *scA
	if err := scA.Close(); err != nil {
		t.Fatalf("scA.Close: %v", err)
	}
	if err := scB.Close(); err != nil {
		t.Fatalf("scB.Close: %v", err)
	}
	if err := scB.EnsureCapacity(8, 8); !errors.Is(err, ErrClosed) {
		t.Fatalf("expected ErrClosed on copied AdmissionScratch after Close, got %v", err)
	}

	// 5. Copy-then-double-close + use-after-close on AdmissionGate & PrivilegedCap
	//    (Also verifies PrivilegedCap can close BEFORE or AFTER its owning AdmissionGate).
	tiers := []LinearTier{{FloorNotional: U128FromUint64(0), ImBps: 1000, MmBps: 500}}
	ag1, cap1, err := NewAdmissionGate(testGateConfig(4, true, true, 11), tiers)
	if err != nil {
		t.Fatalf("NewAdmissionGate: %v", err)
	}
	liveScratch, err := NewAdmissionScratch(2, 2)
	if err != nil {
		t.Fatalf("NewAdmissionScratch: %v", err)
	}
	defer liveScratch.Close()

	// Closed scratch passed to Reserve returns ErrClosed
	ctx := testContext(1, 1)
	ord := testPerpOrder(1, SideBuy, 1, 100, 100)
	snap := AccountSnapshot{CashQuanta: I128FromInt64(10000), CollateralQuanta: I128FromInt64(10000)}
	feeZero := FeeModelConfig{Kind: FeeZero}
	if _, err := ag1.Reserve(ctx, ord, snap, nil, feeZero, nil, 1, &scB); !errors.Is(err, ErrClosed) {
		t.Fatalf("expected ErrClosed with closed AdmissionScratch, got %v", err)
	}

	// Close cap1 via copy BEFORE ag1
	cap1Copy := *cap1
	if err := cap1.Close(); err != nil {
		t.Fatalf("cap1.Close: %v", err)
	}
	if err := cap1Copy.Close(); err != nil {
		t.Fatalf("cap1Copy.Close: %v", err)
	}
	if _, err := ag1.EvaluatePrivileged(&cap1Copy, PrivilegedLiquidationCloseout, ctx, ord, snap, feeZero, liveScratch); !errors.Is(err, ErrClosed) {
		t.Fatalf("expected ErrClosed using copied closed PrivilegedCap, got %v", err)
	}

	ag1Copy := *ag1
	if err := ag1.Close(); err != nil {
		t.Fatalf("ag1.Close: %v", err)
	}
	if err := ag1Copy.Close(); err != nil {
		t.Fatalf("ag1Copy.Close: %v", err)
	}
	if _, _, err := ag1Copy.AccountReserved(1); !errors.Is(err, ErrClosed) {
		t.Fatalf("expected ErrClosed on copied AdmissionGate after Close, got %v", err)
	}

	// Now verify closing AdmissionGate BEFORE PrivilegedCap
	ag2, cap2, err := NewAdmissionGate(testGateConfig(4, true, false, 0), tiers)
	if err != nil {
		t.Fatalf("NewAdmissionGate 2: %v", err)
	}
	if err := ag2.Close(); err != nil {
		t.Fatalf("ag2.Close: %v", err)
	}
	if err := cap2.Close(); err != nil {
		t.Fatalf("cap2.Close after ag2.Close: %v", err)
	}
}

func TestPreTradeGate(t *testing.T) {
	gate, err := NewPreTradeGate()
	if err != nil {
		t.Fatalf("NewPreTradeGate: %v", err)
	}
	defer gate.Close()

	if err := gate.SetLimits(7, OrderLimits{
		HasMaxOrderQty:    true,
		MaxOrderQty:       100,
		HasMaxPositionAbs: true,
		MaxPositionAbs:    I128FromParts(0, 1), // 2^64
		HasMaxOpenOrders:  true,
		MaxOpenOrders:     4,
	}); err != nil {
		t.Fatalf("SetLimits: %v", err)
	}

	// -2^64 + 1 + Buy 1 -> -2^64 + 2 (approved)
	v, err := gate.Evaluate(OrderCheckInput{
		Side:            SideBuy,
		InstrumentID:    7,
		Qty:             1,
		CurrentPosition: I128FromParts(1, -1),
	})
	if err != nil || !v.Approved || v.Reason != RejectNone {
		t.Fatalf("unexpected verdict: %+v, err=%v", v, err)
	}

	// Sell 2 -> -2^64 - 1 (exceeds 2^64)
	v, err = gate.Evaluate(OrderCheckInput{
		Side:            SideSell,
		InstrumentID:    7,
		Qty:             2,
		CurrentPosition: I128FromParts(1, -1),
	})
	if err != nil || v.Approved || v.Reason != RejectPositionLimitExceeded {
		t.Fatalf("expected RejectPositionLimitExceeded, got %+v, err=%v", v, err)
	}

	// i128::MAX + Buy 1 -> RejectArithmeticOverflow
	v, err = gate.Evaluate(OrderCheckInput{
		Side:            SideBuy,
		InstrumentID:    7,
		Qty:             1,
		CurrentPosition: I128FromParts(math.MaxUint64, math.MaxInt64),
	})
	if err != nil || v.Approved || v.Reason != RejectArithmeticOverflow {
		t.Fatalf("expected RejectArithmeticOverflow, got %+v, err=%v", v, err)
	}

	// ReduceOnly
	if err := gate.SetInstrumentMode(7, KillSwitchReduceOnly); err != nil {
		t.Fatalf("SetInstrumentMode: %v", err)
	}
	v, err = gate.Evaluate(OrderCheckInput{
		Side:            SideSell,
		InstrumentID:    7,
		Qty:             5,
		CurrentPosition: I128FromInt64(-10),
	})
	if err != nil || v.Approved || v.Reason != RejectReduceOnlyRequired {
		t.Fatalf("expected RejectReduceOnlyRequired, got %+v, err=%v", v, err)
	}

	// Global Halted
	if err := gate.SetGlobalMode(KillSwitchHalted); err != nil {
		t.Fatalf("SetGlobalMode: %v", err)
	}
	mode, err := gate.GlobalMode()
	if err != nil || mode != KillSwitchHalted {
		t.Fatalf("GlobalMode = (%v, %v), want Halted", mode, err)
	}
	v, err = gate.Evaluate(OrderCheckInput{
		Side:            SideBuy,
		InstrumentID:    7,
		Qty:             5,
		CurrentPosition: I128FromInt64(-10),
	})
	if err != nil || v.Approved || v.Reason != RejectKillSwitchHalted {
		t.Fatalf("expected RejectKillSwitchHalted, got %+v, err=%v", v, err)
	}
}

func TestHierarchicalGateAndFailClosedExposure(t *testing.T) {
	hg, err := NewHierarchicalGate()
	if err != nil {
		t.Fatalf("NewHierarchicalGate: %v", err)
	}
	defer hg.Close()

	if err := hg.SetLimits(ScopeKey{Kind: ScopeGlobal}, ScopeLimits{
		KillSwitch:      KillSwitchActive,
		HasMaxOrderQty:  true,
		MaxOrderQty:     40,
		HasPriceBandBps: true,
		PriceBandBps:    500,
		HasMaxMdAgeNs:   true,
		MaxMdAgeNs:      2_000_000_000,
	}); err != nil {
		t.Fatalf("SetLimits global: %v", err)
	}

	acctScope := ScopeKey{Kind: ScopeAccount, ID: 1}
	if err := hg.SetLimits(acctScope, ScopeLimits{
		KillSwitch:     KillSwitchActive,
		HasMaxOrderQty: true,
		MaxOrderQty:    100,
		Aggregates: ScopeAggregateThresholds{
			HasMaxGrossNotional: true,
			MaxGrossNotional:    U128FromUint64(50_000),
		},
	}); err != nil {
		t.Fatalf("SetLimits acct: %v", err)
	}

	ctx := testContext(1, 1)
	order := testPerpOrder(1, SideBuy, 25, 1020, 1000) // notional = 25,500
	quote := &ReferenceQuote{
		HasMarkTicks: true,
		IndexTicks:   U128FromUint64(1000),
		MarkTicks:    U128FromUint64(1000),
		TimestampNs:  9_500_000_000,
	}

	// Missing exposure fails closed -> RejectInvalidState
	v, err := hg.Evaluate(ctx, order, I128FromInt64(0), 0, nil, quote, 10_000_000_000)
	if err != nil || v.Approved || v.Reason != RejectInvalidState {
		t.Fatalf("missing exposure expected RejectInvalidState, got %+v, err=%v", v, err)
	}

	// Gross notional 49,000 + 25,500 > 50,000 -> RejectGrossNotionalExceeded
	exp := []ScopeExposure{{Scope: acctScope, GrossNotional: I128FromInt64(49_000)}}
	v, err = hg.Evaluate(ctx, order, I128FromInt64(0), 0, exp, quote, 10_000_000_000)
	if err != nil || v.Approved || v.Reason != RejectGrossNotionalExceeded {
		t.Fatalf("expected RejectGrossNotionalExceeded, got %+v, err=%v", v, err)
	}

	// Explicit 0 exposure -> approved
	exp[0].GrossNotional = I128FromInt64(0)
	v, err = hg.Evaluate(ctx, order, I128FromInt64(0), 0, exp, quote, 10_000_000_000)
	if err != nil || !v.Approved {
		t.Fatalf("expected approved with explicit 0 exposure, got %+v, err=%v", v, err)
	}

	// Duplicate scope keys -> ErrInvalidInput
	dups := []ScopeExposure{exp[0], exp[0]}
	if _, err := hg.Evaluate(ctx, order, I128FromInt64(0), 0, dups, quote, 10_000_000_000); !errors.Is(err, ErrInvalidInput) {
		t.Fatalf("expected ErrInvalidInput on duplicate scope keys, got %v", err)
	}

	// SetMode preserves limits
	if err := hg.SetMode(acctScope, KillSwitchHalted); err != nil {
		t.Fatalf("SetMode: %v", err)
	}
	v, err = hg.Evaluate(ctx, order, I128FromInt64(0), 0, exp, quote, 10_000_000_000)
	if err != nil || v.Approved || v.Reason != RejectKillSwitchHalted {
		t.Fatalf("expected RejectKillSwitchHalted, got %+v, err=%v", v, err)
	}
	epoch, err := hg.ConfigEpoch()
	if err != nil || epoch == 0 {
		t.Fatalf("ConfigEpoch = (%d, %v)", epoch, err)
	}
}

func TestRateLimitersBorrowLuldAndOTR(t *testing.T) {
	// TokenBucket
	tb, err := NewTokenBucket(5, 10, 0, true)
	if err != nil {
		t.Fatalf("NewTokenBucket: %v", err)
	}
	defer tb.Close()
	if ok, err := tb.TryConsume(0, 5, false); err != nil || !ok {
		t.Fatalf("TryConsume 5: %v, %v", ok, err)
	}
	if ok, err := tb.TryConsume(0, 1, false); err != nil || ok {
		t.Fatalf("TryConsume empty: %v, %v", ok, err)
	}
	if ok, err := tb.TryConsume(0, 1, true); err != nil || !ok {
		t.Fatalf("TryConsume cancel exempt: %v, %v", ok, err)
	}
	if err := tb.Refill(500_000_000); err != nil {
		t.Fatalf("Refill: %v", err)
	}
	if whole, err := tb.WholeTokens(); err != nil || whole != 5 {
		t.Fatalf("WholeTokens = (%d, %v), want 5", whole, err)
	}
	if scaled, err := tb.ScaledTokens(); err != nil || scaled != U128FromUint64(5_000_000_000) {
		t.Fatalf("ScaledTokens = (%+v, %v)", scaled, err)
	}

	// RingWindow
	rw, err := NewRingWindow(2, 1000, true)
	if err != nil {
		t.Fatalf("NewRingWindow: %v", err)
	}
	defer rw.Close()
	if ok, err := rw.Check(100, false); err != nil || !ok {
		t.Fatalf("rw check 1: %v, %v", ok, err)
	}
	if ok, err := rw.Check(200, false); err != nil || !ok {
		t.Fatalf("rw check 2: %v, %v", ok, err)
	}
	if ok, err := rw.Check(300, false); err != nil || ok {
		t.Fatalf("rw check 3 should be denied: %v, %v", ok, err)
	}
	if ok, err := rw.CheckAndRecord(1100, false); err != nil || !ok {
		t.Fatalf("rw check 4: %v, %v", ok, err)
	}
	if cnt, err := rw.CurrentCount(); err != nil || cnt != 2 {
		t.Fatalf("rw CurrentCount = (%d, %v), want 2", cnt, err)
	}

	// BucketedWindow
	bw, err := NewBucketedWindow(2, 1000, 10, false)
	if err != nil {
		t.Fatalf("NewBucketedWindow: %v", err)
	}
	defer bw.Close()
	if ok, err := bw.Check(100, false); err != nil || !ok {
		t.Fatalf("bw check 1: %v, %v", ok, err)
	}
	if ok, err := bw.Check(150, false); err != nil || !ok {
		t.Fatalf("bw check 2: %v, %v", ok, err)
	}
	if ok, err := bw.Check(200, false); err != nil || ok {
		t.Fatalf("bw check 3 should be denied: %v, %v", ok, err)
	}

	// CheckOTR
	otr := OTRConfig{ExemptReduceOnly: true, FreeAllowance: 2, MaxRatio: 3}
	if ok, err := CheckOTR(4, 1, otr, false, false); err != nil || !ok {
		t.Fatalf("CheckOTR(4,1) = (%v, %v)", ok, err)
	}
	if ok, err := CheckOTR(5, 1, otr, false, false); err != nil || ok {
		t.Fatalf("CheckOTR(5,1) = (%v, %v)", ok, err)
	}
	if ok, err := CheckOTR(5, 1, otr, false, true); err != nil || !ok {
		t.Fatalf("CheckOTR(5,1, reduceOnly) = (%v, %v)", ok, err)
	}
	if ok, err := CheckOTR(1, 1, OTRConfig{MaxRatio: 0}, false, false); err != nil || ok {
		t.Fatalf("CheckOTR(1,1, maxRatio=0) = (%v, %v), want (false, nil)", ok, err)
	}

	// BorrowTracker
	bt, err := NewBorrowTracker()
	if err != nil {
		t.Fatalf("NewBorrowTracker: %v", err)
	}
	defer bt.Close()
	if err := bt.SetAllocatedBorrow(1, 9, 50); err != nil {
		t.Fatalf("SetAllocatedBorrow: %v", err)
	}
	if qty, err := bt.AllocatedBorrow(1, 9); err != nil || qty != 50 {
		t.Fatalf("AllocatedBorrow = (%d, %v), want 50", qty, err)
	}
	v, err := bt.CheckShortLocate(1, 9, I128FromInt64(-10), 20, 20)
	if err != nil || !v.Approved {
		t.Fatalf("CheckShortLocate ok: %+v, %v", v, err)
	}
	v, err = bt.CheckShortLocate(1, 9, I128FromInt64(-10), 20, 21)
	if err != nil || v.Approved || v.Reason != RejectShortLocateInsufficient {
		t.Fatalf("CheckShortLocate deny: %+v, %v", v, err)
	}

	// LuldBreaker
	lb, err := NewLuldBreaker(500, 1000, 5000, U128FromUint64(1000), 100)
	if err != nil {
		t.Fatalf("NewLuldBreaker: %v", err)
	}
	defer lb.Close()
	v, err = lb.ObservePrice(U128FromUint64(1040), 200)
	if err != nil || !v.Approved {
		t.Fatalf("LuldBreaker inside band: %+v, %v", v, err)
	}
	v, err = lb.ObservePrice(U128FromUint64(1060), 300)
	if err != nil || v.Approved || v.Reason != RejectCircuitBreakerTripped {
		t.Fatalf("LuldBreaker trip: %+v, %v", v, err)
	}
	if halted, err := lb.IsHalted(1000); err != nil || !halted {
		t.Fatalf("IsHalted(1000) = (%v, %v), want true", halted, err)
	}
	if halted, err := lb.IsHalted(5300); err != nil || halted {
		t.Fatalf("IsHalted(5300) = (%v, %v), want false", halted, err)
	}
}

func TestRiskMonitorTripsAndReduceOnly(t *testing.T) {
	// 1. 3-action trip: Active + reject_burst_limit=1 + cancel_increasing_on_loss_trip=true
	mon1, err := NewRiskMonitor(MonitorConfig{
		LossTripMode:               KillSwitchReduceOnly,
		Scope:                      ScopeKey{Kind: ScopeGlobal},
		HasRejectBurstLimit:        true,
		RejectBurstLimit:           1,
		RejectBurstWindowNs:        1_000_000,
		CancelIncreasingOnLossTrip: true,
	}, I128FromInt64(100_000), 0)
	if err != nil {
		t.Fatalf("NewRiskMonitor 1: %v", err)
	}
	defer mon1.Close()

	acts, n, err := mon1.OnReject(10)
	if err != nil || n != 3 {
		t.Fatalf("OnReject 3-action trip: n=%d err=%v", n, err)
	}
	if acts[0].Kind != ActionSetKillSwitch || acts[0].Mode != KillSwitchHalted ||
		acts[1].Kind != ActionCancelAllResting || acts[1].Filter != ActionFilterAll ||
		acts[2].Kind != ActionEmitAlert || acts[2].AlertCode != AlertRejectBurst ||
		acts[2].AlertCode.String() != "REJECT_BURST" {
		t.Fatalf("unexpected 3-action trip: %+v", acts[:n])
	}
	if _, n2, err := mon1.OnReject(20); err != nil || n2 != 0 {
		t.Fatalf("2nd reject should emit 0 actions, got n=%d err=%v", n2, err)
	}

	// 2. 2-action trip without cancel
	mon2, err := NewRiskMonitor(MonitorConfig{
		LossTripMode:               KillSwitchReduceOnly,
		Scope:                      ScopeKey{Kind: ScopeGlobal},
		HasRejectBurstLimit:        true,
		RejectBurstLimit:           1,
		RejectBurstWindowNs:        1_000_000,
		CancelIncreasingOnLossTrip: false,
	}, I128FromInt64(100_000), 0)
	if err != nil {
		t.Fatalf("NewRiskMonitor 2: %v", err)
	}
	defer mon2.Close()
	acts, n, err = mon2.OnReject(10)
	if err != nil || n != 2 {
		t.Fatalf("OnReject 2-action trip: n=%d err=%v", n, err)
	}
	if acts[0].Kind != ActionSetKillSwitch || acts[1].Kind != ActionEmitAlert || acts[1].AlertCode != AlertRejectBurst {
		t.Fatalf("unexpected 2-action trip: %+v", acts[:n])
	}

	// 3. ReduceOnly drawdown -> ActionFilterRiskIncreasingOnly, then Heartbeat + Deadman -> Halted
	mon3, err := NewRiskMonitor(MonitorConfig{
		LossTripMode:                 KillSwitchReduceOnly,
		Scope:                        ScopeKey{Kind: ScopeAccount, ID: 42},
		CancelIncreasingOnLossTrip:   true,
		HasMaxIntradayDrawdownQuanta: true,
		MaxIntradayDrawdownQuanta:    I128FromInt64(500),
		HasDeadmanTimeoutNs:          true,
		DeadmanTimeoutNs:             1000,
		HasRejectBurstLimit:          true,
		RejectBurstLimit:             8,
		RejectBurstWindowNs:          5000,
		PreallocRejectWindowRuns:     8,
	}, I128FromInt64(10_000), 0)
	if err != nil {
		t.Fatalf("NewRiskMonitor 3: %v", err)
	}
	defer mon3.Close()
	if err := mon3.ReserveRejectWindow(4); err != nil {
		t.Fatalf("ReserveRejectWindow: %v", err)
	}
	acts, n, err = mon3.OnEquityUpdate(I128FromInt64(9400))
	if err != nil || n != 3 {
		t.Fatalf("OnEquityUpdate drawdown: n=%d err=%v", n, err)
	}
	if acts[0].Mode != KillSwitchReduceOnly ||
		acts[1].Filter != ActionFilterRiskIncreasingOnly ||
		acts[2].AlertCode != AlertIntradayDrawdownBreach {
		t.Fatalf("unexpected ReduceOnly drawdown actions: %+v", acts[:n])
	}
	if mode, err := mon3.CurrentMode(); err != nil || mode != KillSwitchReduceOnly {
		t.Fatalf("CurrentMode = (%v, %v), want ReduceOnly", mode, err)
	}

	if _, nh, err := mon3.OnHeartbeat(500); err != nil || nh != 0 {
		t.Fatalf("OnHeartbeat: n=%d err=%v", nh, err)
	}
	if _, nd, err := mon3.CheckDeadman(1500); err != nil || nd != 0 {
		t.Fatalf("CheckDeadman before timeout: n=%d err=%v", nd, err)
	}
	acts, n, err = mon3.CheckDeadman(1501)
	if err != nil || n != 3 {
		t.Fatalf("CheckDeadman after timeout: n=%d err=%v", n, err)
	}
	if acts[0].Mode != KillSwitchHalted || acts[1].Filter != ActionFilterAll || acts[2].AlertCode != AlertDeadmanTimeout {
		t.Fatalf("unexpected Deadman actions: %+v", acts[:n])
	}

	// 4. OnTradePnl consecutive losses trip
	mon4, err := NewRiskMonitor(MonitorConfig{
		LossTripMode:            KillSwitchReduceOnly,
		Scope:                   ScopeKey{Kind: ScopeGlobal},
		HasMaxConsecutiveLosses: true,
		MaxConsecutiveLosses:    2,
	}, I128FromInt64(10_000), 0)
	if err != nil {
		t.Fatalf("NewRiskMonitor 4: %v", err)
	}
	defer mon4.Close()
	if _, n, err := mon4.OnTradePnl(I128FromInt64(-10)); err != nil || n != 0 {
		t.Fatalf("1st loss should not trip: n=%d err=%v", n, err)
	}
	acts, n, err = mon4.OnTradePnl(I128FromInt64(-10))
	if err != nil || n != 2 || acts[1].AlertCode != AlertConsecutiveLosses {
		t.Fatalf("2nd loss should trip ConsecutiveLosses: n=%d acts=%+v err=%v", n, acts[:n], err)
	}
}

func TestAdmissionGateFullLifecycleAndEdgeCases(t *testing.T) {
	badTiers := []LinearTier{
		{FloorNotional: U128FromUint64(0), ImBps: 1000, MmBps: 500},
		{FloorNotional: U128FromUint64(1000), ImBps: 800, MmBps: 400},
	}
	if g, c, err := NewAdmissionGate(testGateConfig(1, true, true, 42), badTiers); !errors.Is(err, ErrInvalidConfig) || g != nil || c != nil {
		t.Fatalf("expected ErrInvalidConfig on non-convex tiers, got g=%v c=%v err=%v", g, c, err)
	}

	tiers := []LinearTier{{FloorNotional: U128FromUint64(0), ImBps: 1000, MmBps: 500}}
	gateA, capA, err := NewAdmissionGate(testGateConfig(1, true, true, 42), tiers)
	if err != nil {
		t.Fatalf("NewAdmissionGate A: %v", err)
	}
	defer gateA.Close()
	defer capA.Close()

	gateB, capB, err := NewAdmissionGate(testGateConfig(1, true, true, 99), tiers)
	if err != nil {
		t.Fatalf("NewAdmissionGate B: %v", err)
	}
	defer gateB.Close()
	defer capB.Close()

	scratch, err := NewAdmissionScratch(4, 4)
	if err != nil {
		t.Fatalf("NewAdmissionScratch: %v", err)
	}
	defer scratch.Close()

	ctx := testContext(7, 1)
	if err := gateA.PreRegister(ctx); err != nil {
		t.Fatalf("PreRegister: %v", err)
	}
	if err := gateA.UpdateMark(1, U128FromUint64(1000), U128FromUint64(1000)); err != nil {
		t.Fatalf("UpdateMark: %v", err)
	}

	snap := AccountSnapshot{
		CashQuanta:       I128FromInt64(50_000),
		CollateralQuanta: I128FromInt64(50_000),
	}
	feeZero := FeeModelConfig{Kind: FeeZero}
	feeProp := FeeModelConfig{
		Kind:        FeeProportional,
		RateBps:     10,
		LotSize:     U128FromUint64(1),
		ContractNum: U128FromUint64(1),
		ContractDen: U128FromUint64(1),
		CashQuantum: U128FromUint64(1),
	}
	order := testPerpOrder(1, SideBuy, 10, 1000, 1000)

	// 1. Reserve hold A and verify ErrHoldTableFull at capacity 1
	resA, err := gateA.Reserve(ctx, order, snap, nil, feeProp, nil, 100, scratch)
	if err != nil || !resA.Approved {
		t.Fatalf("Reserve A failed: %+v, err=%v", resA, err)
	}
	if cnt, err := gateA.ActiveHolds(); err != nil || cnt != 1 {
		t.Fatalf("ActiveHolds = (%d, %v), want 1", cnt, err)
	}
	if cash, _, err := gateA.AccountReserved(7); err != nil || cash == I128FromInt64(0) {
		t.Fatalf("expected non-zero AccountReserved, got cash=%+v err=%v", cash, err)
	}
	if _, err := gateA.Reserve(ctx, order, snap, nil, feeProp, nil, 101, scratch); !errors.Is(err, ErrHoldTableFull) {
		t.Fatalf("expected ErrHoldTableFull on Reserve, got %v", err)
	}

	// Cross-gate token & cap rejection
	if _, err := gateB.Commit(resA.HoldToken, 1); !errors.Is(err, ErrHoldExpired) {
		t.Fatalf("cross-gate Commit expected ErrHoldExpired, got %v", err)
	}
	if err := gateB.Rollback(resA.HoldToken); !errors.Is(err, ErrHoldExpired) {
		t.Fatalf("cross-gate Rollback expected ErrHoldExpired, got %v", err)
	}
	if _, err := gateB.EvaluatePrivileged(capA, PrivilegedLiquidationCloseout, ctx, order, snap, feeZero, scratch); !errors.Is(err, ErrInvalidPrivilegedCap) {
		t.Fatalf("cross-gate cap expected ErrInvalidPrivilegedCap, got %v", err)
	}

	// ReplayToken wrong logical gate ID fails; correct RollbackReplayToken frees slot
	wrongReplay := resA.ReplayToken
	wrongReplay.LogicalGateID = 999
	if err := gateA.RollbackReplayToken(wrongReplay); !errors.Is(err, ErrHoldExpired) {
		t.Fatalf("wrong logical_gate_id RollbackReplayToken expected ErrHoldExpired, got %v", err)
	}
	if _, err := gateA.RebindReplayToken(wrongReplay); !errors.Is(err, ErrHoldExpired) {
		t.Fatalf("wrong logical_gate_id RebindReplayToken expected ErrHoldExpired, got %v", err)
	}
	if err := gateA.RollbackReplayToken(resA.ReplayToken); err != nil {
		t.Fatalf("RollbackReplayToken: %v", err)
	}

	// Reserve B, verify late commit of A fails, commit B -> CommitCommitted
	resB, err := gateA.Reserve(ctx, order, snap, nil, feeZero, nil, 102, scratch)
	if err != nil || !resB.Approved {
		t.Fatalf("Reserve B failed: %+v, err=%v", resB, err)
	}
	if _, err := gateA.Commit(resA.HoldToken, 500); !errors.Is(err, ErrHoldExpired) {
		t.Fatalf("late Commit(A) expected ErrHoldExpired, got %v", err)
	}
	outcome, err := gateA.Commit(resB.HoldToken, 1001)
	if err != nil || outcome != CommitCommitted {
		t.Fatalf("Commit B = (%v, %v), want CommitCommitted", outcome, err)
	}
	if openCnt, err := gateA.ScopeOpenOrders(ScopeKey{Kind: ScopeAccount, ID: 7}); err != nil || openCnt != 1 {
		t.Fatalf("ScopeOpenOrders = (%d, %v), want 1", openCnt, err)
	}
	if err := gateA.OnFill(1001, 2, I128FromInt64(-2000), I128FromInt64(0)); err != nil {
		t.Fatalf("OnFill: %v", err)
	}

	// 2. Duplicate orderID -> CommitRolledBackDuplicateOrderID
	resDup, err := gateA.Reserve(ctx, order, snap, nil, feeZero, nil, 103, scratch)
	if err != nil || !resDup.Approved {
		t.Fatalf("Reserve dup failed: %+v, err=%v", resDup, err)
	}
	outcome, err = gateA.Commit(resDup.HoldToken, 1001)
	if err != nil || outcome != CommitRolledBackDuplicateOrderID {
		t.Fatalf("duplicate orderID commit = (%v, %v), want CommitRolledBackDuplicateOrderID", outcome, err)
	}

	// 3. Resize capacity-1 ErrHoldTableFull + Resize -> Release -> CommitRolledBackResizeTargetMissing
	oldShape := OrderShape{Side: SideBuy, QtyLots: 8, LimitPriceTicks: U128FromUint64(1000)}
	newShape := OrderShape{Side: SideBuy, QtyLots: 15, LimitPriceTicks: U128FromUint64(1000)}

	resFill, err := gateA.Reserve(ctx, order, snap, nil, feeZero, nil, 104, scratch)
	if err != nil || !resFill.Approved {
		t.Fatalf("Reserve fill failed: %+v, err=%v", resFill, err)
	}
	if _, err := gateA.Resize(ctx, 1001, oldShape, newShape, snap, nil, feeZero, nil, 105, scratch); !errors.Is(err, ErrHoldTableFull) {
		t.Fatalf("Resize on full table expected ErrHoldTableFull, got %v", err)
	}
	if err := gateA.Rollback(resFill.HoldToken); err != nil {
		t.Fatalf("Rollback fill: %v", err)
	}

	resResize, err := gateA.Resize(ctx, 1001, oldShape, newShape, snap, nil, feeZero, nil, 106, scratch)
	if err != nil || !resResize.Approved || !resResize.IsResize {
		t.Fatalf("Resize failed: %+v, err=%v", resResize, err)
	}
	if err := gateA.MarkPendingCancel(1001); err != nil {
		t.Fatalf("MarkPendingCancel: %v", err)
	}
	if err := gateA.Release(1001); err != nil {
		t.Fatalf("Release: %v", err)
	}
	outcome, err = gateA.Commit(resResize.HoldToken, 1001)
	if err != nil || outcome != CommitRolledBackResizeTargetMissing {
		t.Fatalf("late resize Commit = (%v, %v), want CommitRolledBackResizeTargetMissing", outcome, err)
	}

	// 4. Structured errors: OrderNotFoundError & ReconciliationMismatchError
	err = gateA.MarkPendingCancel(999999)
	if !errors.Is(err, ErrOrderNotFound) {
		t.Fatalf("expected ErrOrderNotFound, got %v", err)
	}
	var onf *OrderNotFoundError
	if !errors.As(err, &onf) || onf.OrderID != 999999 {
		t.Fatalf("expected *OrderNotFoundError{OrderID:999999}, got %+v", err)
	}

	err = gateA.ReconcileScopeOrders([]ScopeOrderCount{{Scope: ScopeKey{Kind: ScopeAccount, ID: 7}, Count: 3}})
	if !errors.Is(err, ErrReconciliationMismatch) {
		t.Fatalf("expected ErrReconciliationMismatch, got %v", err)
	}
	var rme *ReconciliationMismatchError
	if !errors.As(err, &rme) || rme.Scope.Kind != ScopeAccount || rme.Scope.ID != 7 || rme.Ledger != 0 || rme.Host != 3 {
		t.Fatalf("unexpected *ReconciliationMismatchError: %+v", rme)
	}

	// 5. Positions snapshot + UnderlyingCappedFeeModel
	snapPos := snap
	snapPos.Positions = []PositionEntry{{
		InstrumentID:    1,
		Kind:            InstrumentOption,
		PositionLots:    0,
		MarkPriceTicks:  U128FromUint64(100),
		IndexPriceTicks: U128FromUint64(10_000),
		LotSize:         U128FromUint64(1),
		ContractNum:     U128FromUint64(1),
		ContractDen:     U128FromUint64(1),
		TickSize:        U128FromUint64(1),
	}}
	feeOpt := FeeModelConfig{
		Kind:        FeeUnderlyingCapped,
		RateBps:     3,
		CapBps:      1250,
		LotSize:     U128FromUint64(1),
		ContractNum: U128FromUint64(1),
		ContractDen: U128FromUint64(1),
		CashQuantum: U128FromUint64(1),
	}
	optOrd := testPerpOrder(1, SideBuy, 5, 100, 100)
	optOrd.Kind = InstrumentOption
	optOrd.IndexPriceTicks = U128FromUint64(10_000)
	resOpt, err := gateA.Reserve(ctx, optOrd, snapPos, nil, feeOpt, nil, 107, scratch)
	if err != nil || !resOpt.Approved {
		t.Fatalf("Reserve option failed: %+v, err=%v", resOpt, err)
	}
	if err := gateA.Rollback(resOpt.HoldToken); err != nil {
		t.Fatalf("Rollback opt: %v", err)
	}

	// 6. Unbound gate RollbackReplayedToken & RebindReplayToken
	unbound, _, err := NewAdmissionGate(testGateConfig(2, false, false, 0), tiers)
	if err != nil {
		t.Fatalf("NewAdmissionGate unbound: %v", err)
	}
	defer unbound.Close()
	r1, err := unbound.Reserve(ctx, order, snap, nil, feeZero, nil, 200, scratch)
	if err != nil || !r1.Approved {
		t.Fatalf("unbound reserve 1: %+v, %v", r1, err)
	}
	if err := unbound.RollbackReplayedToken(r1.HoldToken.RawToken); err != nil {
		t.Fatalf("RollbackReplayedToken: %v", err)
	}
	r2, err := unbound.Reserve(ctx, order, snap, nil, feeZero, nil, 201, scratch)
	if err != nil || !r2.Approved {
		t.Fatalf("unbound reserve 2: %+v, %v", r2, err)
	}
	rebound, err := unbound.RebindReplayToken(r2.ReplayToken)
	if err != nil || rebound.GateID == 0 {
		t.Fatalf("RebindReplayToken: %+v, %v", rebound, err)
	}
	if err := unbound.Rollback(rebound); err != nil {
		t.Fatalf("Rollback rebound: %v", err)
	}

	// 7. Missing scope exposure fail-closed on AdmissionGate (50,000 limit, 25,500 order)
	agScope, _, err := NewAdmissionGate(testGateConfig(4, false, false, 0), tiers)
	if err != nil {
		t.Fatalf("NewAdmissionGate scope: %v", err)
	}
	defer agScope.Close()
	agCtx := testContext(1, 1)
	if err := agScope.PreRegister(agCtx); err != nil {
		t.Fatalf("PreRegister scope: %v", err)
	}
	acctKey := ScopeKey{Kind: ScopeAccount, ID: 1}
	if err := agScope.SetScopeLimits(acctKey, ScopeLimits{
		KillSwitch: KillSwitchActive,
		Aggregates: ScopeAggregateThresholds{
			HasMaxGrossNotional: true,
			MaxGrossNotional:    U128FromUint64(50_000),
		},
	}); err != nil {
		t.Fatalf("SetScopeLimits: %v", err)
	}
	bigOrd := testPerpOrder(1, SideBuy, 25, 1020, 1000) // notional = 25,500
	bigSnap := AccountSnapshot{CashQuanta: I128FromInt64(100_000), CollateralQuanta: I128FromInt64(100_000)}

	// Missing exposure -> RejectInvalidState
	resMissing, err := agScope.Reserve(agCtx, bigOrd, bigSnap, nil, feeZero, nil, 100, scratch)
	if err != nil || resMissing.Approved || resMissing.Reason != RejectInvalidState {
		t.Fatalf("missing exposure expected RejectInvalidState, got %+v, err=%v", resMissing, err)
	}
	// Wrong scope -> RejectInvalidState
	resWrong, err := agScope.Reserve(agCtx, bigOrd, bigSnap, []ScopeExposure{{Scope: ScopeKey{Kind: ScopeAccount, ID: 999}}}, feeZero, nil, 101, scratch)
	if err != nil || resWrong.Approved || resWrong.Reason != RejectInvalidState {
		t.Fatalf("wrong exposure expected RejectInvalidState, got %+v, err=%v", resWrong, err)
	}
	// Duplicate scope -> ErrInvalidInput
	dupExp := []ScopeExposure{{Scope: acctKey}, {Scope: acctKey}}
	if _, err := agScope.Reserve(agCtx, bigOrd, bigSnap, dupExp, feeZero, nil, 102, scratch); !errors.Is(err, ErrInvalidInput) {
		t.Fatalf("duplicate scope expected ErrInvalidInput, got %v", err)
	}
	// 49,000 + 25,500 > 50,000 -> RejectGrossNotionalExceeded
	resGross, err := agScope.Reserve(agCtx, bigOrd, bigSnap, []ScopeExposure{{Scope: acctKey, GrossNotional: I128FromInt64(49_000)}}, feeZero, nil, 103, scratch)
	if err != nil || resGross.Approved || resGross.Reason != RejectGrossNotionalExceeded {
		t.Fatalf("expected RejectGrossNotionalExceeded, got %+v, err=%v", resGross, err)
	}
	// Explicit 0 -> approved
	resZeroExp, err := agScope.Reserve(agCtx, bigOrd, bigSnap, []ScopeExposure{{Scope: acctKey}}, feeZero, nil, 104, scratch)
	if err != nil || !resZeroExp.Approved {
		t.Fatalf("expected approved with explicit 0 exposure, got %+v, err=%v", resZeroExp, err)
	}
	if err := agScope.Rollback(resZeroExp.HoldToken); err != nil {
		t.Fatalf("Rollback zeroExp: %v", err)
	}
}

func TestDenseScenarioCacheAndXM313b(t *testing.T) {
	badCfg := DenseScenarioConfig{
		CashDp:              2,
		ProductScaleK:       4,
		ShortOptionFloorBps: 500,
		LinearFloorBps:      200,
		FeeTreatment:        FeeTreatmentAdr0014,
		NumScenarios:        3,
		GridMovesBps:        []int32{100, 0, -100},
	}
	if _, err := NewDenseScenarioCache(badCfg); !errors.Is(err, ErrInvalidConfig) {
		t.Fatalf("expected ErrInvalidConfig for non-ascending grid, got %v", err)
	}

	cfg := badCfg
	cfg.GridMovesBps = []int32{-1000, 0, 1000}
	sc, err := NewDenseScenarioCache(cfg)
	if err != nil {
		t.Fatalf("NewDenseScenarioCache: %v", err)
	}
	defer sc.Close()

	if n, err := sc.NumScenarios(); err != nil || n != 3 {
		t.Fatalf("NumScenarios = (%d, %v), want 3", n, err)
	}
	leg1 := []I128{I128FromInt64(-5000), I128FromInt64(0), I128FromInt64(5000)}
	if err := sc.ApplyLegDelta(nil, leg1); err != nil {
		t.Fatalf("ApplyLegDelta: %v", err)
	}
	if b, err := sc.CurrentB(); err != nil || b != I128FromInt64(5000) {
		t.Fatalf("CurrentB = (%+v, %v), want 5000", b, err)
	}
	candLosses := []I128{I128FromInt64(1000), I128FromInt64(500), I128FromInt64(200)}
	if b, err := sc.EvaluateCandidateDelta(candLosses, I128FromInt64(500), I128FromInt64(100), I128FromInt64(50)); err != nil || b != I128FromInt64(5350) {
		t.Fatalf("EvaluateCandidateDelta = (%+v, %v), want 5350", b, err)
	}
	if err := sc.ApplyOrderDelta(nil, I128FromInt64(0), candLosses, I128FromInt64(500)); err != nil {
		t.Fatalf("ApplyOrderDelta: %v", err)
	}
	if err := sc.SetFloors(I128FromInt64(100), I128FromInt64(50)); err != nil {
		t.Fatalf("SetFloors: %v", err)
	}
	if err := sc.AddFloorDeltas(I128FromInt64(25), I128FromInt64(25)); err != nil {
		t.Fatalf("AddFloorDeltas: %v", err)
	}
	if b, err := sc.CurrentB(); err != nil || b != I128FromInt64(5400) {
		t.Fatalf("CurrentB after floors = (%+v, %v), want 5400", b, err)
	}

	// Atomicity on stride mismatch
	if _, err := sc.EvaluatePortfolioB([]I128{I128FromInt64(1), I128FromInt64(2)}, nil, nil, I128FromInt64(0), I128FromInt64(0)); !errors.Is(err, ErrInvalidInput) {
		t.Fatalf("stride mismatch expected ErrInvalidInput, got %v", err)
	}
	if b, err := sc.CurrentB(); err != nil || b != I128FromInt64(5400) {
		t.Fatalf("CurrentB should remain 5400 after failed EvaluatePortfolioB, got (%+v, %v)", b, err)
	}

	if b, err := sc.EvaluatePortfolioB(
		[]I128{I128FromInt64(100), I128FromInt64(200), I128FromInt64(300)},
		[]I128{I128FromInt64(10), I128FromInt64(20), I128FromInt64(30)},
		[]I128{I128FromInt64(400)},
		I128FromInt64(50),
		I128FromInt64(25),
	); err != nil || b != I128FromInt64(475) {
		t.Fatalf("EvaluatePortfolioB = (%+v, %v), want 475", b, err)
	}

	if ok, err := CheckXM313bReducing(I128FromInt64(50), I128FromInt64(500), I128FromInt64(450)); err != nil || !ok {
		t.Fatalf("CheckXM313bReducing true case = (%v, %v)", ok, err)
	}
	if ok, err := CheckXM313bReducing(I128FromInt64(51), I128FromInt64(500), I128FromInt64(450)); err != nil || ok {
		t.Fatalf("CheckXM313bReducing false case = (%v, %v)", ok, err)
	}

	if err := sc.Reset(); err != nil {
		t.Fatalf("Reset: %v", err)
	}
	if b, err := sc.CurrentB(); err != nil || b != I128FromInt64(0) {
		t.Fatalf("CurrentB after Reset = (%+v, %v), want 0", b, err)
	}
}

func TestConcurrentSameCallErrorIsolationUnderGC(t *testing.T) {
	const workers = 16
	const iters = 40

	tiers := []LinearTier{{FloorNotional: U128FromUint64(0), ImBps: 1000, MmBps: 500}}
	scCfg := DenseScenarioConfig{
		CashDp:              2,
		ProductScaleK:       4,
		ShortOptionFloorBps: 500,
		LinearFloorBps:      200,
		FeeTreatment:        FeeTreatmentAdr0014,
		NumScenarios:        3,
		GridMovesBps:        []int32{-1000, 0, 1000},
	}

	var wg sync.WaitGroup
	errCh := make(chan error, workers)

	for w := 0; w < workers; w++ {
		wg.Add(1)
		go func(workerID int) {
			defer wg.Done()
			gate, _, err := NewAdmissionGate(testGateConfig(2, false, false, 0), tiers)
			if err != nil {
				errCh <- err
				return
			}
			defer gate.Close()

			sc, err := NewDenseScenarioCache(scCfg)
			if err != nil {
				errCh <- err
				return
			}
			defer sc.Close()

			type recordedErr struct {
				err     error
				text    string
				orderID uint64
				scopeID uint64
			}
			var saved []recordedErr

			for i := 0; i < iters; i++ {
				oid := uint64(workerID*1000 + i + 1)
				errOrder := gate.MarkPendingCancel(oid)
				if !errors.Is(errOrder, ErrOrderNotFound) {
					errCh <- errOrder
					return
				}
				var onf *OrderNotFoundError
				if !errors.As(errOrder, &onf) || onf.OrderID != oid {
					errCh <- errOrder
					return
				}
				saved = append(saved, recordedErr{
					err:     errOrder,
					text:    errOrder.Error(),
					orderID: oid,
				})

				sid := uint64(workerID*1000 + i + 100)
				errRecon := gate.ReconcileScopeOrders([]ScopeOrderCount{{
					Scope: ScopeKey{Kind: ScopeAccount, ID: sid},
					Count: uint32(i + 1),
				}})
				if !errors.Is(errRecon, ErrReconciliationMismatch) {
					errCh <- errRecon
					return
				}
				var rme *ReconciliationMismatchError
				if !errors.As(errRecon, &rme) || rme.Scope.ID != sid || rme.Host != uint32(i+1) {
					errCh <- errRecon
					return
				}
				saved = append(saved, recordedErr{
					err:     errRecon,
					text:    errRecon.Error(),
					scopeID: sid,
				})

				errStride := sc.ApplyLegDelta(nil, []I128{I128FromInt64(1)})
				if !errors.Is(errStride, ErrInvalidInput) {
					errCh <- errStride
					return
				}
				if _, errCfg := NewDenseScenarioCache(DenseScenarioConfig{
					NumScenarios: 2,
					GridMovesBps: []int32{10, 5},
				}); !errors.Is(errCfg, ErrInvalidConfig) {
					errCh <- errCfg
					return
				}
				if _, errTB := NewTokenBucket(0, 10, 0, false); !errors.Is(errTB, ErrInvalidConfig) {
					errCh <- errTB
					return
				}

				if i%5 == 0 {
					runtime.GC()
				}
			}

			// Verify earlier error values were NEVER mutated by subsequent buffer reuse.
			for _, rec := range saved {
				if rec.err.Error() != rec.text {
					errCh <- errors.New("error message mutated after buffer reuse: " + rec.err.Error() + " != " + rec.text)
					return
				}
				if rec.orderID != 0 {
					var onf *OrderNotFoundError
					if !errors.As(rec.err, &onf) || onf.OrderID != rec.orderID || !strings.Contains(rec.err.Error(), "not found") && rec.err.Error() == "" {
						errCh <- errors.New("OrderNotFoundError detail corrupted")
						return
					}
				}
				if rec.scopeID != 0 {
					var rme *ReconciliationMismatchError
					if !errors.As(rec.err, &rme) || rme.Scope.ID != rec.scopeID {
						errCh <- errors.New("ReconciliationMismatchError detail corrupted")
						return
					}
				}
			}
		}(w)
	}

	wg.Wait()
	close(errCh)
	for err := range errCh {
		t.Fatalf("concurrent error isolation failure: %v", err)
	}
}

func TestZeroAllocsHotPaths(t *testing.T) {
	// 1. PreTradeGate.Evaluate (OK + Verdict rejection)
	pre, err := NewPreTradeGate()
	if err != nil {
		t.Fatalf("NewPreTradeGate: %v", err)
	}
	defer pre.Close()
	if err := pre.SetLimits(1, OrderLimits{HasMaxOrderQty: true, MaxOrderQty: 100}); err != nil {
		t.Fatalf("SetLimits: %v", err)
	}
	preOK := OrderCheckInput{Side: SideBuy, InstrumentID: 1, Qty: 10}
	preRej := OrderCheckInput{Side: SideBuy, InstrumentID: 1, Qty: 200}
	if allocs := testing.AllocsPerRun(100, func() {
		v, e := pre.Evaluate(preOK)
		if e != nil || !v.Approved {
			t.Fatalf("pre OK failed: %+v, %v", v, e)
		}
	}); allocs != 0 {
		t.Fatalf("PreTradeGate.Evaluate OK allocs = %v, want 0", allocs)
	}
	if allocs := testing.AllocsPerRun(100, func() {
		v, e := pre.Evaluate(preRej)
		if e != nil || v.Approved {
			t.Fatalf("pre reject failed: %+v, %v", v, e)
		}
	}); allocs != 0 {
		t.Fatalf("PreTradeGate.Evaluate reject allocs = %v, want 0", allocs)
	}

	// 2. RingWindow.Check (allowed + denied)
	rw, err := NewRingWindow(2, 1000, false)
	if err != nil {
		t.Fatalf("NewRingWindow: %v", err)
	}
	defer rw.Close()
	var ts uint64 = 10000
	if allocs := testing.AllocsPerRun(100, func() {
		ts += 1000
		ok, e := rw.Check(ts, false)
		if e != nil || !ok {
			t.Fatalf("rw OK failed: %v, %v", ok, e)
		}
	}); allocs != 0 {
		t.Fatalf("RingWindow.Check OK allocs = %v, want 0", allocs)
	}
	// Fill window at ts+100 so subsequent checks at ts+100 are denied with 0 allocs
	_, _ = rw.Check(ts+100, false)
	_, _ = rw.Check(ts+100, false)
	if allocs := testing.AllocsPerRun(100, func() {
		ok, e := rw.Check(ts+100, false)
		if e != nil || ok {
			t.Fatalf("rw reject failed: %v, %v", ok, e)
		}
	}); allocs != 0 {
		t.Fatalf("RingWindow.Check reject allocs = %v, want 0", allocs)
	}

	// 3. CheckOTR (stateless 0-alloc path)
	otrCfg := OTRConfig{FreeAllowance: 2, MaxRatio: 3}
	if allocs := testing.AllocsPerRun(100, func() {
		ok, e := CheckOTR(4, 1, otrCfg, false, false)
		if e != nil || !ok {
			t.Fatalf("CheckOTR failed: %v, %v", ok, e)
		}
	}); allocs != 0 {
		t.Fatalf("CheckOTR allocs = %v, want 0", allocs)
	}

	// 4. AdmissionGate.Reserve / Commit / Release (warmed-up OK & Verdict rejection)
	tiers := []LinearTier{{FloorNotional: U128FromUint64(0), ImBps: 1000, MmBps: 500}}
	ag, _, err := NewAdmissionGate(testGateConfig(8, false, false, 0), tiers)
	if err != nil {
		t.Fatalf("NewAdmissionGate: %v", err)
	}
	defer ag.Close()
	scratch, err := NewAdmissionScratch(4, 4)
	if err != nil {
		t.Fatalf("NewAdmissionScratch: %v", err)
	}
	defer scratch.Close()

	ctx := testContext(7, 1)
	if err := ag.PreRegister(ctx); err != nil {
		t.Fatalf("PreRegister: %v", err)
	}
	acctScope := ScopeKey{Kind: ScopeAccount, ID: 7}
	if err := ag.SetScopeLimits(acctScope, ScopeLimits{
		KillSwitch:     KillSwitchActive,
		HasMaxOrderQty: true,
		MaxOrderQty:    20,
	}); err != nil {
		t.Fatalf("SetScopeLimits: %v", err)
	}
	ordOK := testPerpOrder(1, SideBuy, 10, 1000, 1000)
	ordRej := testPerpOrder(1, SideBuy, 50, 1000, 1000)
	snap := AccountSnapshot{
		CashQuanta:       I128FromInt64(100_000),
		CollateralQuanta: I128FromInt64(100_000),
		Positions: []PositionEntry{{
			InstrumentID:    1,
			Kind:            InstrumentLinearFutureOrPerp,
			PositionLots:    0,
			MarkPriceTicks:  U128FromUint64(1000),
			IndexPriceTicks: U128FromUint64(1000),
			LotSize:         U128FromUint64(1),
			ContractNum:     U128FromUint64(1),
			ContractDen:     U128FromUint64(1),
			TickSize:        U128FromUint64(1),
		}},
	}
	scopes := []ScopeExposure{{Scope: acctScope}}
	feeZero := FeeModelConfig{Kind: FeeZero}

	// Warm up once before measuring AllocsPerRun
	warmRes, err := ag.Reserve(ctx, ordOK, snap, scopes, feeZero, nil, 100, scratch)
	if err != nil || !warmRes.Approved {
		t.Fatalf("warmup Reserve failed: %+v, %v", warmRes, err)
	}
	if _, err := ag.Commit(warmRes.HoldToken, 1); err != nil {
		t.Fatalf("warmup Commit: %v", err)
	}
	if err := ag.Release(1); err != nil {
		t.Fatalf("warmup Release: %v", err)
	}

	var oid uint64 = 10
	if allocs := testing.AllocsPerRun(100, func() {
		oid++
		res, e := ag.Reserve(ctx, ordOK, snap, scopes, feeZero, nil, 200, scratch)
		if e != nil || !res.Approved {
			t.Fatalf("Reserve OK failed: %+v, %v", res, e)
		}
		out, e := ag.Commit(res.HoldToken, oid)
		if e != nil || out != CommitCommitted {
			t.Fatalf("Commit OK failed: %v, %v", out, e)
		}
		if e := ag.Release(oid); e != nil {
			t.Fatalf("Release OK failed: %v", e)
		}
	}); allocs != 0 {
		t.Fatalf("AdmissionGate Reserve+Commit+Release allocs = %v, want 0", allocs)
	}

	if allocs := testing.AllocsPerRun(100, func() {
		res, e := ag.Reserve(ctx, ordRej, snap, scopes, feeZero, nil, 300, scratch)
		if e != nil || res.Approved || res.Reason != RejectOrderQtyExceeded {
			t.Fatalf("Reserve reject failed: %+v, %v", res, e)
		}
	}); allocs != 0 {
		t.Fatalf("AdmissionGate Reserve verdict reject allocs = %v, want 0", allocs)
	}

	// 5. HierarchicalGate.Evaluate (OK & Verdict rejection)
	hg, err := NewHierarchicalGate()
	if err != nil {
		t.Fatalf("NewHierarchicalGate: %v", err)
	}
	defer hg.Close()
	if err := hg.SetLimits(acctScope, ScopeLimits{
		KillSwitch:     KillSwitchActive,
		HasMaxOrderQty: true,
		MaxOrderQty:    20,
	}); err != nil {
		t.Fatalf("hg SetLimits: %v", err)
	}
	if allocs := testing.AllocsPerRun(100, func() {
		v, e := hg.Evaluate(ctx, ordOK, I128FromInt64(0), 0, scopes, nil, 100)
		if e != nil || !v.Approved {
			t.Fatalf("hg Evaluate OK failed: %+v, %v", v, e)
		}
	}); allocs != 0 {
		t.Fatalf("HierarchicalGate.Evaluate OK allocs = %v, want 0", allocs)
	}
	if allocs := testing.AllocsPerRun(100, func() {
		v, e := hg.Evaluate(ctx, ordRej, I128FromInt64(0), 0, scopes, nil, 100)
		if e != nil || v.Approved || v.Reason != RejectOrderQtyExceeded {
			t.Fatalf("hg Evaluate reject failed: %+v, %v", v, e)
		}
	}); allocs != 0 {
		t.Fatalf("HierarchicalGate.Evaluate reject allocs = %v, want 0", allocs)
	}
}

func TestAdmissionScratchCapacityValidation(t *testing.T) {
	maxPos, maxScopes := maxAdmissionScratchCapacities()
	if maxPos <= 0 || maxScopes <= 0 {
		t.Fatalf("unexpected non-positive max capacities: pos=%d scopes=%d", maxPos, maxScopes)
	}

	// Constructor validation: negative and overflow capacities return ErrInvalidConfig.
	ctorBad := []struct {
		name      string
		positions int
		scopes    int
	}{
		{"negative positions", -1, 2},
		{"negative scopes", 2, -1},
		{"positions maxPos+1", maxPos + 1, 2},
		{"scopes maxScopes+1", 2, maxScopes + 1},
		{"positions MaxInt", math.MaxInt, 2},
		{"scopes MaxInt", 2, math.MaxInt},
	}
	for _, tc := range ctorBad {
		if sc, err := NewAdmissionScratch(tc.positions, tc.scopes); !errors.Is(err, ErrInvalidConfig) || sc != nil {
			t.Fatalf("NewAdmissionScratch(%s): expected ErrInvalidConfig and nil, got sc=%v err=%v", tc.name, sc, err)
		}
	}

	// checkedCAllocBytes boundary test (exact MaxInt / elemSize allowed, +1 rejected).
	const testElemSize = 8
	testMax := int(maxSafeCAllocBytes / testElemSize)
	if bytes, err := checkedCAllocBytes(testMax, testElemSize, "boundary"); err != nil || bytes > maxSafeCAllocBytes {
		t.Fatalf("checkedCAllocBytes(boundary) = (%d, %v), want <= %d and nil err", bytes, err, maxSafeCAllocBytes)
	}
	if _, err := checkedCAllocBytes(testMax+1, testElemSize, "overflow"); !errors.Is(err, ErrInvalidInput) {
		t.Fatalf("checkedCAllocBytes(testMax+1) expected ErrInvalidInput, got %v", err)
	}

	scratch, err := NewAdmissionScratch(2, 3)
	if err != nil {
		t.Fatalf("NewAdmissionScratch(2, 3): %v", err)
	}
	defer scratch.Close()

	assertCaps := func(wantPos, wantScopes int) {
		t.Helper()
		posCap, err := scratch.PositionsCapacity()
		if err != nil {
			t.Fatalf("PositionsCapacity: %v", err)
		}
		scopesCap, err := scratch.ScopesCapacity()
		if err != nil {
			t.Fatalf("ScopesCapacity: %v", err)
		}
		if posCap != wantPos || scopesCap != wantScopes {
			t.Fatalf("scratch capacities = (%d, %d), want (%d, %d)", posCap, scopesCap, wantPos, wantScopes)
		}
	}
	assertCaps(2, 3)

	// EnsureCapacity: every invalid input (including when the other buffer requests growth)
	// must fail with ErrInvalidInput and leave BOTH existing capacities untouched.
	ensureBad := []struct {
		name      string
		positions int
		scopes    int
	}{
		{"negative positions", -1, 3},
		{"negative positions with scopes grow", -1, 10},
		{"negative scopes", 2, -1},
		{"negative scopes with positions grow", 10, -1},
		{"positions maxPos+1", maxPos + 1, 3},
		{"positions maxPos+1 with scopes grow", maxPos + 1, 10},
		{"positions MaxInt", math.MaxInt, 3},
		{"positions MaxInt with scopes grow", math.MaxInt, 10},
		{"scopes maxScopes+1", 2, maxScopes + 1},
		{"scopes maxScopes+1 with positions grow", 10, maxScopes + 1},
		{"scopes MaxInt", 2, math.MaxInt},
		{"scopes MaxInt with positions grow", 10, math.MaxInt},
	}
	for _, tc := range ensureBad {
		if err := scratch.EnsureCapacity(tc.positions, tc.scopes); !errors.Is(err, ErrInvalidInput) {
			t.Fatalf("EnsureCapacity(%s): expected ErrInvalidInput, got %v", tc.name, err)
		}
		assertCaps(2, 3)
	}

	// Scratch must remain intact and usable after rejected EnsureCapacity calls.
	tiers := []LinearTier{{FloorNotional: U128FromUint64(0), ImBps: 1000, MmBps: 500}}
	ag, _, err := NewAdmissionGate(testGateConfig(4, false, false, 0), tiers)
	if err != nil {
		t.Fatalf("NewAdmissionGate: %v", err)
	}
	defer ag.Close()

	ctx := testContext(9, 1)
	if err := ag.PreRegister(ctx); err != nil {
		t.Fatalf("PreRegister: %v", err)
	}
	acctScope := ScopeKey{Kind: ScopeAccount, ID: 9}
	if err := ag.SetScopeLimits(acctScope, ScopeLimits{
		KillSwitch:     KillSwitchActive,
		HasMaxOrderQty: true,
		MaxOrderQty:    50,
	}); err != nil {
		t.Fatalf("SetScopeLimits: %v", err)
	}
	snap := AccountSnapshot{
		CashQuanta:       I128FromInt64(100_000),
		CollateralQuanta: I128FromInt64(100_000),
		Positions: []PositionEntry{{
			InstrumentID:    1,
			Kind:            InstrumentLinearFutureOrPerp,
			PositionLots:    0,
			MarkPriceTicks:  U128FromUint64(1000),
			IndexPriceTicks: U128FromUint64(1000),
			LotSize:         U128FromUint64(1),
			ContractNum:     U128FromUint64(1),
			ContractDen:     U128FromUint64(1),
			TickSize:        U128FromUint64(1),
		}},
	}
	scopes := []ScopeExposure{{Scope: acctScope}}
	res, err := ag.Reserve(ctx, testPerpOrder(1, SideBuy, 10, 1000, 1000), snap, scopes, FeeModelConfig{Kind: FeeZero}, nil, 100, scratch)
	if err != nil || !res.Approved {
		t.Fatalf("Reserve with intact scratch failed: %+v, err=%v", res, err)
	}
	if _, err := ag.Commit(res.HoldToken, 1); err != nil {
		t.Fatalf("Commit: %v", err)
	}
	if err := ag.Release(1); err != nil {
		t.Fatalf("Release: %v", err)
	}
	assertCaps(2, 3)

	// Valid growth still succeeds after prior rejections.
	if err := scratch.EnsureCapacity(6, 7); err != nil {
		t.Fatalf("EnsureCapacity(6, 7): %v", err)
	}
	assertCaps(6, 7)
}
