# risk-rs

A deterministic, sans-I/O pre-trade, transactional admission, portfolio Greeks, stress-testing, and quantitative risk engine for exchanges and trading systems, written in pure Rust (`#![forbid(unsafe_code)]`).

## Current Scope (`v0.4.0`)

- **Core Pre-Trade & Hierarchical Gate (`PreTradeGate`, `HierarchicalGate`)**: Zero-I/O, zero-float 6-level hierarchy (`Global -> Venue -> Account -> Strategy -> Underlying -> Instrument`) separating `min`-composed scalar rules from per-scope aggregate exposure checks (`ScopeExposureView`, `ScopeOrderLedger`), non-forgeable single-mint `PrivilegedCap`, checked `u128` price bands, look-ahead/stale MD guards, LULD circuit breakers, short-locate tracking, and automated `RiskMonitor` kill switches.
- **Deterministic Rate Limits (`rate_limit`)**: Allocation-free `RingSlidingWindow`, `BucketedSlidingWindow`, path-independent zero-division `ScaledTokenBucket`, and OTR tracking with backward-timestamp safety.
- **Transactional Admission & Incremental Cache (`AdmissionGate`, `IncrementalAccountCache`, `DenseScenarioCache`)**: Move-only `AdmissionHold` (`reserve / resize / commit / rollback / release`), `PendingCancel` invariants, `WorstCaseFillSubset` vs `AllOrdersFilled`, fragmentation-safe `FeeModel` with `SellFeeBound`, `OptionBuybackPolicy`, `FeeTreatment::{RestingFeesIncluded, Adr0014}`, exact `2^126` overflow immunity guard, and optional `MarginRsOracle` (`feature = "margin"`).
- **Unit-Typed Greeks & Stress Testing (`feature = "decimal"`)**: `Delta`, `Gamma`, `VegaPerVolPoint`, `ThetaPerDay`, `RhoPerRatePoint`, `Vanna`, `Volga`, expiry-bucketed `PortfolioGreeks`, OI/DTL/venue concentration checks, and full-reval + 2nd-order Taylor `StressEngine`.
- **Quantitative & Tail-Risk Analytics (`feature = "analytics"`)**: Sample/EWMA/Ledoit-Wolf covariance shrinkage, Jacobi PSD projection, Delta-Normal Euler VaR/ES, Maillard-guarded Cornish-Fisher, Historical/FHS, seeded antithetic `Xoshiro256++` Monte Carlo with `FullRevalPricer`, EVT (GPD/POT), Drawdown/Ulcer/Calmar, Kelly, and Risk Parity via pinned `libm` (zero `mul_add`).

## Feature Flags

| Feature | Enables | Dependencies |
|---|---|---|
| `default` | Integer core (`AdmissionGate`, `HierarchicalGate`, rate limits, incremental cache) | `thiserror` |
| `serde` | Serialization derives (and `rust_decimal/serde` if `decimal` enabled) | `serde` |
| `decimal` | Unit-typed `PortfolioGreeks`, concentration/DTL, `StressEngine` | `rust_decimal` |
| `margin` | `MarginRsOracle` differential/fallback adapter (implies `decimal`) | `margin-rs` |
| `analytics` | Covariance, VaR/ES/MC, EVT/Drawdown, Kelly/Risk Parity (`libm`) | `libm` |

## Benchmarks

See [`BENCHMARKS.md`](BENCHMARKS.md) for latency percentiles (`p50`/`p99`/`p99.9`), sustained throughput (`ops/sec`), Criterion microbenchmarks, and bottleneck analysis.

```sh
cargo bench --all-features --bench throughput_bench   # Percentile latency and throughput suite
cargo bench --all-features --bench core_bench         # Criterion microbenchmarks
```

## License

Licensed under the MIT License. See [LICENSE](LICENSE) for details.
