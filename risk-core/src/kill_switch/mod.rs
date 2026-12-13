//! Automated post-trade and telemetry kill-switch triggers (`RiskMonitor`, ADR 0004 §5).

mod config;
mod monitor;

pub use config::{RiskAction, RiskMonitorConfig};
pub use monitor::{RISK_MONITOR_MAX_ACTIONS, RiskMonitor};
