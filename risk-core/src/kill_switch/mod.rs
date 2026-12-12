//! Automated post-trade and telemetry kill-switch triggers (`RiskMonitor`, ADR 0004 §5).

pub mod config;
pub mod monitor;

pub use config::{RiskAction, RiskMonitorConfig};
pub use monitor::RiskMonitor;
