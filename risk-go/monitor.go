package risk

/*
#cgo pkg-config: risk_ffi
#include <stdlib.h>
#include "risk.h"
#include "risk_go_shims.h"
*/
import "C"

import "fmt"

type riskMonitorState struct {
	ptr       *C.risk_monitor_t
	errDetail *C.risk_error_detail_t
	closed    bool
}

// RiskMonitor is a copy-safe wrapper around risk_monitor_t.
type RiskMonitor struct {
	state *riskMonitorState
}

// NewRiskMonitor creates a RiskMonitor initialized at nowNs with initialEquity.
func NewRiskMonitor(cfg MonitorConfig, initialEquity I128, nowNs uint64) (*RiskMonitor, error) {
	if err := ensureABIVersion(); err != nil {
		return nil, err
	}
	if cfg.PreallocRejectWindowRuns < 0 {
		return nil, fmt.Errorf("%w: negative PreallocRejectWindowRuns", ErrInvalidConfig)
	}
	cCfg := C.risk_monitor_config_t{
		struct_size:                      C.uint32_t(C.sizeof_risk_monitor_config_t),
		loss_trip_mode:                   C.risk_kill_switch_mode_t(cfg.LossTripMode),
		scope:                            toCScopeKey(cfg.Scope),
		has_max_intraday_drawdown_quanta: boolToU8(cfg.HasMaxIntradayDrawdownQuanta),
		has_max_daily_loss_quanta:        boolToU8(cfg.HasMaxDailyLossQuanta),
		has_max_consecutive_losses:       boolToU8(cfg.HasMaxConsecutiveLosses),
		has_reject_burst_limit:           boolToU8(cfg.HasRejectBurstLimit),
		has_deadman_timeout_ns:           boolToU8(cfg.HasDeadmanTimeoutNs),
		cancel_increasing_on_loss_trip:   boolToU8(cfg.CancelIncreasingOnLossTrip),
		max_consecutive_losses:           C.uint32_t(cfg.MaxConsecutiveLosses),
		reject_burst_limit:               C.uint32_t(cfg.RejectBurstLimit),
		max_intraday_drawdown_quanta:     toCI128(cfg.MaxIntradayDrawdownQuanta),
		max_daily_loss_quanta:            toCI128(cfg.MaxDailyLossQuanta),
		reject_burst_window_ns:           C.uint64_t(cfg.RejectBurstWindowNs),
		deadman_timeout_ns:               C.uint64_t(cfg.DeadmanTimeoutNs),
		prealloc_reject_window_runs:      C.uintptr_t(cfg.PreallocRejectWindowRuns),
	}
	res := C.risk_go_monitor_create(cCfg, toCI128(initialEquity), C.uint64_t(nowNs))
	if res.status != C.RISK_STATUS_OK {
		return nil, errorFromDetail("NewRiskMonitor", res.status, &res.err_detail)
	}
	errDetail, err := allocErrDetail()
	if err != nil {
		C.risk_monitor_destroy(res.ptr)
		return nil, err
	}
	return &RiskMonitor{
		state: &riskMonitorState{
			ptr:       res.ptr,
			errDetail: errDetail,
		},
	}, nil
}

// Close destroys the RiskMonitor handle idempotently.
func (m *RiskMonitor) Close() error {
	if m == nil || m.state == nil || m.state.closed {
		return nil
	}
	C.risk_monitor_destroy(m.state.ptr)
	freeErrDetail(m.state.errDetail)
	m.state.ptr = nil
	m.state.errDetail = nil
	m.state.closed = true
	return nil
}

func (m *RiskMonitor) activeState() (*riskMonitorState, error) {
	if m == nil || m.state == nil || m.state.closed || m.state.ptr == nil {
		return nil, ErrClosed
	}
	return m.state, nil
}

// ReserveRejectWindow pre-reserves capacity for additional distinct-timestamp runs in the reject window.
func (m *RiskMonitor) ReserveRejectWindow(additional int) error {
	s, err := m.activeState()
	if err != nil {
		return err
	}
	if additional < 0 {
		return fmt.Errorf("%w: negative additional capacity %d", ErrInvalidInput, additional)
	}
	st := C.risk_go_monitor_reserve_reject_window(s.ptr, C.uintptr_t(additional), s.errDetail)
	return errorFromDetail("RiskMonitor.ReserveRejectWindow", st, s.errDetail)
}

// CurrentMode reads the monitor's current operational kill-switch mode.
func (m *RiskMonitor) CurrentMode() (KillSwitchMode, error) {
	s, err := m.activeState()
	if err != nil {
		return 0, err
	}
	res := C.risk_go_monitor_current_mode(s.ptr, s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return 0, errorFromDetail("RiskMonitor.CurrentMode", res.status, s.errDetail)
	}
	return KillSwitchMode(res.value), nil
}

func actionsFromC(raw C.risk_monitor_actions_t) ([MaxMonitorActions]Action, int) {
	var out [MaxMonitorActions]Action
	n := int(raw.len)
	if n > MaxMonitorActions {
		n = MaxMonitorActions
	}
	for i := 0; i < n; i++ {
		out[i] = actionFromC(raw.actions[i])
	}
	return out, n
}

// OnEquityUpdate updates the equity snapshot and returns emitted actions (up to MaxMonitorActions).
func (m *RiskMonitor) OnEquityUpdate(equity I128) ([MaxMonitorActions]Action, int, error) {
	var empty [MaxMonitorActions]Action
	s, err := m.activeState()
	if err != nil {
		return empty, 0, err
	}
	res := C.risk_go_monitor_on_equity_update(s.ptr, toCI128(equity), s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return empty, 0, errorFromDetail("RiskMonitor.OnEquityUpdate", res.status, s.errDetail)
	}
	actions, n := actionsFromC(res.actions)
	return actions, n, nil
}

// OnTradePnl records closed-trade realized PnL and returns emitted actions.
func (m *RiskMonitor) OnTradePnl(realizedPnl I128) ([MaxMonitorActions]Action, int, error) {
	var empty [MaxMonitorActions]Action
	s, err := m.activeState()
	if err != nil {
		return empty, 0, err
	}
	res := C.risk_go_monitor_on_trade_pnl(s.ptr, toCI128(realizedPnl), s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return empty, 0, errorFromDetail("RiskMonitor.OnTradePnl", res.status, s.errDetail)
	}
	actions, n := actionsFromC(res.actions)
	return actions, n, nil
}

// OnReject records an order rejection at nowNs and returns emitted actions.
func (m *RiskMonitor) OnReject(nowNs uint64) ([MaxMonitorActions]Action, int, error) {
	var empty [MaxMonitorActions]Action
	s, err := m.activeState()
	if err != nil {
		return empty, 0, err
	}
	res := C.risk_go_monitor_on_reject(s.ptr, C.uint64_t(nowNs), s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return empty, 0, errorFromDetail("RiskMonitor.OnReject", res.status, s.errDetail)
	}
	actions, n := actionsFromC(res.actions)
	return actions, n, nil
}

// OnHeartbeat updates the heartbeat timestamp (forward-only).
func (m *RiskMonitor) OnHeartbeat(nowNs uint64) ([MaxMonitorActions]Action, int, error) {
	var empty [MaxMonitorActions]Action
	s, err := m.activeState()
	if err != nil {
		return empty, 0, err
	}
	st := C.risk_go_monitor_on_heartbeat(s.ptr, C.uint64_t(nowNs), s.errDetail)
	if st != C.RISK_STATUS_OK {
		return empty, 0, errorFromDetail("RiskMonitor.OnHeartbeat", st, s.errDetail)
	}
	return empty, 0, nil
}

// CheckDeadman checks the heartbeat deadman timeout at nowNs and returns emitted actions.
func (m *RiskMonitor) CheckDeadman(nowNs uint64) ([MaxMonitorActions]Action, int, error) {
	var empty [MaxMonitorActions]Action
	s, err := m.activeState()
	if err != nil {
		return empty, 0, err
	}
	res := C.risk_go_monitor_check_deadman(s.ptr, C.uint64_t(nowNs), s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return empty, 0, errorFromDetail("RiskMonitor.CheckDeadman", res.status, s.errDetail)
	}
	actions, n := actionsFromC(res.actions)
	return actions, n, nil
}
