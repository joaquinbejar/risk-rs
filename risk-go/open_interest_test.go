package risk

import "testing"

func TestOpenInterestLimit(t *testing.T) {
	for r, want := range map[RejectReason]int{
		RejectOpenInterestCapExceeded:     54,
		RejectOpenInterestDataUnavailable: 55,
		RejectOpenInterestDataFromFuture:  56,
	} {
		if int(r) != want || r.String() == "UNKNOWN" {
			t.Fatalf("reject reason %d (%s), want %d", r, r, want)
		}
	}

	tiers := []LinearTier{{FloorNotional: U128FromUint64(0), ImBps: 1000, MmBps: 500}}
	gate, privCap, err := NewAdmissionGate(testGateConfig(4, true, true, 42), tiers)
	if err != nil {
		t.Fatalf("NewAdmissionGate: %v", err)
	}
	defer gate.Close()
	defer privCap.Close()
	scratch, err := NewAdmissionScratch(4, 4)
	if err != nil {
		t.Fatalf("NewAdmissionScratch: %v", err)
	}
	defer scratch.Close()

	ctx := testContext(7, 1)
	snap := AccountSnapshot{CashQuanta: I128FromInt64(50_000), CollateralQuanta: I128FromInt64(50_000)}
	fee := FeeModelConfig{Kind: FeeZero}
	order := testPerpOrder(1, SideBuy, 10, 1000, 1000)
	reserve := func(now uint64) HoldResult {
		t.Helper()
		res, err := gate.Reserve(ctx, order, snap, nil, fee, nil, now, scratch)
		if err != nil {
			t.Fatalf("Reserve: %v", err)
		}
		return res
	}
	update := func(oi, ts uint64) bool {
		t.Helper()
		ok, err := gate.UpdateOpenInterest(1, U128FromUint64(oi), U128FromUint64(20), ts)
		if err != nil {
			t.Fatalf("UpdateOpenInterest: %v", err)
		}
		return ok
	}

	if _, err := gate.UpdateOpenInterest(1, U128FromUint64(0), U128FromUint64(1), 1); err == nil {
		t.Fatal("data without a limit must fail")
	}
	if err := gate.SetOpenInterestLimit(1, &OpenInterestConfig{MaxDataAgeNs: 100}); err != nil {
		t.Fatalf("SetOpenInterestLimit: %v", err)
	}
	if res := reserve(1000); res.Approved || res.Reason != RejectOpenInterestDataUnavailable {
		t.Fatalf("missing data: %+v", res)
	}
	if !update(11, 1000) || update(0, 999) {
		t.Fatal("only newer data must be accepted")
	}
	if res := reserve(1000); res.Approved || res.Reason != RejectOpenInterestCapExceeded {
		t.Fatalf("over the cap: %+v", res)
	}
	if res := reserve(999); res.Approved || res.Reason != RejectOpenInterestDataFromFuture {
		t.Fatalf("future data: %+v", res)
	}
	update(10, 1001)
	res := reserve(1001)
	if !res.Approved {
		t.Fatalf("at the cap: %+v", res)
	}
	if _, err := gate.Commit(res.HoldToken, 1); err != nil {
		t.Fatalf("Commit: %v", err)
	}
	if err := gate.OnFillAt(1, 4, I128FromInt64(0), I128FromInt64(0), 1002); err != nil {
		t.Fatalf("OnFillAt: %v", err)
	}
	account := uint64(7)
	usage, err := gate.OpenInterestUsage(1, &account)
	if err != nil || usage.RestingLots != U128FromUint64(6) || usage.UnconfirmedFillLots != U128FromUint64(4) {
		t.Fatalf("usage after the fill: %+v, err=%v", usage, err)
	}
	update(14, 1003)
	usage, err = gate.OpenInterestUsage(1, nil)
	if err != nil || usage.RestingLots != U128FromUint64(6) || usage.UnconfirmedFillLots != U128FromUint64(0) {
		t.Fatalf("usage after newer data: %+v, err=%v", usage, err)
	}

	if err := gate.SetOpenInterestLimit(1, &OpenInterestConfig{
		Source: OpenInterestAccountCapacity, MaxDataAgeNs: 100,
	}); err != nil {
		t.Fatalf("SetOpenInterestLimit: %v", err)
	}
	if ok, err := gate.UpdateAccountOpenInterestCapacity(7, 1, U128FromUint64(15), 1003); err != nil || !ok {
		t.Fatalf("UpdateAccountOpenInterestCapacity: %v, %v", ok, err)
	}
	if res := reserve(1003); res.Approved || res.Reason != RejectOpenInterestCapExceeded {
		t.Fatalf("over the account capacity: %+v", res)
	}
	if err := gate.AcknowledgeUntimedOpenInterestFills(1); err != nil {
		t.Fatalf("AcknowledgeUntimedOpenInterestFills: %v", err)
	}
	if err := gate.ClearOpenInterestData(1); err != nil {
		t.Fatalf("ClearOpenInterestData: %v", err)
	}
	if err := gate.SetOpenInterestLimit(1, nil); err != nil {
		t.Fatalf("SetOpenInterestLimit(nil): %v", err)
	}
	if res := reserve(1003); !res.Approved {
		t.Fatalf("without a limit: %+v", res)
	}
}
