package risk

import "testing"

func TestIssue271IsolatedMargin(t *testing.T) {
	tiers := []LinearTier{{FloorNotional: U128FromUint64(0), ImBps: 1000, MmBps: 500}}
	gate, _, err := NewAdmissionGate(testGateConfig(4, false, false, 0), tiers)
	if err != nil {
		t.Fatal(err)
	}
	defer gate.Close()
	scratch, err := NewAdmissionScratch(0, 0)
	if err != nil {
		t.Fatal(err)
	}
	defer scratch.Close()
	expect := func(v Verdict, err error) func(RejectReason) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
		return func(want RejectReason) {
			t.Helper()
			if v.Approved != (want == 0) || v.Reason != want {
				t.Fatalf("expected reason %v, got %+v", want, v)
			}
		}
	}
	one := U128FromUint64(1)
	fee := FeeModelConfig{Kind: FeeZero}
	snap := AccountSnapshot{CashQuanta: I128FromInt64(10_000), CollateralQuanta: I128FromInt64(10_000)}
	expect(gate.SetMarginMode(1, 1, MarginIsolated, snap, scratch))(0)
	if b, ok, err := gate.MarginBucket(1, 1); err != nil || !ok || b != (MarginBucket{BucketIsolated, 1}) {
		t.Fatalf("unexpected bucket %+v ok=%v err=%v", b, ok, err)
	}

	reserve := func() HoldResult {
		t.Helper()
		res, err := gate.Reserve(testContext(1, 1), testPerpOrder(1, SideBuy, 10, 110, 100), snap, nil, fee, nil, 1, scratch)
		if err != nil {
			t.Fatal(err)
		}
		return res
	}
	if res := reserve(); res.Approved || res.Reason != RejectInvalidState {
		t.Fatalf("the missing row was not detected: %+v", res)
	}
	snap.Isolated = []IsolatedMargin{{InstrumentID: 1}}
	res := reserve()
	if !res.Approved {
		t.Fatalf("expected approval, got %v", res.Reason)
	}
	if cash, _, err := gate.IsolatedReserved(1, 1); err != nil || cash != I128FromInt64(100) {
		t.Fatalf("unexpected reserve %+v err=%v", cash, err)
	}
	expect(gate.SetMarginMode(1, 1, MarginCross, snap, scratch))(RejectMarginModeInUse)
	if err := gate.Rollback(res.HoldToken); err != nil {
		t.Fatal(err)
	}

	fill := IsolatedFill{
		InstrumentID: 1, Side: SideBuy, QtyLots: 10, PriceTicks: U128FromUint64(100),
		MarkPriceTicks: U128FromUint64(100), LotSize: one, ContractNum: one, ContractDen: one,
	}
	moved, v, err := gate.SettleIsolatedFill(1, fill)
	expect(v, err)(0)
	if moved != (IsolatedSettlement{OpenedLots: 10, FromPoolQuanta: I128FromInt64(100), MarginQuanta: I128FromInt64(100)}) {
		t.Fatalf("unexpected settlement %+v", moved)
	}

	snap.Isolated[0] = IsolatedMargin{
		InstrumentID: 1, CollateralQuanta: I128FromInt64(120), HasPosition: true,
		Position: PositionEntry{
			InstrumentID: 1, Kind: InstrumentLinearFutureOrPerp, PositionLots: 10,
			MarkPriceTicks: U128FromUint64(100), IndexPriceTicks: U128FromUint64(100),
			LotSize: one, ContractNum: one, ContractDen: one, TickSize: one,
		},
	}
	zero := I128FromInt64(0)
	expect(gate.CheckIsolatedDeposit(1, 1, I128FromInt64(10_000), snap, fee, scratch))(0)
	expect(gate.CheckIsolatedDeposit(1, 1, I128FromInt64(10_001), snap, fee, scratch))(RejectInsufficientCollateral)
	expect(gate.CheckIsolatedWithdrawal(1, 1, I128FromInt64(20), zero, snap, fee, scratch))(0)
	expect(gate.CheckIsolatedWithdrawal(1, 1, I128FromInt64(21), zero, snap, fee, scratch))(RejectIsolatedMarginInsufficient)

	own, v, err := gate.BucketMargin(1, MarginBucket{BucketIsolated, 1}, snap, fee, scratch)
	expect(v, err)(0)
	if own.FreeQuanta != I128FromInt64(20) || own.InitialMarginPositionsOnly != I128FromInt64(100) {
		t.Fatalf("unexpected margin %+v", own)
	}
	_, v, err = gate.BucketMargin(1, MarginBucket{BucketIsolated, 2}, snap, fee, scratch)
	expect(v, err)(RejectMarginModeUnsupported)
	all, v, err := gate.AccountMargins(1, snap, fee, scratch)
	expect(v, err)(0)
	if len(all) != 2 || all[0] != own || all[1].Bucket != (MarginBucket{BucketPool, 0}) {
		t.Fatalf("unexpected margins %+v", all)
	}

	modes, err := gate.MarginModes()
	if err != nil || len(modes) != 1 || modes[0] != (AccountMarginMode{1, 1, MarginIsolated}) {
		t.Fatalf("unexpected modes %+v err=%v", modes, err)
	}
	expect(gate.RestoreMarginMode(1, 2, MarginIsolatedNoWithdrawal))(0)
	if mode, err := gate.MarginMode(1, 2); err != nil || mode != MarginIsolatedNoWithdrawal {
		t.Fatalf("unexpected mode %v err=%v", mode, err)
	}
	expect(gate.CheckIsolatedWithdrawal(1, 2, I128FromInt64(1), zero, snap, fee, scratch))(RejectIsolatedWithdrawalNotAllowed)
}
