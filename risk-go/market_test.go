package risk

import (
	"errors"
	"testing"
)

func TestReduceOnlyRejectReasonCodes(t *testing.T) {
	want := map[RejectReason]uint32{
		RejectReduceOnlySessionClosed: 48,
		RejectReduceOnlyVenueNotice:   49,
		RejectReduceOnlyRulesExpired:  50,
		RejectReduceOnlyHostDefined:   51,
	}
	for r, code := range want {
		if uint32(r) != code || r.String() == "UNKNOWN" {
			t.Fatalf("reject reason %q = %d, want %d", r.String(), uint32(r), code)
		}
	}
}

func TestReduceOnlyCausesOnHierarchicalGate(t *testing.T) {
	g, err := NewHierarchicalGate()
	if err != nil {
		t.Fatal(err)
	}
	defer g.Close()
	ctx := testContext(7, 1)
	buy := testPerpOrder(1, SideBuy, 10, 1000, 1000)
	check := func(now uint64, want RejectReason) {
		t.Helper()
		v, err := g.Evaluate(ctx, buy, I128FromInt64(10), 0, nil, nil, now)
		if err != nil || v.Approved != (want == RejectNone) || v.Reason != want {
			t.Fatalf("at %d: got %+v, err=%v, want %v", now, v, err, want)
		}
	}
	check(99, RejectNone)
	if err := g.SetReduceOnlyCause(1, ReduceOnlyCauseVenueNotice, true); err != nil {
		t.Fatal(err)
	}
	if err := g.SetMarketRulesExpiry(1, 100); err != nil {
		t.Fatal(err)
	}
	check(100, RejectReduceOnlyVenueNotice)
	causes, err := g.ReduceOnlyCauses(1, 100)
	if err != nil || causes != ReduceOnlyCauseVenueNotice|ReduceOnlyCauseRulesExpired ||
		!causes.Has(ReduceOnlyCauseRulesExpired) {
		t.Fatalf("causes = %b, err=%v", causes, err)
	}
	if err := g.SetReduceOnlyCause(1, ReduceOnlyCauseVenueNotice, false); err != nil {
		t.Fatal(err)
	}
	check(99, RejectNone)
	check(100, RejectReduceOnlyRulesExpired)
	if err := g.ClearMarketRulesExpiry(1); err != nil {
		t.Fatal(err)
	}
	check(100, RejectNone)
	if err := g.SetReduceOnlyCause(1, ReduceOnlyCauseRulesExpired, true); !errors.Is(err, ErrInvalidInput) {
		t.Fatalf("derived cause: %v", err)
	}
}

func TestExposureAddingOrders(t *testing.T) {
	gate, _, err := NewAdmissionGate(testGateConfig(64, false, false, 0), []LinearTier{{ImBps: 100, MmBps: 50}})
	if err != nil {
		t.Fatal(err)
	}
	defer gate.Close()
	scratch, err := NewAdmissionScratch(4, 4)
	if err != nil {
		t.Fatal(err)
	}
	defer scratch.Close()
	snap := AccountSnapshot{CashQuanta: I128FromInt64(1_000_000), CollateralQuanta: I128FromInt64(1_000_000)}
	const n = 40
	for id := uint64(1); id <= n; id++ {
		res, err := gate.Reserve(testContext(7, 1), testPerpOrder(1, SideSell, 1, 1000, 1000),
			snap, nil, FeeModelConfig{Kind: FeeZero}, nil, 100, scratch)
		if err != nil || !res.Approved {
			t.Fatalf("reserve %d: %+v, err=%v", id, res, err)
		}
		if _, err := gate.Commit(res.HoldToken, id); err != nil {
			t.Fatal(err)
		}
	}
	if err := gate.SetReduceOnlyCause(1, ReduceOnlyCauseSessionClosed, true); err != nil {
		t.Fatal(err)
	}
	if causes, err := gate.ReduceOnlyCauses(1, 0); err != nil || causes != ReduceOnlyCauseSessionClosed {
		t.Fatalf("causes = %b, err=%v", causes, err)
	}
	// More orders than the first buffer holds.
	orders, err := gate.ExposureAddingOrders(1, []AccountPosition{{AccountID: 7}})
	if err != nil || len(orders) != n || orders[0].OrderID != 1 || orders[n-1].OrderID != n {
		t.Fatalf("got %d orders, err=%v", len(orders), err)
	}
	// A long position of 39 keeps the 39 oldest sells.
	orders, err = gate.ExposureAddingOrders(1, []AccountPosition{{AccountID: 7, PositionLots: n - 1}})
	want := ExposureAddingOrder{OrderID: n, AccountID: 7, RemainingLots: 1, Side: SideSell}
	if err != nil || len(orders) != 1 || orders[0] != want {
		t.Fatalf("got %+v, err=%v", orders, err)
	}
	if _, err := gate.ExposureAddingOrders(1, nil); !errors.Is(err, ErrInvalidInput) {
		t.Fatalf("missing account: %v", err)
	}
}
