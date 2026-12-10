# risk-rs

A deterministic, sans-I/O pre-trade and portfolio risk engine for exchanges and trading systems, written in pure Rust (`#![forbid(unsafe_code)]`).

## Current Scope (`v0.1.0`)

This initial release establishes the core types and deterministic pre-trade risk gate:

- **Kill Switches (`KillSwitchMode`)**: Global and per-instrument `Active`, `ReduceOnly`, and `Halted` states.
- **Pre-Trade Limits (`OrderLimits`)**: Configurable limits on order quantity, absolute net position, and open order count using checked integer arithmetic.
- **Deterministic Evaluation (`PreTradeGate`)**: Zero I/O, no wall-clock reads, no floating-point arithmetic, and ordered `BTreeMap` storage.

## License

Licensed under the MIT License. See [LICENSE](LICENSE) for details.
