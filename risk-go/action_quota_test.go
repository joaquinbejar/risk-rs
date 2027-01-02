package risk

import (
	"errors"
	"testing"
)

func testQuota(t *testing.T) *ActionQuota {
	t.Helper()
	q, err := NewActionQuota(ActionQuotaConfig{
		InitialAllowance: 100,
		CreditActions:    1,
		CreditNotional:   U128FromUint64(10),
		CancelExtra:      50,
		CancelMultiplier: 2,
		Reserve:          10,
	}, 0)
	if err != nil {
		t.Fatalf("NewActionQuota: %v", err)
	}
	return q
}

func TestActionQuota(t *testing.T) {
	if _, err := NewActionQuota(ActionQuotaConfig{}, 0); !errors.Is(err, ErrInvalidConfig) {
		t.Fatalf("empty config: %v", err)
	}
	q := testQuota(t)
	defer q.Close()

	if RejectActionQuotaExceeded != 35 || RejectActionQuotaExceeded.String() != "ACTION_QUOTA_EXCEEDED" {
		t.Fatalf("unexpected reason %d %s", RejectActionQuotaExceeded, RejectActionQuotaExceeded)
	}
	over := []QuotaAction{{QuotaOrdinary, 90}, {QuotaRiskReducing, 10}, {QuotaCancel, 51}}
	if v, err := q.TryConsume(1, over); err != nil || v.Approved || v.Reason != RejectActionQuotaExceeded {
		t.Fatalf("over = %+v, %v", v, err)
	}
	exact := []QuotaAction{{QuotaOrdinary, 90}, {QuotaRiskReducing, 10}, {QuotaCancel, 50}}
	if v, err := q.Check(1, exact); err != nil || !v.Approved {
		t.Fatalf("check = %+v, %v", v, err)
	}
	if s, err := q.Status(); err != nil || s.Used != 0 || s.RemainingOrdinary != 90 || s.RemainingCancel != 150 {
		t.Fatalf("status = %+v, %v", s, err)
	}
	if v, err := q.TryConsume(1, exact); err != nil || !v.Approved {
		t.Fatalf("exact = %+v, %v", v, err)
	}
	if ok, err := q.RecordFill(2, 2, U128FromUint64(25)); err != nil || !ok {
		t.Fatalf("fill = %v, %v", ok, err)
	}
	report := ActionQuotaReport{TimestampNs: 5, Used: 40, Credit: U128FromUint64(200)}
	if ok, err := q.Resync(6, report); err != nil || !ok {
		t.Fatalf("resync = %v, %v", ok, err)
	}
	if ok, err := q.Resync(6, report); err != nil || ok {
		t.Fatalf("repeated resync = %v, %v", ok, err)
	}
	if s, err := q.Status(); err != nil || s.Used != 40 || s.Limit != 120 {
		t.Fatalf("status = %+v, %v", s, err)
	}
	if _, err := q.TryConsume(7, nil); !errors.Is(err, ErrInvalidInput) {
		t.Fatalf("empty batch: %v", err)
	}
	if _, err := q.TryConsume(7, make([]QuotaAction, ActionQuotaMaxBatch+1)); !errors.Is(err, ErrInvalidInput) {
		t.Fatalf("long batch: %v", err)
	}
}

func TestActionQuotaClose(t *testing.T) {
	var zero ActionQuota
	if err := zero.Close(); err != nil {
		t.Fatalf("zero Close: %v", err)
	}
	q := testQuota(t)
	alias := *q
	if err := q.Close(); err != nil {
		t.Fatalf("Close: %v", err)
	}
	if err := alias.Close(); err != nil {
		t.Fatalf("second Close: %v", err)
	}
	if _, err := alias.Status(); !errors.Is(err, ErrClosed) {
		t.Fatalf("Status after Close: %v", err)
	}
}

func TestActionQuotaZeroAllocs(t *testing.T) {
	q := testQuota(t)
	defer q.Close()
	batch := []QuotaAction{{QuotaOrdinary, 1}}
	var now uint64
	if allocs := testing.AllocsPerRun(200, func() {
		now++
		if _, err := q.TryConsume(now, batch); err != nil {
			t.Fatalf("TryConsume: %v", err)
		}
		if _, err := q.RecordFill(now, now, U128{Lo: 1}); err != nil {
			t.Fatalf("RecordFill: %v", err)
		}
	}); allocs != 0 {
		t.Fatalf("ActionQuota allocs = %v, want 0", allocs)
	}
}
