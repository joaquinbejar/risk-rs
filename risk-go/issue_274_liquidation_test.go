package risk

import "testing"

// testLiquidationGate has the minimum distance as its only limit.
func testLiquidationGate(t *testing.T, bps uint32) (*AdmissionGate, *AdmissionScratch) {
	t.Helper()
	tiers := []LinearTier{{FloorNotional: U128FromUint64(0), ImBps: 1000, MmBps: 500}}
	gate, _, err := NewAdmissionGate(testGateConfig(4, false, false, 0), tiers)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { gate.Close() })
	scratch, err := NewAdmissionScratch(0, 0)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { scratch.Close() })
	limits := ScopeLimits{HasMinLiquidationDistanceBps: true, MinLiquidationDistanceBps: bps}
	if err := gate.SetScopeLimits(ScopeKey{Kind: ScopeGlobal}, limits); err != nil {
		t.Fatal(err)
	}
	return gate, scratch
}

func TestIssue274LiquidationDistance(t *testing.T) {
	gate, scratch := testLiquidationGate(t, 1000)
	snap := AccountSnapshot{CashQuanta: I128FromInt64(10_000), CollateralQuanta: I128FromInt64(10_000)}
	order := testPerpOrder(1, SideBuy, 10, 110, 100)
	reason := func() RejectReason {
		t.Helper()
		res, err := gate.Reserve(testContext(1, 1), order, snap, nil, FeeModelConfig{Kind: FeeZero}, nil, 1, scratch)
		if err != nil {
			t.Fatal(err)
		}
		if !res.Approved {
			return res.Reason
		}
		if err := gate.Rollback(res.HoldToken); err != nil {
			t.Fatal(err)
		}
		return 0
	}
	if got := reason(); got != RejectLiquidationPriceUnknown {
		t.Fatalf("no source: %v", got)
	}
	var seen LiquidationQuery
	calls := 0
	answer, price := LiquidationAtPrice, uint64(90)
	snap.LiquidationPrice = func(q *LiquidationQuery) (U128, LiquidationAnswer) {
		calls++
		seen = *q
		seen.Positions = append([]PositionEntry(nil), q.Positions...)
		seen.RestingOrders = append([]RestingOrder(nil), q.RestingOrders...)
		return U128FromUint64(price), answer
	}
	if got := reason(); got != 0 {
		t.Fatalf("at the minimum: %v", got)
	}
	if calls != 1 || seen.AccountID != 1 || seen.Bucket != (MarginBucket{BucketPool, 0}) ||
		seen.CollateralQuanta != I128FromInt64(9_900) || seen.OrderCostQuanta != I128FromInt64(100) ||
		len(seen.Positions) != 1 || seen.Positions[seen.Target].PositionLots != 10 ||
		len(seen.RestingOrders) != 1 || seen.RestingOrders[0].QtyLots != 10 {
		t.Fatalf("unexpected query after %d calls: %+v", calls, seen)
	}
	for _, c := range []struct {
		answer LiquidationAnswer
		price  uint64
		want   RejectReason
	}{
		{LiquidationAtPrice, 91, RejectLiquidationTooClose},
		{LiquidationAtPrice, 101, RejectBeyondLiquidationPrice},
		{LiquidationNotLiquidatable, 0, 0},
		{LiquidationUnknown, 0, RejectLiquidationPriceUnknown},
		{LiquidationError, 0, RejectLiquidationPriceUnknown},
		{LiquidationAnswer(9), 0, RejectLiquidationPriceUnknown},
	} {
		answer, price = c.answer, c.price
		if got := reason(); got != c.want {
			t.Fatalf("answer %d at %d: got %v, want %v", c.answer, c.price, got, c.want)
		}
	}
	snap.LiquidationPrice = func(*LiquidationQuery) (U128, LiquidationAnswer) { panic("host") }
	if got := reason(); got != RejectLiquidationPriceUnknown {
		t.Fatalf("panic: %v", got)
	}
	snap.LiquidationPrice = nil
	if got := reason(); got != RejectLiquidationPriceUnknown {
		t.Fatalf("the previous source was kept: %v", got)
	}
}

func TestIssue274ZeroAllocs(t *testing.T) {
	gate, scratch := testLiquidationGate(t, 1000)
	snap := AccountSnapshot{
		CashQuanta: I128FromInt64(10_000), CollateralQuanta: I128FromInt64(10_000),
		LiquidationPrice: func(*LiquidationQuery) (U128, LiquidationAnswer) {
			return U128FromUint64(90), LiquidationAtPrice
		},
	}
	ctx, order, fee := testContext(1, 1), testPerpOrder(1, SideBuy, 10, 110, 100), FeeModelConfig{Kind: FeeZero}
	reserve := func() {
		res, err := gate.Reserve(ctx, order, snap, nil, fee, nil, 1, scratch)
		if err != nil || !res.Approved {
			t.Fatalf("unexpected result %+v err=%v", res, err)
		}
		if err := gate.Rollback(res.HoldToken); err != nil {
			t.Fatal(err)
		}
	}
	reserve()
	if allocs := testing.AllocsPerRun(100, reserve); allocs != 0 {
		t.Fatalf("Reserve with a liquidation source allocs = %v, want 0", allocs)
	}
}
