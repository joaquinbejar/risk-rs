# Changelog

All notable changes to `risk-rs` and its workspace crates (`risk-core`, `risk-portfolio`, `risk-analytics`, `risk-rs`, `risk-ffi`) will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Reduce-only state per market with independent causes (`#277`): `ReduceOnlyCause` (`SessionClosed`, `VenueNotice`, `RulesExpired`, `HostDefined`), set and cleared one by one with `HierarchicalGate::set_reduce_only_cause` and `clear_reduce_only_cause`. The market stays in reduce-only while any cause is active, whatever the kill switch or the scope limits say, and `Halted` still blocks everything.
- `HierarchicalGate::set_market_rules_expiry`: from that timestamp on, the market is in reduce-only without any other call from the host.
- `HierarchicalGate::reduce_only_causes` returns every active cause. The reject reasons `ReduceOnlySessionClosed`, `ReduceOnlyVenueNotice`, `ReduceOnlyRulesExpired`, and `ReduceOnlyHostDefined` name the first one in that order.
- `AdmissionGate::visit_exposure_adding_orders` and `exposure_adding_orders_into`: resting orders of a market that add exposure, in every account, so that the host can cancel them.
- The same functions in C, C++, Go, and Python. The new reject reasons have the C codes 48 to 51.

### Changed
- `RejectReason` has four new variants and `EffectiveOrderRule` a new `market` field. Exhaustive matches and struct literals need an update.
- `StrictCashDefaultPolicy::AllowInReduceOnly` also applies while a reduce-only cause is active.
- With `feature = "serde"`, `HierarchicalGate` serializes a new `market_states` field and `EffectiveOrderRule` a new `market` field. Input without them is read as a market without causes in self-describing formats such as JSON; positional binary formats need the data to be written again.

## [0.7.0] - 2027-01-01

Existing code compiles without changes. The results of `filtered_historical_var_es` and `ledoit_wolf_constant_correlation` change, in Rust and in Python (`#265`).

### Changed
- `filtered_historical_var_es` uses the first `min(20, t_obs / 2)` observations as a warm-up: they seed the EWMA variance and no longer enter the tail sample, so VaR and ES are computed over the remaining rows.
- With `feature = "serde"`, `StressEngine` serializes a new `mode` field. Input without it is read as `StressMode::Permissive` in self-describing formats such as JSON; positional binary formats need the data to be written again.

### Fixed
- `filtered_historical_var_es` no longer starts the variance at the squared first return. A zero first return floored it at `1e-12` and scaled the next move by thousands. A warm-up without movement now falls back to the mean squared return of the whole history.
- `filtered_historical_var_es` includes the latest return in the current volatility. It stopped one observation earlier.
- `ledoit_wolf_constant_correlation` computes the intensity as `(pi - rho) / gamma / T`, as in Ledoit & Wolf (2004). The `rho` term was missing and the estimator usually shrank too much.

### Added
- `historical_full_reval_var_es` and `filtered_historical_full_reval_var_es`: VaR, ES, and component ES with every position repriced in every scenario, through `PositionRevalPricer`, the ready-made `RevalPortfolio` (whose `value_floor` caps the loss of a long option at its value), or any existing `FullRevalPricer` wrapped in `AggregateRevalPricer`.
- `filtered_historical_var_es_with_warmup` and `filtered_historical_returns` to choose the warm-up and to reuse the filtered panel.
- `StressMode` (`Permissive` by default, `RequireShocks`, `Strict`), `StressEngine::with_mode`, and `StressEngine::missing_inputs`. The stricter modes return an error when a shock or a repriced value is missing.
- `StressScenario::joint_spot_vol_grid` for joint spot and volatility shocks.
- `StressEngine::check_stress_budget_allowing_reduction`: opt-in approval of orders that stay over budget but strictly lower the worst loss of the portfolio.
- `PerUnderlyingGreeksLimits`, `PortfolioGreeks::evaluate_with_underlying_limits`, and `PortfolioGreeks::underlying_totals`: limits on the net Greeks of each underlying, with separate limits for net short gamma and net short vega.
- `largest_tradable_quantity`: largest quantity on a (min, step) grid at which every supplied budget holds, and the budgets that prevent a larger one. It does not assume that risk grows with quantity.
- `RiskMonitor::start_session`, `RiskMonitor::rearm`, and `RiskMonitor::apply_cash_flow`.

## [0.6.0] - 2026-12-14

### Added
- `CommitOutcome` (`Committed`, `RolledBackStale`, `RolledBackResizeTargetMissing`, `RolledBackDuplicateOrderId`) and `AdmissionGate::commit_with_outcome` to distinguish commit failure causes without changing `try_commit` semantics (`#256`).
- `RISK_MONITOR_MAX_ACTIONS` and non-allocating `RiskMonitor::{on_equity_update_into, on_trade_pnl_into, on_reject_into, check_deadman_into}` buffer-filling methods with zero-allocation parity coverage (`#257`).
- `risk-ffi` crate (`C11` ABI `0.1`, auto-generated `risk-ffi/include/risk.h`, `risk_ffi.pc.in`, and `test_abi.c` ASan+UBSan suite) exposing `PreTradeGate`, `HierarchicalGate`, `AdmissionGate`/`PrivilegedCap`, `RiskMonitor`, `DenseScenarioCache`, rate limiters, `BorrowTracker`, and `LuldBreaker` with portable `risk_u128_t`/`risk_i128_t`, fail-closed `ScopeExposureView`, handle poisoning, and zero hot-path heap allocations (`#258`).
- `risk-cpp` header-only C++20 wrapper (`risk-cpp/include/risk.hpp`, compiled with `-std=c++20 -fno-exceptions -fno-rtti`) providing move-only RAII handles, `Result<T>` / `Status`, and `U128` / `I128` helpers (`#258`).
- `risk-py` Python bindings (`risk-rs` package / `import risk_rs`) via PyO3 `0.30` (`abi3-py310`, Python `>=3.10`) and maturin exposing `risk-core`, `risk-portfolio` (`margin`), and `risk-analytics`, complete with `.pyi` type stubs (`py.typed`) and `pytest` / `mypy` verification (`#259`).
- `risk-go` Go module (`github.com/joaquinbejar/risk-rs/risk-go`, Go `1.22+`) via CGo over `risk-ffi` C11 ABI `0.1`, featuring an ABI `0.1` `sync.Once` check, copy-safe idempotent `Close()` handles, same-call TLS error capture, and zero Go heap allocations on hot paths (`GOEXPERIMENT=cgocheck2` and `-race` verified, `#260`).

## [0.5.0] - 2026-12-12

### Changed
- Refactored the single-crate layout into a clean multi-crate Cargo workspace (`resolver = "3"`, `edition = "2024"`, MSRV `1.90`, topological crates.io publish order: `risk-core` -> `risk-portfolio` & `risk-analytics` -> `risk-rs`):
  - `risk-core`: deterministic integer pre-trade gates, rate limiters, kill-switch monitor, `IncrementalAccountCache`, `DenseScenarioCache`, and transactional `AdmissionGate`.
  - `risk-portfolio`: unit-typed `Decimal` `PortfolioGreeks`, OI/DTL/venue concentration checks, `StressEngine`, and optional `MarginRsOracle` (`feature = "margin"`).
  - `risk-analytics`: standalone `libm`-pinned quantitative and tail-risk estimators (covariance shrinkage, Cholesky, VaR/ES/MC, EVT/GPD, drawdown, Kelly/risk parity).
  - `risk-rs`: facade crate preserving the unified public API, feature gates (`serde`, `decimal`, `margin`, `analytics`), integration test suites, and benchmarks.
  - `examples` (`risk-examples`, `publish = false`): end-to-end runnable integration examples covered by `tests/run_all_examples.rs`.
- Bumped MSRV from `1.88` to `1.90` (`rust-version = "1.90"`) to align the workspace baseline and Edition `2024` tooling across all crates alongside `criterion = "0.8"` and `proptest = "1.12"`.
- Split monolithic `incremental.rs` and `admission.rs` modules into focused, cohesive submodules under `risk-core/src/incremental/` and `risk-core/src/admission/`.
- Exposed `IncrementalAccountCache::order_cash_signed_cq` and `IncrementalAccountCache::signed_value_cq` as `#[doc(hidden)]` cross-crate helpers so `risk-portfolio` calls `risk-core` directly without duplicating cash/value math or committing them to public semver API.
- Added unified `prelude` modules across `risk-core`, `risk-portfolio`, `risk-analytics`, and `risk-rs` (`risk_rs::prelude::*`).
- Standardized workspace dependency specifications to clean `X.X` constraints (including `criterion = "0.8"`, `proptest = "1.12"`, `rust_decimal = "1.43"`, `margin-rs = "0.3"`, `thiserror = "2.0"`, `serde = "1.0"`, `libm = "0.2"`).
- Added workspace engineering governance and release automation: `rules/global_rules.md`, `CONTRIBUTING.md`, `CHANGELOG.md`, `scripts/check_public_hygiene.sh`, and expanded `Makefile` (`msrv`, `feature-matrix`, `hygiene`, `pre-push`).

## [0.4.2] - 2026-12-12

### Fixed
- Calibrated x86_64 step bounds and clarified perf/complexity guards (`#226`, `#250`, `#253`) while preserving k-way merge hot-loop inlining and multibucket routing for wide-mark inputs.

## [0.4.1] - 2026-12-12

### Fixed
- Resolved `parametric_var_es`, `incremental` `pair64w` / `burst64` / `Z4` release performance guards (`#250`, `#251`), debug stack-frame bounds under small thread stacks (`#207`, `#233`), `risk_parity_weights` CCD and Spinu Newton stability (`#218`, `#222`, `#242`), and fast symmetry / overflow guards in covariance and portfolio variance (`#238`, `#243`).

## [0.4.0] - 2026-12-12

### Added
- 6-level `HierarchicalGate`, transactional `AdmissionGate` / `AdmissionEngine` with move-only `AdmissionHold`, `HoldToken`, `ReplayToken`, and `PrivilegedCap`.
- `IncrementalAccountCache` (intrusive 2-pass MSD radix / k-way / sample-sort / AVL mark-pair materialization) and `DenseScenarioCache`.
- Optional `decimal` (`PortfolioGreeks`, `StressEngine`), `margin` (`MarginRsOracle` + `U768`), and deterministic `analytics` (`libm`-pinned covariance, VaR/ES/Monte Carlo, EVT, drawdown, Kelly/risk parity) subsystems.
- Isolated `alloc-tests` crate proving zero hot-path heap allocations.

## [0.1.0] - 2026-12-10

### Added
- Initial public release of deterministic pre-trade risk primitives, sliding-window rate limiters, scaled token bucket, and kill-switch monitoring.

[Unreleased]: https://github.com/joaquinbejar/risk-rs/compare/v0.7.0...HEAD
[0.7.0]: https://github.com/joaquinbejar/risk-rs/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/joaquinbejar/risk-rs/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/joaquinbejar/risk-rs/compare/v0.4.2...v0.5.0
[0.4.2]: https://github.com/joaquinbejar/risk-rs/compare/v0.4.1...v0.4.2
[0.4.1]: https://github.com/joaquinbejar/risk-rs/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/joaquinbejar/risk-rs/releases/tag/v0.4.0
[0.1.0]: https://github.com/joaquinbejar/risk-rs/releases/tag/v0.1.0
