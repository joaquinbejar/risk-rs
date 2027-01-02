package risk

import (
	"errors"
	"testing"
)

// The margin of a pool with rates 1/15 and 1/30 is the one of the Rust table: 66667 for a notional
// of 1000000, where basis points would give 66700.
func TestRationalCollateralPool(t *testing.T) {
	gate, _, err := NewAdmissionGate(testGateConfig(4, false, false, 0),
		[]LinearTier{{FloorNotional: U128FromUint64(0), ImBps: 1000, MmBps: 500}})
	if err != nil {
		t.Fatal(err)
	}
	defer gate.Close()
	scratch, err := NewAdmissionScratch(2, 2)
	if err != nil {
		t.Fatal(err)
	}
	defer scratch.Close()

	pool := CollateralPool{ID: 7, AssetID: 9, CashQuantum: U128FromUint64(1)}
	tier := RationalTier{FloorNotional: U128FromUint64(0), ImNum: 1, ImDen: 15, MmNum: 1, MmDen: 30}
	invalid := tier
	invalid.ImDen = 0
	for _, tiers := range [][]RationalTier{nil, {invalid}} {
		if err := gate.RegisterPoolRational(pool, tiers); !errors.Is(err, ErrInvalidConfig) {
			t.Fatalf("expected ErrInvalidConfig for %+v, got %v", tiers, err)
		}
	}
	if err := gate.RegisterPoolRational(pool, []RationalTier{tier}); err != nil {
		t.Fatal(err)
	}
	if err := gate.AssignInstrumentPool(1, 7); err != nil {
		t.Fatal(err)
	}
	for _, funds := range []int64{66_666, 66_667} {
		snap := AccountSnapshot{CashQuanta: I128FromInt64(funds), CollateralQuanta: I128FromInt64(funds), PoolID: 7}
		res, err := gate.Reserve(testContext(1, 1), testPerpOrder(1, SideBuy, 1000, 1000, 1000),
			snap, nil, FeeModelConfig{Kind: FeeZero}, nil, 1, scratch)
		if err != nil {
			t.Fatal(err)
		}
		if res.Approved != (funds == 66_667) {
			t.Fatalf("funds %d: unexpected result %+v", funds, res)
		}
		if !res.Approved && res.Reason != RejectInsufficientCollateral {
			t.Fatalf("funds %d: unexpected reason %v", funds, res.Reason)
		}
	}
}
