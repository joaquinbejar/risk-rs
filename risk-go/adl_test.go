package risk

import (
	"errors"
	"testing"
)

// adlLong is a long of 10 lots from 100 to 200: the published index is 4000 / accountValue.
func adlLong(instrument uint64, accountValue int64) AdlExposure {
	one := U128FromUint64(1)
	return AdlExposure{
		AccountID: 1,
		Position: PositionEntry{
			InstrumentID:   instrument,
			Kind:           InstrumentLinearFutureOrPerp,
			PositionLots:   10,
			BasisQuanta:    I128FromInt64(1000),
			MarkPriceTicks: U128FromUint64(200),
			LotSize:        one,
			ContractNum:    one,
			ContractDen:    one,
			TickSize:       one,
		},
		AccountValueQuanta: I128FromInt64(accountValue),
	}
}

func TestAdlMonitor(t *testing.T) {
	cfg := AdlMonitorConfig{Formula: AdlMarkToEntry, Thresholds: AdlThresholds{4, 1, 2, 1}, MaxRaised: 4}
	bad := cfg
	bad.Thresholds.ClearNum = 4
	if _, err := NewAdlMonitor(bad); !errors.Is(err, ErrInvalidConfig) {
		t.Fatalf("no gap: %v", err)
	}
	m, err := NewAdlMonitor(cfg)
	if err != nil {
		t.Fatalf("NewAdlMonitor: %v", err)
	}
	defer m.Close()

	expect := func(e AdlExposure, alert, raised bool) {
		t.Helper()
		u, err := m.Observe(e)
		if err != nil || u.Alert != alert || u.Raised != raised {
			t.Fatalf("observe = %+v, %v", u, err)
		}
	}
	expect(adlLong(7, 1000), true, true)
	expect(adlLong(7, 1333), false, true)
	expect(adlLong(8, 1333), false, false)
	expect(adlLong(7, 2000), false, false)
	expect(adlLong(7, 1000), true, true)
	flat := adlLong(7, 1000)
	flat.Position.PositionLots = 0
	expect(flat, false, false)
	expect(adlLong(7, 1000), true, true)

	saved, err := m.Raised()
	if err != nil || len(saved) != 1 || saved[0] != (AdlRaisedPosition{1, 0, 7, SideBuy}) {
		t.Fatalf("raised = %+v, %v", saved, err)
	}
	if was, err := m.Reset(1, 0, 7); err != nil || !was {
		t.Fatalf("reset = %v, %v", was, err)
	}
	if err := m.Restore(saved[0]); err != nil {
		t.Fatalf("restore: %v", err)
	}
	if raised, err := m.IsRaised(1, 0, 7); err != nil || !raised {
		t.Fatalf("is raised = %v, %v", raised, err)
	}
	if u, err := m.ObserveWith(adlLong(7, 1000), AdlThresholds{40, 1, 20, 1}); err != nil || u.Raised {
		t.Fatalf("own thresholds = %+v, %v", u, err)
	}
	invalid := adlLong(7, 1000)
	invalid.Position.LotSize = U128{}
	if _, err := m.Observe(invalid); !errors.Is(err, ErrInvalidInput) {
		t.Fatalf("zero lot size: %v", err)
	}
	if err := m.Close(); err != nil {
		t.Fatalf("close: %v", err)
	}
	if _, err := m.Observe(adlLong(7, 1000)); !errors.Is(err, ErrClosed) {
		t.Fatalf("closed: %v", err)
	}
}

func TestComputeAdlIndicator(t *testing.T) {
	p := adlLong(7, 0).Position
	got, err := ComputeAdlIndicator(AdlProfitToEntry, p, I128FromInt64(3000))
	want := AdlIndicator{AdlIndex, U128FromUint64(1), U128FromUint64(1), U128FromUint64(2), U128FromUint64(3)}
	if err != nil || got != want {
		t.Fatalf("index = %+v, %v", got, err)
	}
	p.PositionLots = -10
	for _, c := range []struct {
		formula AdlFormula
		kind    AdlIndicatorKind
	}{{AdlMarkToEntry, AdlNotDefined}, {AdlProfitToEntry, AdlNotInProfit}} {
		if got, err := ComputeAdlIndicator(c.formula, p, I128FromInt64(3000)); err != nil || got != (AdlIndicator{Kind: c.kind}) {
			t.Fatalf("short = %+v, %v", got, err)
		}
	}
	if _, err := ComputeAdlIndicator(9, p, I128FromInt64(1)); err == nil {
		t.Fatal("unknown formula must fail")
	}
}
