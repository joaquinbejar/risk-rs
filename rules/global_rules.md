# Global Engineering Rules — `risk-rs` Workspace

This document defines the mandatory engineering rules, workspace boundaries, and quality gates for the `risk-rs` Cargo workspace (`risk-core`, `risk-portfolio`, `risk-analytics`, `risk-rs`, `risk-ffi`, `risk-examples`, and the excluded `alloc-tests` crate).

---

## 1. Workspace Structure & Crate Boundaries

| Crate | Purpose | Dependencies | Floating-Point Policy |
|---|---|---|---|
| `risk-core` | Pure integer/fixed-point core: IDs, domain traits, rate limiters, kill-switch monitor, pre-trade/hierarchical gates, `IncrementalAccountCache`, `DenseScenarioCache`, `AdmissionGate` | `thiserror`, optional `serde` | `[lints.clippy] float_arithmetic = "deny"` |
| `risk-portfolio` | Unit-typed `Decimal` `PortfolioGreeks`, concentration checks, `StressEngine`, and optional `MarginRsOracle` (`margin-rs` + `U768`) | `risk-core`, `rust_decimal`, `thiserror`, optional `serde`, optional `margin-rs` | `[lints.clippy] float_arithmetic = "deny"` |
| `risk-analytics` | Deterministic IEEE-754 quantitative & tail-risk estimators (covariance shrinkage, Cholesky, VaR/ES/MC, EVT/GPD, drawdown, Kelly/risk parity) | `libm`, `thiserror`, optional `serde` | All transcendentals pinned to `libm`; `f64::mul_add` (FMA) **prohibited** |
| `risk-rs` | Public facade crate re-exporting workspace modules, top-level API, `prelude`, feature gates, benchmarks, and integration suites | `risk-core`, optional `risk-portfolio`, `risk-analytics`, `rust_decimal` (with `serde` feature forwarding) | `[lints.clippy] float_arithmetic = "deny"` |
| `risk-ffi` | Stable C11 ABI (`0.1`) bindings (`cdylib`, `staticlib`, `rlib`) over integer `risk-core` | `risk-core` only | `[lints.clippy] float_arithmetic = "deny"` |
| `examples` (`risk-examples`) | Publishable = `false` binary integration examples and `tests/run_all_examples.rs` harness | `risk-rs` (`serde`, `decimal`, `margin`, `analytics`) | Follows target crate conventions |
| `alloc-tests` | Isolated workspace-excluded crate enforcing `0` hot-path heap allocations via custom `#[global_allocator]` | `risk-rs` | `[lints.clippy] float_arithmetic = "deny"` |

### Boundary Rules

- `risk-core` MUST remain strictly integer-only, allocation-free on evaluation hot paths, and free of `tokio`, async runtimes, wall clocks (`std::time::SystemTime` / `Instant`), filesystem/network I/O, or floating-point dependencies.
- `risk-portfolio` MUST build cleanly with `--no-default-features` (`greeks` + `stress`) and `--features margin` (`MarginRsOracle`). It reuses `risk-core` helpers (such as `IncrementalAccountCache::order_cash_signed_cq` and `signed_value_cq`) rather than duplicating cash/value math.
- `risk-analytics` MUST isolate all `f64` math cleanly with zero dependency on `risk-core`, no `f64::mul_add`, no `HashMap`/`HashSet` iteration nondeterminism, and no parallel non-associative reductions.
- `examples` MUST exercise `use risk_rs::prelude::*;` across complete end-to-end flows and pass `cargo test -p risk-examples --all-features`.
- The `.docs/` directory is git-ignored private workspace context: NEVER stage, commit, reference inside tracked Rust sources, or ship `.docs/` files in crate packages.

---

## 2. Compiler Attributes & Static Lints

Every pure-Rust library crate (`risk-core`, `risk-portfolio`, `risk-analytics`, `risk-rs`) MUST enforce:

```toml
[lints.rust]
unsafe_code = "forbid"
missing_docs = "deny"
```

- `risk-core`, `risk-portfolio`, `risk-rs`, and `risk-ffi` MUST additionally keep:
  ```toml
  [lints.clippy]
  float_arithmetic = "deny"
  ```
- Every `unsafe` block is forbidden (`unsafe_code = "forbid"`) outside `risk-ffi`.
- **`risk-ffi`-only `unsafe` exception:** `risk-ffi` is the sole crate in the workspace permitted to use `unsafe` for its `extern "C"` ABI boundary, and MUST enforce:
  ```toml
  [lints.rust]
  missing_docs = "deny"
  unsafe_op_in_unsafe_fn = "deny"

  [lints.clippy]
  float_arithmetic = "deny"
  undocumented_unsafe_blocks = "deny"
  ```
  Every `unsafe` block in `risk-ffi` MUST carry a `// SAFETY:` invariant proof, and every `unsafe fn` MUST carry a `# Safety` doc section.
- Every public item (modules, structs, enums, variants, struct fields, traits, functions, methods, constants, type aliases) MUST carry clear `rustdoc` documentation (`missing_docs = "deny"`).
- Fallible public functions returning `Result` MUST include an `# Errors` doc section.
- Every crate exposes a cohesive `prelude` module (`risk_core::prelude`, `risk_portfolio::prelude`, `risk_analytics::prelude`, and the unified `risk_rs::prelude`).

---

## 3. Determinism, Numerics & Arithmetic Safety

1. **No ambient I/O or wall clocks**: All timestamps (`TimestampNs`) and PRNG seeds (`SplitMix64`, `Xoshiro256PlusPlus`) are supplied explicitly by the caller.
2. **Checked integer math**: Core cash, margin, exposure, price-band, and token math uses `checked_add`, `checked_sub`, `checked_mul`, `checked_div`, or widened intermediate types (`u128` / `i128` / `U768`) with explicit fail-closed overflow checks (e.g., `2^126` domain guards with `MarginOracle` fallback).
3. **Fail closed on uncertainty**: Stale market data (`StaleMarketData`), look-ahead timestamps (`LookAheadMarketData`), uncertified fee schedules (`FeeUncertified`), invalid `AdmissionHold` drops (debug panic guard), and numerical overflow fail closed rather than silently saturating or loosening risk limits.
4. **Deterministic `risk-analytics`**: Floating-point estimators pin `sqrt`, `exp`, `log`, `sin`, `cos`, `pow`, and related transcendentals to `libm` and never use `f64::mul_add`, preserving cross-platform reproducibility.

---

## 4. Performance & Memory Discipline

- **Zero hot-path heap allocations**: Hot evaluation loops (`PreTradeGate`, `HierarchicalGate`, `RingSlidingWindow`, `BucketedSlidingWindow`, `ScaledTokenBucket`, `IncrementalAccountCache`, `DenseScenarioCache`, `AdmissionGate`) MUST perform zero heap allocations after startup capacity reservation, verified continuously by `make alloc-test`.
- **Small-file modular layout**: Keep source files focused and cohesive (`~200-800` lines per module where practical). Split subsystems into submodules rather than growing monolithic files.
- **Stack discipline**: Watch debug-build frame sizes (`issue168` 128 KiB / small thread stack guards) and `MaterializeSortScratch` constants (`FULL_SCRATCH_BYTES`), and verify release performance guards (`cargo test --release --all-features --workspace`).
- **Workspace profile**: Preserve `[profile.release] lto = "thin"` and `codegen-units = 1` at the workspace root.

---

## 5. Error Handling & Testing

- Prefer typed `thiserror` error enums (`RiskError`, `AnalyticsError`) and domain `RejectReason` variants over opaque strings.
- Avoid `.unwrap()` / `.expect()` in production library paths; keep them restricted to tests/examples or structurally invariant proofs.
- Maintain `compile_fail` doctests on ownership/typestate safety invariants (including `HoldToken` / `AdmissionHold` guards) and ensure `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps` passes with zero warnings.
- Run property-based tests (`proptest`), integration tests (`risk-rs/tests/`), example binaries (`risk-examples`), and `alloc-tests` before proposing merges.

---

## 6. MSRV, Dependencies & Pre-Push Gate

- **Edition & MSRV**: Workspace uses Rust Edition `2024` and MSRV `1.90` (`rust-version = "1.90"`). `make msrv` verifies compilation under `+1.90.0`.
- **Workspace dependencies**: Declare shared dependencies in root `[workspace.dependencies]` using clean **`X.X`** constraints (e.g., `thiserror = "2.0"`, `serde = "1.0"`, `criterion = "0.8"`, `proptest = "1.12"`).
- **Mandatory pre-push checks**: Run `make pre-push` before pushing changes:
  1. `make fmt` (`cargo fmt --all -- --check`)
  2. `make clippy` (`-D warnings` on `risk-rs --no-default-features`, `--workspace --exclude risk-examples`, and `--all-features --workspace`)
  3. `make msrv` (`+1.90.0` `--workspace --exclude risk-examples` and `--all-features --workspace`)
  4. `make feature-matrix` (all feature combinations across all crates)
  5. `make test` (`risk-core --no-default-features`, `risk-rs --no-default-features`, `--workspace --exclude risk-examples`, and `--all-features --workspace`)
  6. `make doc` (`RUSTDOCFLAGS="-D warnings"`)
  7. `make alloc-test` (`alloc-tests` in `--release`)
  8. `make hygiene` (`scripts/check_public_hygiene.sh`)
  9. `make package-check` (`cargo package --list` across all 5 publishable crates)
  10. `make bench-check` (`cargo bench -p risk-rs --all-features --no-run`)
  11. `make ffi-header-check`, `make c-test`, and `make cpp-test` (C11 & C++20 `-fno-exceptions -fno-rtti` under ASan + UBSan)
