package risk

import "testing"

func TestIssue270CollateralPools(t *testing.T) {
	tiers := []LinearTier{{FloorNotional: U128FromUint64(0), ImBps: 1000, MmBps: 500}}
	gate, _, err := NewAdmissionGate(testGateConfig(4, false, false, 0), tiers)
	if err != nil {
		t.Fatal(err)
	}
	defer gate.Close()
	scratch, err := NewAdmissionScratch(2, 2)
	if err != nil {
		t.Fatal(err)
	}
	defer scratch.Close()
	must := func(err error) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
	}
	fee := FeeModelConfig{Kind: FeeZero}
	funded := AccountSnapshot{CashQuanta: I128FromInt64(10_000), CollateralQuanta: I128FromInt64(10_000)}
	reserve := func(snap AccountSnapshot) HoldResult {
		t.Helper()
		res, err := gate.Reserve(testContext(1, 1), testPerpOrder(1, SideBuy, 10, 110, 100), snap, nil, fee, nil, 1, scratch)
		must(err)
		return res
	}

	must(gate.RegisterPool(CollateralPool{ID: 7, AssetID: 9, CashQuantum: U128FromUint64(1)}, tiers))
	if res := reserve(funded); res.Approved || res.Reason != RejectInstrumentPoolUnassigned {
		t.Fatalf("expected an unassigned instrument, got %+v", res)
	}
	if _, ok, err := gate.InstrumentPool(1); err != nil || ok {
		t.Fatalf("expected no pool, got ok=%v err=%v", ok, err)
	}
	must(gate.AssignInstrumentPool(1, 0))
	if err := gate.ChangeInstrumentPool(1, 7, []AccountPosition{{AccountID: 1, PositionLots: 3}}); err == nil {
		t.Fatal("an instrument with a position changed pool")
	}
	must(gate.ChangeInstrumentPool(1, 7, []AccountPosition{{AccountID: 1}}))
	if pool, ok, err := gate.InstrumentPool(1); err != nil || !ok || pool != 7 {
		t.Fatalf("expected pool 7, got %d ok=%v err=%v", pool, ok, err)
	}

	// The default pool has funds, but the order belongs to pool 7.
	if res := reserve(funded); res.Approved {
		t.Fatal("the snapshot of another pool backed the order")
	}
	funded.PoolID = 7
	res := reserve(funded)
	if !res.Approved {
		t.Fatalf("expected approval, got %v", res.Reason)
	}
	if cash, _, err := gate.PoolReserved(1, 7); err != nil || cash != I128FromInt64(100) {
		t.Fatalf("unexpected reserve %+v err=%v", cash, err)
	}
	if cash, _, err := gate.AccountReserved(1); err != nil || cash != I128FromInt64(0) {
		t.Fatalf("the default pool was charged: %+v err=%v", cash, err)
	}
	must(gate.Rollback(res.HoldToken))

	must(gate.SetPoolValuation(7, U128FromUint64(3), U128FromUint64(2)))
	must(gate.ClearPoolValuation(7))
	if err := gate.SetPoolValuation(7, U128FromUint64(1), U128FromUint64(0)); err == nil {
		t.Fatal("a zero denominator was accepted")
	}
	must(gate.SetDefaultPoolAsset(4))
	for reason, name := range map[RejectReason]string{
		RejectInstrumentPoolUnassigned: "INSTRUMENT_POOL_UNASSIGNED",
		RejectPoolValuationMissing:     "POOL_VALUATION_MISSING",
		RejectCollateralPoolMismatch:   "COLLATERAL_POOL_MISMATCH",
	} {
		if reason.String() != name {
			t.Fatalf("reason %d is %q", reason, reason.String())
		}
	}
}
