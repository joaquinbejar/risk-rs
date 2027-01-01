//! Deterministic `Decimal` stress-testing engine supporting full revaluation and
//! exact second-order Taylor approximations (ADR 0005 §3).

mod budget;
mod engine;
mod mode;
mod scenario;

pub use budget::StressBudgetApproval;
pub use engine::StressEngine;
pub use mode::{MissingStressInput, StressMode};
pub use scenario::{StressPosition, StressReport, StressScenario, UnderlyingShock};
