package risk

/*
#cgo pkg-config: risk_ffi
#include "risk.h"
#include "risk_go_monitor_session_shims.h"
*/
import "C"

// StartSession starts a new trading session at equity. It resets the daily-loss baseline, the peak
// equity, the consecutive-loss count, and the recorded rejects. The current mode and the heartbeat
// are kept: a tripped monitor stays tripped until Rearm.
func (m *RiskMonitor) StartSession(equity I128) error {
	s, err := m.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_monitor_start_session(s.ptr, toCI128(equity), s.errDetail)
	if st != C.RISK_STATUS_OK {
		return errorFromDetail("RiskMonitor.StartSession", st, s.errDetail)
	}
	return nil
}

// Rearm returns a tripped monitor to the active mode. It returns the action that propagates the
// change, or no action when the monitor was already active. Thresholds still breached trip again on
// the next update, so call StartSession first when the baselines must change too.
func (m *RiskMonitor) Rearm() ([MaxMonitorActions]Action, int, error) {
	var empty [MaxMonitorActions]Action
	s, err := m.activeState()
	if err != nil {
		return empty, 0, err
	}
	res := C.risk_go_monitor_rearm(s.ptr, s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return empty, 0, errorFromDetail("RiskMonitor.Rearm", res.status, s.errDetail)
	}
	actions, n := actionsFromC(res.actions)
	return actions, n, nil
}

// ApplyCashFlow records a deposit (amount > 0) or a withdrawal (amount < 0) without changing the
// drawdown or the daily loss. Call it before the first equity update that includes the cash flow.
// The monitor is unchanged when it returns an overflow error.
func (m *RiskMonitor) ApplyCashFlow(amount I128) error {
	s, err := m.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_monitor_apply_cash_flow(s.ptr, toCI128(amount), s.errDetail)
	if st != C.RISK_STATUS_OK {
		return errorFromDetail("RiskMonitor.ApplyCashFlow", st, s.errDetail)
	}
	return nil
}
