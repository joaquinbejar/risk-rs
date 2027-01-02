//! Integration test suite executing all 7 compiled example binaries in
//! `examples/src/bin/` and asserting exit code 0.

#![forbid(unsafe_code)]

use std::process::Command;

fn run_bin(name: &str, bin_path: &str) {
    let output = Command::new(bin_path)
        .output()
        .unwrap_or_else(|e| panic!("failed to spawn example '{name}' at {bin_path}: {e}"));
    assert!(
        output.status.success(),
        "example '{name}' failed (status={:?}):\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn example_01_pretrade_hierarchical_gate() {
    run_bin(
        "pretrade_hierarchical_gate",
        env!("CARGO_BIN_EXE_pretrade_hierarchical_gate"),
    );
}

#[test]
fn example_02_admission_lifecycle_and_holds() {
    run_bin(
        "admission_lifecycle_and_holds",
        env!("CARGO_BIN_EXE_admission_lifecycle_and_holds"),
    );
}

#[test]
fn example_03_incremental_cache_and_scenarios() {
    run_bin(
        "incremental_cache_and_scenarios",
        env!("CARGO_BIN_EXE_incremental_cache_and_scenarios"),
    );
}

#[test]
fn example_04_kill_switch_and_risk_monitor() {
    run_bin(
        "kill_switch_and_risk_monitor",
        env!("CARGO_BIN_EXE_kill_switch_and_risk_monitor"),
    );
}

#[test]
fn example_05_portfolio_greeks_stress_and_margin() {
    run_bin(
        "portfolio_greeks_stress_and_margin",
        env!("CARGO_BIN_EXE_portfolio_greeks_stress_and_margin"),
    );
}

#[test]
fn example_06_quantitative_analytics_pipeline() {
    run_bin(
        "quantitative_analytics_pipeline",
        env!("CARGO_BIN_EXE_quantitative_analytics_pipeline"),
    );
}

#[test]
fn example_07_minimum_liquidation_distance() {
    run_bin(
        "minimum_liquidation_distance",
        env!("CARGO_BIN_EXE_minimum_liquidation_distance"),
    );
}
