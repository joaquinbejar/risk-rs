package risk

import (
	"errors"
	"testing"
)

func TestOpenOrderLimit(t *testing.T) {
	schedule := OpenOrderSchedule{Base: 0, VolumeStep: U128FromUint64(100), Cap: 3}
	limit, err := schedule.LimitAt(U128FromUint64(299))
	if err != nil || limit != 2 {
		t.Fatalf("LimitAt = (%d, %v), want 2", limit, err)
	}
	if _, err := (OpenOrderSchedule{Cap: 1}).LimitAt(U128{}); !errors.Is(err, ErrInvalidConfig) {
		t.Fatalf("zero step expected ErrInvalidConfig, got %v", err)
	}
	if RejectOpenOrderLimitExceeded != 36 || RejectProtectiveOrderLimitExceeded != 37 {
		t.Fatal("reject reasons out of sync with C ABI")
	}

	hg, err := NewHierarchicalGate()
	if err != nil {
		t.Fatalf("NewHierarchicalGate: %v", err)
	}
	defer hg.Close()
	scope := ScopeKey{Kind: ScopeAccount, ID: 1}
	limits := ScopeLimits{Aggregates: ScopeAggregateThresholds{HasProtectiveOrderThreshold: true}}
	if err := hg.SetLimits(scope, limits); !errors.Is(err, ErrInvalidInput) {
		t.Fatalf("threshold without limit expected ErrInvalidInput, got %v", err)
	}
	limits.Aggregates.HasOpenOrderLimit = true
	limits.Aggregates.OpenOrderLimit = limit
	if err := hg.SetLimits(scope, limits); err != nil {
		t.Fatalf("SetLimits: %v", err)
	}

	ctx := testContext(1, 1)
	order := testPerpOrder(1, SideBuy, 1, 1000, 1000)
	v, err := hg.Evaluate(ctx, order, I128FromInt64(0), 0, nil, nil, 1)
	if err != nil || !v.Approved {
		t.Fatalf("ordinary order expected approved, got %+v, err=%v", v, err)
	}
	order.ReduceOnly = true
	v, err = hg.Evaluate(ctx, order, I128FromInt64(0), 0, nil, nil, 1)
	if err != nil || v.Approved || v.Reason != RejectProtectiveOrderLimitExceeded {
		t.Fatalf("expected RejectProtectiveOrderLimitExceeded, got %+v, err=%v", v, err)
	}
}
