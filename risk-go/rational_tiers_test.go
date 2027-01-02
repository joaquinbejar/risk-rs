package risk

import (
	"errors"
	"testing"
)

func TestRationalTiers(t *testing.T) {
	low, err := RationalTierFromLeverage(U128FromUint64(0), 25, 1, 1, 2)
	if err != nil {
		t.Fatalf("RationalTierFromLeverage: %v", err)
	}
	high, err := RationalTierFromLeverage(U128FromUint64(100_000_000), 15, 1, 1, 2)
	if err != nil {
		t.Fatalf("RationalTierFromLeverage: %v", err)
	}
	if high.ImNum != 1 || high.ImDen != 15 || high.MmNum != 1 || high.MmDen != 30 {
		t.Fatalf("expected 1/15 and 1/30, got %+v", high)
	}
	if _, err := RationalTierFromLeverage(U128FromUint64(0), 0, 1, 1, 2); !errors.Is(err, ErrInvalidConfig) {
		t.Fatalf("expected ErrInvalidConfig on zero leverage, got %v", err)
	}

	gate, _, err := NewAdmissionGateRational(testGateConfig(1, false, false, 0), []RationalTier{low, high})
	if err != nil {
		t.Fatalf("NewAdmissionGateRational: %v", err)
	}
	if err := gate.Close(); err != nil {
		t.Fatalf("Close: %v", err)
	}

	high.ImDen = 0
	if g, c, err := NewAdmissionGateRational(testGateConfig(1, false, false, 0), []RationalTier{low, high}); !errors.Is(err, ErrInvalidConfig) || g != nil || c != nil {
		t.Fatalf("expected ErrInvalidConfig on zero denominator, got g=%v c=%v err=%v", g, c, err)
	}
}
