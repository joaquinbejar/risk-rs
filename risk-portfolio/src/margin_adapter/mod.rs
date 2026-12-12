//! Adapter bridging `margin-rs 0.3` rules into [`MarginOracle`](risk_core::MarginOracle)
//! for differential oracle verification and out-of-domain fallback evaluation
//! (`feature = "margin"`, ADR 0002 §2 & ADR 0003 §4).

pub mod oracle;
pub mod u768;

#[cfg(test)]
mod tests;

pub use oracle::MarginRsOracle;
