//! Deterministic `Decimal` stress-testing engine supporting full revaluation and
//! exact second-order Taylor approximations (ADR 0005 §3).

pub mod engine;
pub mod scenario;

pub use engine::StressEngine;
pub use scenario::{StressPosition, StressReport, StressScenario, UnderlyingShock};
