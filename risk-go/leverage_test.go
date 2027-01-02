package risk

import (
	"errors"
	"testing"
)

func TestPositionLeverage(t *testing.T) {
	low, err := RationalTierFromLeverage(U128FromUint64(0), 25, 1, 1, 2)
	if err != nil {
		t.Fatalf("RationalTierFromLeverage: %v", err)
	}
	high, err := RationalTierFromLeverage(U128FromUint64(1_000_000), 15, 1, 1, 2)
	if err != nil {
		t.Fatalf("RationalTierFromLeverage: %v", err)
	}
	tiers := []RationalTier{low, high}
	gate, _, err := NewAdmissionGateRational(testGateConfig(4, false, false, 0), tiers)
	if err != nil {
		t.Fatalf("NewAdmissionGateRational: %v", err)
	}
	defer gate.Close()
	scratch, err := NewAdmissionScratch(4, 4)
	if err != nil {
		t.Fatalf("NewAdmissionScratch: %v", err)
	}
	defer scratch.Close()

	fee := FeeModelConfig{Kind: FeeZero}
	snap := func(collateral int64) AccountSnapshot {
		return AccountSnapshot{CashQuanta: I128FromInt64(collateral), CollateralQuanta: I128FromInt64(collateral)}
	}
	set := func(g *AdmissionGate, leverage *Leverage, collateral int64) Verdict {
		t.Helper()
		v, err := g.SetLeverage(7, 1, leverage, snap(collateral), fee, scratch)
		if err != nil {
			t.Fatalf("SetLeverage: %v", err)
		}
		return v
	}
	// 10 lots at 1_000: 4_000 at 2.5x.
	check := func(g *AdmissionGate, collateral int64, approved bool) {
		t.Helper()
		res, err := g.Reserve(testContext(7, 1), testPerpOrder(1, SideBuy, 10, 1000, 1000), snap(collateral), nil, fee, nil, 1, scratch)
		if err != nil || res.Approved != approved {
			t.Fatalf("Reserve with %d = %+v, err=%v, want approved=%v", collateral, res, err, approved)
		}
		if approved {
			if err := g.Rollback(res.HoldToken); err != nil {
				t.Fatalf("Rollback: %v", err)
			}
		}
	}

	if all, err := gate.Leverages(); err != nil || len(all) != 0 {
		t.Fatalf("Leverages = %v, %v, want none", all, err)
	}
	check(gate, 400, true)
	if v := set(gate, &Leverage{Num: 5, Den: 2}, 0); !v.Approved {
		t.Fatalf("expected approval, got %+v", v)
	}
	check(gate, 4000, true)
	check(gate, 3999, false)
	if v := set(gate, &Leverage{Num: 26, Den: 1}, 0); v.Approved || v.Reason != RejectLeverageAboveMaximum {
		t.Fatalf("expected RejectLeverageAboveMaximum, got %+v", v)
	}
	if _, err := gate.SetLeverage(7, 1, &Leverage{Num: 0, Den: 1}, snap(0), fee, scratch); err == nil {
		t.Fatal("expected an error on zero leverage")
	}

	// A resting order needs collateral when the leverage goes down.
	res, err := gate.Reserve(testContext(7, 1), testPerpOrder(1, SideBuy, 10, 1000, 1000), snap(4000), nil, fee, nil, 1, scratch)
	if err != nil || !res.Approved {
		t.Fatalf("Reserve = %+v, %v", res, err)
	}
	if _, err := gate.Commit(res.HoldToken, 1); err != nil {
		t.Fatalf("Commit: %v", err)
	}
	if v := set(gate, &Leverage{Num: 2, Den: 1}, 4999); v.Approved || v.Reason != RejectInsufficientCollateral {
		t.Fatalf("expected RejectInsufficientCollateral, got %+v", v)
	}
	if got, ok, err := gate.Leverage(7, 1); err != nil || !ok || got != (Leverage{Num: 5, Den: 2}) {
		t.Fatalf("Leverage = %+v, %v, %v, want 5/2", got, ok, err)
	}
	if v := set(gate, &Leverage{Num: 2, Den: 1}, 5000); !v.Approved {
		t.Fatalf("expected approval, got %+v", v)
	}

	// Save and restore into another gate.
	saved, err := gate.Leverages()
	if err != nil || len(saved) != 1 || saved[0] != (AccountLeverage{AccountID: 7, InstrumentID: 1, Leverage: Leverage{Num: 2, Den: 1}}) {
		t.Fatalf("Leverages = %+v, %v", saved, err)
	}
	restored, _, err := NewAdmissionGateRational(testGateConfig(4, false, false, 0), tiers)
	if err != nil {
		t.Fatalf("NewAdmissionGateRational: %v", err)
	}
	for _, e := range saved {
		if err := restored.RestoreLeverage(e.AccountID, e.InstrumentID, &e.Leverage); err != nil {
			t.Fatalf("RestoreLeverage: %v", err)
		}
	}
	check(restored, 5000, true)
	check(restored, 4999, false)
	if err := restored.RestoreLeverage(7, 1, nil); err != nil {
		t.Fatalf("RestoreLeverage: %v", err)
	}
	if _, ok, err := restored.Leverage(7, 1); err != nil || ok {
		t.Fatalf("expected no leverage, got ok=%v err=%v", ok, err)
	}
	check(restored, 400, true)
	if err := restored.Close(); err != nil {
		t.Fatalf("Close: %v", err)
	}
	if _, err := restored.Leverages(); !errors.Is(err, ErrClosed) {
		t.Fatalf("expected ErrClosed, got %v", err)
	}
}
