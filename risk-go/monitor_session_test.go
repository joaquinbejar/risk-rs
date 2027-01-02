package risk

import (
	"errors"
	"math"
	"testing"
)

func TestRiskMonitorSession(t *testing.T) {
	mon, err := NewRiskMonitor(MonitorConfig{
		LossTripMode:                 KillSwitchReduceOnly,
		Scope:                        ScopeKey{Kind: ScopeGlobal},
		HasMaxIntradayDrawdownQuanta: true,
		MaxIntradayDrawdownQuanta:    I128FromInt64(500),
	}, I128FromInt64(10000), 0)
	if err != nil {
		t.Fatalf("NewRiskMonitor: %v", err)
	}
	defer mon.Close()

	// A withdrawal is not a loss.
	if err := mon.ApplyCashFlow(I128FromInt64(-4000)); err != nil {
		t.Fatalf("ApplyCashFlow: %v", err)
	}
	if _, n, err := mon.OnEquityUpdate(I128FromInt64(6000)); err != nil || n != 0 {
		t.Fatalf("equity after withdrawal: n=%d err=%v", n, err)
	}
	if _, n, err := mon.OnEquityUpdate(I128FromInt64(5499)); err != nil || n != 2 {
		t.Fatalf("drawdown trip: n=%d err=%v", n, err)
	}

	// A new session keeps the mode until Rearm.
	if err := mon.StartSession(I128FromInt64(5499)); err != nil {
		t.Fatalf("StartSession: %v", err)
	}
	if mode, err := mon.CurrentMode(); err != nil || mode != KillSwitchReduceOnly {
		t.Fatalf("mode after StartSession: %v err=%v", mode, err)
	}
	acts, n, err := mon.Rearm()
	if err != nil || n != 1 || acts[0].Kind != ActionSetKillSwitch || acts[0].Mode != KillSwitchActive {
		t.Fatalf("Rearm: acts=%+v n=%d err=%v", acts, n, err)
	}
	if _, n, err := mon.Rearm(); err != nil || n != 0 {
		t.Fatalf("second Rearm: n=%d err=%v", n, err)
	}
	if _, n, err := mon.OnEquityUpdate(I128FromInt64(5499)); err != nil || n != 0 {
		t.Fatalf("equity after Rearm: n=%d err=%v", n, err)
	}

	// Overflow is an error and the handle stays usable.
	huge := I128{Lo: math.MaxUint64, Hi: math.MaxInt64}
	if err := mon.ApplyCashFlow(huge); !errors.Is(err, ErrArithmeticOverflow) {
		t.Fatalf("expected ErrArithmeticOverflow, got %v", err)
	}
	if mode, err := mon.CurrentMode(); err != nil || mode != KillSwitchActive {
		t.Fatalf("mode after overflow: %v err=%v", mode, err)
	}
}

func TestRiskMonitorSessionClosed(t *testing.T) {
	var mon RiskMonitor
	if err := mon.StartSession(I128FromInt64(1)); !errors.Is(err, ErrClosed) {
		t.Fatalf("StartSession: %v", err)
	}
	if _, _, err := mon.Rearm(); !errors.Is(err, ErrClosed) {
		t.Fatalf("Rearm: %v", err)
	}
	if err := mon.ApplyCashFlow(I128FromInt64(1)); !errors.Is(err, ErrClosed) {
		t.Fatalf("ApplyCashFlow: %v", err)
	}
}
