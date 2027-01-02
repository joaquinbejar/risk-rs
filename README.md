[![License](https://img.shields.io/badge/license-MIT-blue)](./LICENSE)
[![Crates.io](https://img.shields.io/crates/v/risk-rs.svg)](https://crates.io/crates/risk-rs)
[![Downloads](https://img.shields.io/crates/d/risk-rs.svg)](https://crates.io/crates/risk-rs)
[![Stars](https://img.shields.io/github/stars/joaquinbejar/risk-rs.svg)](https://github.com/joaquinbejar/risk-rs/stargazers)
[![Issues](https://img.shields.io/github/issues/joaquinbejar/risk-rs.svg)](https://github.com/joaquinbejar/risk-rs/issues)
[![PRs](https://img.shields.io/github/issues-pr/joaquinbejar/risk-rs.svg)](https://github.com/joaquinbejar/risk-rs/pulls)
[![Documentation](https://img.shields.io/docsrs/risk-rs)](https://docs.rs/risk-rs)

# risk-rs

A deterministic, sans-I/O pre-trade, transactional admission, portfolio Greeks, stress-testing, and quantitative risk engine for exchanges and trading systems written in pure Rust (`#![forbid(unsafe_code)]`). `risk-rs` performs no I/O, reads no wall clocks, enforces integer/fixed-point arithmetic in its core evaluation path (`[lints.clippy] float_arithmetic = "deny"`), and executes hot-path checks with **zero heap allocations** so identical inputs always produce identical risk verdicts across platforms.

## Key Features

- **6-Level Hierarchical Pre-Trade Gate (`PreTradeGate`, `HierarchicalGate`)**:
  - Single-level `PreTradeGate` (`O(1)` dense lookup for instrument IDs `< 4_096`, `BTreeMap` fallback for sparse IDs) and 6-level `HierarchicalGate` (`Global -> Venue -> Account -> Strategy -> Underlying -> Instrument`, `RiskContext::scope_chain`).
  - Separates `min`/`stricter`-composed scalar limits (`EffectiveOrderRule`: kill switch, `max_order_qty`, `max_order_notional`, `price_band_bps`, `max_md_age_ns`, `restricted`, `reference_prices`, `min_liquidation_distance_bps`) from independent per-scope aggregate exposure checks (`ScopeAggregateThresholds` + `OtrConfig` evaluated against `ScopeExposureView` and `ScopeOrderLedger`).
  - Precompiled stack rules (`CompiledScopeRule` via `compile_rule`) with monotonic `config_epoch` invalidation, checked `u128` price bands (`check_price_band_and_freshness`), separate limits against the oracle and mark prices with their own maximum age (`check_reference_prices`, `ReferencePriceLimits`), look-ahead and staleness guards, LULD volatility circuit breakers (`LuldBreaker`), short-locate tracking (`BorrowTracker`), and automated kill-switch triggers (`RiskMonitor`).
- **Deterministic Rate Limiters & OTR (`rate_limit`)**:
  - Allocation-free `RingSlidingWindow`, fixed-memory `BucketedSlidingWindow` for high-volume thresholds, path-independent zero-division `ScaledTokenBucket` (`10^-9` scaled integer tokens), regulatory Order-to-Trade Ratio checks (`check_otr`, `OtrConfig`), and a cumulative quota that grows with traded volume (`ActionQuota`).
  - All limiters accept caller-supplied `TimestampNs`, read no wall clocks, and clamp backward timestamps safely without resetting windows or refilling tokens.
- **Transactional Admission Gate (`AdmissionGate`, `AdmissionEngine`)**:
  - Move-only `AdmissionHold` (`#[must_use]`, debug-mode drop guard) enforcing atomic `reserve` / `resize` / `commit` / `try_commit` / `rollback` / `release` lifecycles, plus `HoldToken` (process-local gate-bound) and `ReplayToken` (durable journal token with optional `logical_gate_id`).
  - `PendingCancel` invariant (`mark_pending_cancel`) keeps all collateral and scope limits intact until terminal `release`.
  - Non-forgeable single-mint `PrivilegedCap` (neither `Copy` nor `Clone`, minted strictly by `AdmissionGate::new` / `with_capacities` or transferred via `clone_with_cap`) gating `evaluate_privileged` for `LiquidationCloseout`, `AdlForcedMatch`, and `AdminIntervention`.
  - Optional reserve for the expected funding of perpetual positions, charged to the collateral that backs each one, with limits on the funding rate and on the funding paid per position (`FundingConfig`).
  - Configurable `FillSubsetSemantics` (`WorstCaseFillSubset` vs `AllOrdersFilled`), `FeeTreatment` (`RestingFeesIncluded` vs `Adr0014`), fragmentation-safe `FeeModel` (`SellFeeBound`, `FeeScheduleIdentity`, `ZeroFeeModel`, `ProportionalFeeModel`, `UnderlyingCappedFeeModel`), and `OptionBuybackPolicy` (`CollateralDelta`, `StrictCash`, `PerInstrumentExemption`).
- **Incremental Account & Dense Scenario Caches (`IncrementalAccountCache`, `DenseScenarioCache`)**:
  - Exact `O(1)` / `O(S)` incremental evaluation with `LinearTierTable`, `O(1)` versioned cache checks (`ack_state_version`, `evaluate_candidate_versioned`), per-line differing-mark overlay memoization, intrusive resting-order and balanced AVL mark-pair indices, and a `2^126` overflow immunity guard (`ABS >= 2^126`) with transparent fallback to [`MarginOracle`](risk-core/src/traits/oracle.rs) (including optional [`MarginRsOracle`](risk-portfolio/src/margin_adapter/oracle.rs) under `feature = "margin"`).
  - Flat stride-`S` `DenseScenarioCache` supporting `O(S)` incremental `apply_leg_delta` / `apply_order_delta` / `evaluate_candidate_delta` and `evaluate_portfolio_b`.
- **Unit-Typed Portfolio Greeks & Stress Engine (`feature = "decimal"`)**:
  - Unit-typed `Decimal` sensitivities (`Delta`, `Gamma`, `VegaPerVolPoint`, `ThetaPerDay`, `RhoPerRatePoint`, `Vanna`, `Volga`), `ExpiryBucket` term-structure attribution, `PortfolioGreeks`, OI/DTL/venue concentration checks (`check_oi_concentration`, `check_days_to_liquidate`, `check_venue_exposure`), and `StressEngine` supporting exact full revaluation and 2nd-order Taylor expansion across `StressScenario` grids.
  - `PerUnderlyingGreeksLimits` with separate caps on net short gamma and vega, `StressMode::{RequireShocks, Strict}` to reject incomplete scenarios, joint spot and volatility grids (`StressScenario::joint_spot_vol_grid`), and an opt-in stress budget exemption for orders that lower the worst loss (`check_stress_budget_allowing_reduction`).
  - `largest_tradable_quantity`: largest quantity on a (min, step) grid at which every caller-supplied budget holds, revalued at each quantity without assuming monotonic risk, and reporting the binding budget.
- **Quantitative & Tail-Risk Analytics (`feature = "analytics"`)**:
  - All floating-point code is isolated strictly in the `risk-analytics` crate using pinned `libm` transcendentals, banning `f64::mul_add` (FMA) and non-deterministic parallel reductions.
  - Provides `sample_covariance`, `ewma_covariance`, `ledoit_wolf_scaled_identity`, `ledoit_wolf_constant_correlation`, `project_psd_jacobi`, `cholesky_lower`, `parametric_var_es`, `cornish_fisher_var` (with Maillard monotonicity guard), `historical_var_es`, `filtered_historical_var_es` (explicit warm-up through `filtered_historical_var_es_with_warmup`), full-repricing `historical_full_reval_var_es` / `filtered_historical_full_reval_var_es` with component ES, seeded antithetic `monte_carlo_var_es` (`Xoshiro256PlusPlus` / `SplitMix64` + `FullRevalPricer`), `fit_gpd_pot` / `evt_var_es`, `compute_drawdown_metrics`, `kelly_weights`, `volatility_target_scale`, and `risk_parity_weights`.

## Design Goals

1. **Deterministic & Reproducible**: Identical sequences of inputs, configurations, and caller-supplied `TimestampNs` / PRNG seeds produce bit-for-bit identical verdicts, reserves, and analytics outputs across platforms.
2. **Zero Hot-Path Heap Allocations**: After startup registration and capacity pre-sizing, hot-path evaluations (`PreTradeGate::evaluate`, `HierarchicalGate::evaluate`, rate limiters, `IncrementalAccountCache`, `DenseScenarioCache`, and `AdmissionGate`) execute with **0 heap allocations** (verified by `alloc-tests`).
3. **Exact Integer Core + Isolated `decimal` / `analytics` Feature Gates**: Core pre-trade and admission math runs in checked `i128` / `u128` integer arithmetic (`float_arithmetic = "deny"`). Fixed-point `Decimal` Greeks/stress (`decimal`) and `libm`-pinned `f64` tail-risk estimators (`analytics`) are opt-in behind feature flags.
4. **Fail-Closed Safety**: Arithmetic overflow (`2^126` guard or checked integer ops), invalid fee certifications (`FeeUncertified`), stale or look-ahead market data (`StaleMarketData`, `LookAheadMarketData`), and un-settled `AdmissionHold` drops in debug builds fail closed rather than silently saturating or relaxing limits.
5. **Minimal Dependency Footprint**: Default builds depend solely on `thiserror` (no `tokio`, no `tracing`, no `HashMap`/`HashSet`, no `serde` or `rust_decimal` unless explicitly enabled).

## Use Cases

- **Exchange & Matching-Engine Gateways**: Run `AdmissionGate` + `HierarchicalGate` in front of matching or clearing pipelines to enforce collateral/margin reservations, atomic replace/resize checks, `PendingCancel` invariants, and regulatory OTR/LULD limits.
- **Trading Firms & OMS Risk Checks**: Embed `PreTradeGate`, `ScaledTokenBucket`, `RingSlidingWindow`, and `RiskMonitor` directly inside low-latency execution paths for deterministic kill switches, drawdown circuit breakers, and short-locate enforcement.
- **Portfolio & Margin Risk Engines**: Combine `IncrementalAccountCache`, `DenseScenarioCache`, `PortfolioGreeks`, `StressEngine`, and `MarginRsOracle` (`margin-rs`) for real-time pre-trade margining, scenario stress budgets, and intraday tail-risk analytics.

### Scope & Non-Goals

`risk-rs` is a pure, embeddable risk library. It deliberately does **not** own:

- Order execution, matching engines, L2/L3 order books, or order lifecycle state machines.
- FIX, WebSocket, or binary network framing and exchange/broker session adapters.
- Persistence, write-ahead logs (WAL), or recovery transport (hosts persist `ReplayToken`s and reconcile via `AdmissionEngine::reconcile_scope_orders`).
- Wall clocks, async runtimes, background threads, or internal I/O.
- Authoritative account balances, positions, or fills (hosts expose read-only state via `AccountExposureView`, `ScopeExposureView`, and `PriceSource`).

## Domain Model & Subsystems

### 6-Level Risk Hierarchy (`HierarchicalGate`)

Every hierarchical evaluation accepts a `RiskContext` forming the 6-level chain `Global -> Venue -> Account -> Strategy -> Underlying -> Instrument` (`RiskContext::scope_chain()`). Scalar rules and aggregate exposure limits compose differently to enforce strict hierarchy monotonicity:

| Limit Category | Fields | Composition Across Levels | Authoritative Data Source |
|---|---|---|---|
| **Scalar Controls (`EffectiveOrderRule`)** | `kill_switch`, `max_order_qty`, `max_order_notional`, `price_band_bps`, `max_md_age_ns`, `restricted`, `reference_prices`, `min_liquidation_distance_bps` | Merged by `min` (the minimum distance by `max`) / `stricter` (`Halted > ReduceOnly > Active`) / `OR`; child scopes can **never** relax a parent scope | `ScopeLimits` per `ScopeKey` (`CompiledScopeRule`) |
| **Per-Scope Aggregates (`ScopeAggregateThresholds`)** | `max_open_orders`, `max_position_abs`, `max_gross_notional`, `max_net_notional`, `max_leverage_bps`, `open_order_limit` | Checked **independently** per scope against that scope's own exposure (never merged with `min`) | `ScopeExposureView` + `ScopeOrderLedger` |
| **Order-to-Trade Ratio (`OtrConfig`)** | `free_allowance`, `max_ratio`, `exempt_reduce_only` | Checked per configured scope (`order_messages + 1 <= free_allowance + max_ratio * max(1, fills)`); cancels always exempt | `ScopeOrderLedger` |

#### Reduce-Only Causes per Market

Several independent reasons can put one market in reduce-only. Each one is set and cleared on its own, apart from the kill switch and from `ScopeLimits`:

| Cause, in reporting order | Set by | Reject reason |
|---|---|---|
| `SessionClosed` | `set_reduce_only_cause` / `clear_reduce_only_cause` | `ReduceOnlySessionClosed` |
| `VenueNotice` | `set_reduce_only_cause` / `clear_reduce_only_cause` | `ReduceOnlyVenueNotice` |
| `RulesExpired` | `set_market_rules_expiry`, active when `now >= expiry` | `ReduceOnlyRulesExpired` |
| `HostDefined` | `set_reduce_only_cause` / `clear_reduce_only_cause` | `ReduceOnlyHostDefined` |

- While any cause is active, orders that reduce or close the position pass and the rest are rejected. A flip counts as an increase.
- The kill switch is checked first: `Halted` also blocks reductions, and a `ReduceOnly` kill switch rejects with `ReduceOnlyRequired`.
- `reduce_only_causes` returns every active cause, and `AdmissionGate::visit_exposure_adding_orders` lists the resting orders to cancel so that only reductions are left.
- The causes belong to `HierarchicalGate` and `AdmissionGate`. `PreTradeGate` has no timestamp and does not know them.

### Transactional Admission Lifecycle & Semantics (`AdmissionGate`)

`AdmissionGate` implements `AdmissionEngine` with a two-phase hold model so failed downstream order submissions never leak collateral or open-order counts:

| Operation / Policy | Signature / Variants | Semantics & Invariants |
|---|---|---|
| **Reserve / Resize** | `reserve(...)`, `reserve_with_positions_version(...)`, `resize(...)`, `resize_with_positions_version(...)` | Evaluates 6-level hierarchy + margin/cash/fee checks and returns a move-only `AdmissionHold`. |
| **Commit / Rollback / Release** | `commit(hold, order_id)`, `try_commit(hold, order_id)`, `rollback(hold)`, `rollback_token(HoldToken)`, `rollback_replay_token(ReplayToken)`, `release(order_id)` | `commit` moves the hold into resting state; `rollback*` cancels an unsettled hold with zero resting mutation; `release` zeroes reserves on terminal `Filled`/`Cancelled`/`Expired` orders. |
| **Pending Cancel & Fills** | `mark_pending_cancel(order_id)`, `on_fill(order_id, filled_lots, fill_cash_quanta, fee_quanta)` | `PendingCancel` retains full reserves and `open_orders` counts until terminal `release`; partial/full fills decrement remaining reserves atomically. |
| **Open Interest Cap** | `set_open_interest_limit`, `update_open_interest`, `update_account_open_interest_capacity`, `open_interest_usage`, `on_fill_at` | Optional estimate per instrument, in lots or notional. An order is assumed to add all the exposure that it opens; orders that only reduce always pass. Live orders and holds reserve capacity, and the opening part of a fill keeps it until the host supplies later data. Missing, stale or future data rejects orders that add exposure. |
| **Privileged Closeout** | `evaluate_privileged(&PrivilegedCap, PrivilegedOrigin, ...)` | Bypasses normal admission restrictions for `LiquidationCloseout`, `AdlForcedMatch`, or `AdminIntervention` only with the gate's single-mint `PrivilegedCap`. |
| **`FillSubsetSemantics`** | `WorstCaseFillSubset` *(default)*, `AllOrdersFilled` | `WorstCaseFillSubset` guarantees solvency across every partial/full fill subset (never nets `Buy` + `Sell` orders to zero); `AllOrdersFilled` requires `FeeTreatment::Adr0014`. |
| **`FeeTreatment` & `FeeModel`** | `RestingFeesIncluded` *(default)*, `Adr0014`; `SellFeeBound::{NonIncreasing, BoundedByNotionalDelta, RequiresCertifiedIntervalBound}` | `RestingFeesIncluded` enforces index-independent fragmentation-safe per-lot fees (`max_fee_per_lot_index_independent`) and sell slack bounds; `Adr0014` excludes resting fees from `D_adm` and scenario shocks while deducting `max_fee_order` on LHS. |
| **`OptionBuybackPolicy`** | `CollateralDelta` *(default)*, `StrictCash(StrictCashDefaultPolicy)`, `PerInstrumentExemption` | Controls short-option buyback eligibility when cash is low or negative (`AllowPrivilegedOnly`, `AllowInReduceOnly`, `DenyAlways`). |
| **Margin Tiers (`LinearTierTable`)** | `new(Vec<LinearMarginTier>, ..)`, `from_rational(Vec<RationalMarginTier>, ..)` | Progressive tiers in basis points or as exact fractions. `RationalMarginTier::from_max_leverage` turns a maximum leverage of `15` and a maintenance fraction of `1/2` into `1/15` and `1/30`; the requirement is rounded up once, at the end. |
| **Chosen Leverage** | `set_leverage(account, instrument, Option<Leverage>, ..)`, `leverage`, `leverages`, `restore_leverage` | Initial margin becomes the whole notional divided by the leverage, for positions, resting orders, and the candidate; maintenance stays on the tiers. Above the maximum of the resulting tier, orders that add exposure are rejected with `LeverageAboveMaximum` and reductions pass. A change that raises the requirement needs the collateral for it; a rejected change has no effect. |
| **Margin Mode** | `set_margin_mode(account, instrument, MarginMode, ..)`, `margin_mode`, `margin_modes`, `restore_margin_mode`, `bucket_margin`, `account_margins` | `Cross` shares the collateral of the pool. `Isolated` and `IsolatedNoWithdrawal` give the position its own collateral and margin result. The mode changes only while the instrument is not in use. |
| **ADL Indicator** | `bucket_margin(..).collateral_quanta` -> `AdlMonitor::observe` | Separate from the gate: it reports how exposed a position is to an auto-deleveraging and never rejects an order. See below. |
| **Overflow Immunity (`2^126`)** | `IncrementalAccountCache` -> `MarginOracle` | Quantities/exposure terms reaching `ABS >= 2^126` transparently fall back to full-precision `MarginOracle::evaluate_margin` rather than overflowing `i128`. |

### Deterministic Rate Limiters (`rate_limit`)

| Type / Function | Complexity & Memory | Key Guarantees |
|---|---|---|
| `RingSlidingWindow` | `O(1)` amortized, `O(max_commands)` ring buffer | Exact sliding window (`check_and_record`); optional cancel exemption; clamps backward timestamps. |
| `BucketedSlidingWindow` | `O(1)` amortized, `O(num_buckets)` slots | Fixed-bucket sliding window for high-volume limits (e.g., `100_000` cmds/min) covering `>= window_ns` regardless of phase. |
| `ScaledTokenBucket` | `O(1)`, zero division on refill (`u128`, `10^-9` scale) | Path-independent refills (`refill`, `try_consume`); sub-step refills match a single `dt` step identically. |
| `ActionQuota` | `O(batch)` check, fixed memory | Cumulative quota (`initial_allowance` plus credit for traded notional) with separate ceilings for ordinary orders, risk-reducing orders, and cancels; `resync` takes the venue figures and keeps counting the actions still in flight. |
| `check_otr` | `O(1)` stateless check | Enforces `free_allowance + max_ratio * max(1, fills)` with optional `exempt_reduce_only` and cancel exemption. |
| `OpenOrderLimit` | `O(1)` per scope | Open order limit that grows with traded volume (`OpenOrderSchedule::limit_at`), an optional lower threshold for `reduce_only` and `trigger` orders, and optional slots kept free for them. |

### Optional Modules (`decimal`, `margin`, `analytics`)

| Feature | Module(s) | Key Types & Functions |
|---|---|---|
| `decimal` | `greeks`, `stress`, `sizing` | `PortfolioGreeks`, `UnitGreeks` (`Delta`, `Gamma`, `VegaPerVolPoint`, `ThetaPerDay`, `RhoPerRatePoint`, `Vanna`, `Volga`), `ExpiryBucket`, `GreeksLimits`, `check_oi_concentration`, `check_days_to_liquidate`, `check_venue_exposure`, `StressEngine`, `StressScenario`, `StressReport`, `StressMode`, `PerUnderlyingGreeksLimits`, `largest_tradable_quantity` |
| `margin` | `margin_adapter` *(implies `decimal`)* | `MarginRsOracle` bridging `margin-rs` (`TieredLinearIm`) with `U768` wide arithmetic for differential testing and out-of-domain fallback |
| `analytics` | `analytics::{cov, var, reval, tail, sizing, rng}` | `CovarianceMatrix`, `sample_covariance`, `ewma_covariance`, `ledoit_wolf_scaled_identity`, `ledoit_wolf_constant_correlation`, `project_psd_jacobi`, `cholesky_lower`, `parametric_var_es`, `cornish_fisher_var`, `historical_var_es`, `filtered_historical_var_es`, `monte_carlo_var_es`, `FullRevalPricer`, `historical_full_reval_var_es`, `filtered_historical_full_reval_var_es`, `PositionRevalPricer`, `RevalPortfolio`, `fit_gpd_pot`, `evt_var_es`, `compute_drawdown_metrics`, `kelly_weights`, `risk_parity_weights`, `volatility_target_scale`, `SplitMix64`, `Xoshiro256PlusPlus` |

## Workspace & Crate Architecture

```text
risk-rs (workspace)
├── risk-core/                     # Deterministic integer core (float_arithmetic = "deny")
│   └── src/
│       ├── lib.rs                 # Crate root (#![forbid(unsafe_code)], #![deny(missing_docs)])
│       ├── prelude.rs             # risk_core::prelude::*
│       ├── types/                 # IDs, ScopeKey, RiskContext, NewOrderInput, RejectReason, RiskError
│       ├── traits/                # AccountExposureView, ScopeExposureView, PriceSource, MarginOracle, FeeModel
│       ├── adl.rs                 # Auto-deleveraging exposure indicator, AdlMonitor
│       ├── rate_limit/            # RingSlidingWindow, BucketedSlidingWindow, ScaledTokenBucket, check_otr
│       ├── kill_switch/           # RiskMonitor, RiskMonitorConfig, RiskAction, ExactRejectWindow
│       ├── limits/                # ScopeLimits, ScopeOrderLedger, CompiledScopeRule, LuldBreaker, BorrowTracker
│       ├── gate/                  # PreTradeGate, HierarchicalGate, risk-reducing helpers
│       ├── incremental/           # LinearTierTable, IncrementalAccountCache, DenseScenarioCache
│       └── admission/             # AdmissionGate, AdmissionEngine, AdmissionHold, HoldToken, ReplayToken, PrivilegedCap
├── risk-portfolio/                # [decimal/margin] Unit-typed Greeks, stress engine, margin-rs adapter
│   └── src/
│       ├── lib.rs                 # Crate root (float_arithmetic = "deny")
│       ├── prelude.rs             # risk_portfolio::prelude::*
│       ├── greeks/                # Unit-typed PortfolioGreeks, ExpiryBucket, OI/DTL/venue concentration
│       ├── stress/                # StressEngine (full reval + 2nd-order Taylor, strict mode), StressReport
│       ├── sizing.rs              # Largest tradable quantity within a set of budgets
│       └── margin_adapter/        # [margin] MarginRsOracle wrapping margin-rs TieredLinearIm + U768
├── risk-analytics/                # [analytics] Standalone pinned-libm quantitative & tail-risk estimators
│   └── src/
│       ├── lib.rs                 # Crate root (#![forbid(unsafe_code)], #![deny(missing_docs)])
│       ├── prelude.rs             # risk_analytics::prelude::*
│       ├── error.rs               # AnalyticsError
│       ├── rng.rs                 # Deterministic SplitMix64 & Xoshiro256PlusPlus PRNGs
│       ├── cov.rs                 # Sample, EWMA, Ledoit-Wolf shrinkage, Jacobi PSD projection, Cholesky
│       ├── var.rs                 # Parametric/Cornish-Fisher/Historical/FHS/Monte Carlo VaR & ES
│       ├── reval.rs               # Historical / FHS VaR & ES with full repricing and component ES
│       ├── tail.rs                # EVT (GPD/POT) & Drawdown/Ulcer/Calmar metrics
│       └── sizing.rs              # Kelly weights, volatility targeting, risk parity
├── risk-rs/                       # Facade crate re-exporting all subsystems & unified prelude (`risk_rs::prelude::*`)
│   ├── src/
│   │   ├── lib.rs
│   │   └── prelude.rs
│   ├── benches/                   # Criterion (core_bench, liquidation_bench) & throughput percentile (throughput_bench) suites
│   └── tests/                     # Integration, property-based (proptest), and regression test suites
├── examples/                      # Runnable integration examples (`risk-examples`, publish = false)
│   ├── src/bin/                   # 7 end-to-end binaries covering all workspace crates
│   └── tests/run_all_examples.rs  # Integration test harness running every example binary
├── risk-ffi/                      # Stable C11 ABI (`0.2`) shared/static library (`librisk_ffi`, `risk.h`)
│   ├── include/risk.h             # Auto-generated C11 header (`cbindgen`)
│   ├── src/                       # FFI bindings (`unsafe_op_in_unsafe_fn` / `undocumented_unsafe_blocks` denied)
│   ├── risk_ffi.pc.in             # `pkg-config` template
│   └── tests/c/test_abi.c         # C11 ABI suite (ASan + UBSan)
├── risk-cpp/                      # Header-only C++20 RAII wrapper (`-fno-exceptions -fno-rtti`)
│   ├── include/risk.hpp           # Move-only handles, `Result<T>`, `Status`, `U128` / `I128`
│   └── tests/test_cpp.cpp         # C++20 ABI & RAII test suite (ASan + UBSan)
├── risk-go/                       # Zero-allocation Go module (`github.com/joaquinbejar/risk-rs/risk-go`)
│   ├── go.mod                     # Go 1.22+ CGo module over `risk-ffi` (`pkg-config: risk_ffi`)
│   └── *.go / risk_go_shims.h     # Idempotent `Close()` handles, `AdmissionScratch`, TLS errors
├── risk-py/                       # Python bindings (`risk-rs` / `import risk_rs`, excluded from Cargo workspace)
│   ├── pyproject.toml             # Maturin + PyO3 `0.30` (`abi3-py310`, Python `>=3.10`)
│   ├── python/risk_rs/            # Typed package + `.pyi` stubs (`py.typed`)
│   ├── src/                       # `core`, `portfolio` (`margin`), and `analytics` bindings
│   └── tests/                     # `pytest` + `mypy` suites
├── alloc-tests/                   # Excluded zero-heap-allocation counting GlobalAlloc verification crate
├── rules/global_rules.md          # Mandatory workspace architecture, determinism, and lint rules
├── scripts/check_public_hygiene.sh
├── CHANGELOG.md
└── CONTRIBUTING.md
```

### Workspace Crates

| Crate / Module | Role | Unsafe Policy | Published Target |
|---|---|---|---|
| `risk-core` | Deterministic integer pre-trade, rate-limit, kill-switch, incremental/scenario caches, and `AdmissionGate` | `#![forbid(unsafe_code)]` | crates.io |
| `risk-portfolio` | Unit-typed `Decimal` `PortfolioGreeks`, OI/DTL/venue checks, `StressEngine`, and `MarginRsOracle` | `#![forbid(unsafe_code)]` | crates.io |
| `risk-analytics` | Standalone `libm`-pinned covariance, VaR/ES/MC, EVT/GPD, drawdown, Kelly/risk parity | `#![forbid(unsafe_code)]` | crates.io |
| `risk-rs` | Unified facade crate re-exporting all Rust subsystems and `risk_rs::prelude::*` | `#![forbid(unsafe_code)]` | crates.io |
| `risk-ffi` | Stable C11 ABI (`0.2`) bindings (`cdylib`, `staticlib`, `rlib`) exposing `risk-core` | `unsafe_op_in_unsafe_fn = "deny"`, `undocumented_unsafe_blocks = "deny"` | crates.io + `librisk_ffi` |
| `risk-examples` | Runnable end-to-end integration examples (`publish = false`) | `#![forbid(unsafe_code)]` | — |

### Feature Flags (`risk-rs`)

| Feature | Default | Enables | Dependencies |
|---|---|---|---|
| `default` | Yes | Integer core (`PreTradeGate`, `HierarchicalGate`, `AdmissionGate`, `rate_limit`, `kill_switch`, `IncrementalAccountCache`, `DenseScenarioCache`) | `risk-core` (`thiserror`) |
| `serde` | No | `Serialize` / `Deserialize` derives across enabled crates | `risk-core/serde`, `risk-portfolio?/serde`, `risk-analytics?/serde`, `rust_decimal?/serde` |
| `decimal` | No | Unit-typed `PortfolioGreeks`, OI/DTL/venue concentration checks, and `StressEngine` | `risk-portfolio`, `rust_decimal` |
| `margin` | No | `MarginRsOracle` differential & fallback adapter (implies `decimal`) | `risk-portfolio/margin` (`margin-rs`) |
| `analytics` | No | Covariance shrinkage, VaR/ES/Monte Carlo, EVT/drawdown, Kelly/risk parity (`libm`) | `risk-analytics` (`libm`) |

Add `risk-rs` to your `Cargo.toml` (minimal integer core or with optional modules):

```toml
[dependencies]
# Minimal zero-float integer core (risk-core + thiserror only)
risk-rs = "0.7"

# Or enable Greeks, stress testing, margin-rs oracle, analytics, and serde
# risk-rs = { version = "0.7", features = ["serde", "margin", "analytics"] }
```

### Crates.io Publish Order

When releasing workspace crates to crates.io, publish in topological dependency order:

1. `risk-core`
2. `risk-portfolio`, `risk-analytics`, and `risk-ffi` (`risk-portfolio` and `risk-ffi` depend on `risk-core`; `risk-analytics` is standalone)
3. `risk-rs` (facade re-exporting `risk-core`, `risk-portfolio`, and `risk-analytics`)

## Status

`risk-rs` is currently at **`v0.7.0`** (Rust Edition **2024**, MSRV **`1.90`**). All pure-Rust library crates (`risk-core`, `risk-portfolio`, `risk-analytics`, `risk-rs`) enforce `#![forbid(unsafe_code)]` and `#![deny(missing_docs)]` (while `risk-ffi` enforces `missing_docs = "deny"`, `unsafe_op_in_unsafe_fn = "deny"`, and `undocumented_unsafe_blocks = "deny"` at its `extern "C"` boundary); `risk-core`, `risk-portfolio`, `risk-rs`, and `risk-ffi` enforce `[lints.clippy] float_arithmetic = "deny"`, while floating-point estimation lives strictly in `risk-analytics` (where `f64::mul_add` is banned and transcendentals route through `libm`), with all unit, property (`proptest`), zero-allocation (`alloc-tests`), MSRV, feature-matrix, clippy, package-tarball, rustdoc, and polyglot (`ffi-header-check`, `c-test`, `cpp-test`, `go-test`, `py-check`) gates verified.

## Quick Start

### Pre-Trade Gate, Rate Limiter & 6-Level Hierarchy

```rust
use risk_rs::prelude::*;

struct DemoHost {
    collateral: i128,
}

impl AccountExposureView for DemoHost {
    fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> { Ok(self.collateral) }
    fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> { Ok(self.collateral) }
    fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> { Ok(0) }
    fn position_lots(&self, _: AccountId, _: InstrumentId) -> Result<i64, RiskError> { Ok(0) }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> { Ok(0) }
    fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> { Ok(&[]) }
}

impl ScopeExposureView for DemoHost {
    fn scope_position_lots(&self, _: ScopeKey, _: InstrumentId) -> Result<i64, RiskError> { Ok(0) }
    fn scope_gross_notional(&self, _: ScopeKey) -> Result<i128, RiskError> { Ok(0) }
    fn scope_net_notional(&self, _: ScopeKey) -> Result<i128, RiskError> { Ok(0) }
    fn scope_equity_quanta(&self, _: ScopeKey) -> Result<Option<i128>, RiskError> {
        Ok(Some(self.collateral))
    }
}

fn main() -> Result<(), RiskError> {
    // 1. Fast single-level pre-trade check
    let mut gate = PreTradeGate::new();
    gate.set_limits(
        1,
        OrderLimits {
            max_order_qty: Some(100),
            max_position_abs: Some(500),
            max_open_orders: Some(16),
        },
    );
    let verdict = gate.evaluate(&OrderCheckInput {
        instrument_id: 1,
        side: Side::Buy,
        qty: 25,
        current_position: 100,
        open_orders: 2,
        resting_reducing: 0,
    });
    assert_eq!(verdict, RiskVerdict::Approved);

    // 2. Deterministic zero-division token bucket (10 tokens cap, 5 tokens/sec)
    let mut bucket = ScaledTokenBucket::new(10, 5, TimestampNs(0), true)?;
    assert!(bucket.try_consume(TimestampNs(1_000_000_000), 4, false)?);
    assert_eq!(bucket.whole_tokens(), 6);

    // 3. 6-level hierarchical gate with compiled rule
    let mut hgate = HierarchicalGate::new();
    hgate.set_scope_limits(
        ScopeKey::Global,
        ScopeLimits {
            max_order_qty: Some(50),
            ..ScopeLimits::default()
        },
    )?;
    hgate.set_scope_limits(
        ScopeKey::Account(AccountId(1)),
        ScopeLimits {
            kill_switch: KillSwitchMode::Active,
            aggregates: ScopeAggregateThresholds {
                max_open_orders: Some(8),
                ..ScopeAggregateThresholds::default()
            },
            ..ScopeLimits::default()
        },
    )?;

    let ctx = RiskContext {
        venue: VenueId(1),
        account: AccountId(1),
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument: InstrumentId(1),
    };
    let mut ledger = ScopeOrderLedger::new();
    for scope in ctx.scope_chain() {
        ledger.register_scope(scope);
    }
    let host = DemoHost { collateral: 1_000_000 };
    let rule = hgate.compile_rule(&ctx);
    let order = NewOrderInput {
        instrument_id: InstrumentId(1),
        kind: InstrumentKind::LinearFutureOrPerp,
        side: Side::Buy,
        qty_lots: 10,
        limit_price_ticks: 50_000,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks: 50_000,
        index_price_ticks: 50_000,
        tick_size: 1,
        is_cancel: false,
        reduce_only: false,
        trigger: false,
    };

    assert_eq!(
        hgate.evaluate_compiled(
            &rule,
            &ctx,
            &order,
            0,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(1_000_000_000),
            false,
        ),
        RiskVerdict::Approved
    );
    Ok(())
}
```

### Transactional Admission Lifecycle (`AdmissionGate`)

```rust
use risk_rs::prelude::*;

struct LedgerHost {
    collateral: i128,
}

impl AccountExposureView for LedgerHost {
    fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> { Ok(self.collateral) }
    fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> { Ok(self.collateral) }
    fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> { Ok(0) }
    fn position_lots(&self, _: AccountId, _: InstrumentId) -> Result<i64, RiskError> { Ok(0) }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> { Ok(0) }
    fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> { Ok(&[]) }
}

impl ScopeExposureView for LedgerHost {
    fn scope_position_lots(&self, _: ScopeKey, _: InstrumentId) -> Result<i64, RiskError> { Ok(0) }
    fn scope_gross_notional(&self, _: ScopeKey) -> Result<i128, RiskError> { Ok(0) }
    fn scope_net_notional(&self, _: ScopeKey) -> Result<i128, RiskError> { Ok(0) }
    fn scope_equity_quanta(&self, _: ScopeKey) -> Result<Option<i128>, RiskError> {
        Ok(Some(self.collateral))
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let tiers = LinearTierTable::flat(1_000, 500, 1)?; // 10% IM, 5% MM
    let config = AdmissionGateConfig {
        fill_subset_semantics: FillSubsetSemantics::WorstCaseFillSubset,
        fee_treatment: FeeTreatment::RestingFeesIncluded,
        ..AdmissionGateConfig::with_capacities(256)
    };
    let (mut gate, _cap) = AdmissionGate::new(config, tiers)?;

    let ctx = RiskContext {
        venue: VenueId(1),
        account: AccountId(1),
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument: InstrumentId(1),
    };
    gate.pre_register(AccountId(1), &ctx.scope_chain());

    let host = LedgerHost { collateral: 1_000_000 };
    let order = NewOrderInput {
        instrument_id: InstrumentId(1),
        kind: InstrumentKind::LinearFutureOrPerp,
        side: Side::Buy,
        qty_lots: 10,
        limit_price_ticks: 1_000,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks: 1_000,
        index_price_ticks: 1_000,
        tick_size: 1,
        is_cancel: false,
        reduce_only: false,
        trigger: false,
    };

    // 1. Reserve collateral and scope limits -> returns move-only AdmissionHold
    let hold = gate
        .reserve(
            &ctx,
            &order,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1_000),
        )
        .map_err(|r: RejectReason| format!("rejected: {r:?}"))?;

    // 2. Commit hold under venue OrderId (or call gate.rollback(hold) on send failure)
    let order_id = OrderId(42);
    gate.commit(hold, order_id);

    // 3. Apply fill and release when terminal
    gate.on_fill(order_id, 10, -10_000, 0);
    gate.release(order_id);
    assert_eq!(gate.account_reserved(AccountId(1)), (0, 0));
    Ok(())
}
```

#### Collateral pools

Some venues split an account into pools that do not share margin. Each pool has its own asset, cash quantum, and margin tiers:

```rust
use risk_rs::prelude::*;

fn pools(gate: &mut AdmissionGate) -> Result<(), RiskError> {
    let alt = CollateralPool {
        id: PoolId(7),
        asset: AssetId(2),
        cash_quantum: 1,
    };
    gate.register_collateral_pool(alt, LinearTierTable::flat(2_000, 1_000, 1)?)?;
    gate.assign_instrument_pool(InstrumentId(1), PoolId::DEFAULT)?;
    gate.assign_instrument_pool(InstrumentId(50), alt.id)?;
    // One unit of the pool is worth 1.5 units of the default pool: the rate comes from the host.
    gate.set_pool_valuation(
        alt.id,
        Some(PoolValuation {
            numerator: 3,
            denominator: 2,
        }),
    )
}
```

- An order is checked against the collateral of its own pool and reserves from it only. The host serves the figures of each pool through `AccountExposureView::pool_cash_quanta`, `pool_collateral_quanta`, and `pool_open_positions`. A view without them covers only the default pool, and orders of other pools fail.
- After the first registration or assignment, an instrument without a pool is rejected with `InstrumentPoolUnassigned`.
- Order counts and lots add across pools. Monetary scope limits are in the asset and quantum of the default pool; an order of a pool with another unit and no valuation is rejected with `PoolValuationMissing` wherever such a limit applies, reductions included. Notionals and equity returned by `ScopeExposureView` must be in that unit too.
- `change_instrument_pool` fails while the instrument has a position, an order, a cancel not yet confirmed, a hold, or a replacement in progress.
- Pools also take exact fractional rates such as `1/15`: `LinearTierTable::from_rational` in Rust and Python, `risk_admission_gate_register_pool_rational` in C, `register_pool_rational` in C++, and `RegisterPoolRational` in Go.
- `MarginRsOracle::new_for_pool` and `IncrementalAccountCache::with_pool` build the oracle and the cache of one pool.
- To restore a gate, save `collateral_pools()`, `instrument_pools()`, and the tiers, apply them to a new gate, and replay.

#### Isolated margin

A position can have its own collateral, apart from the pool of its instrument:

```rust
use risk_rs::prelude::*;

fn isolate(
    gate: &mut AdmissionGate,
    account: AccountId,
    instrument: InstrumentId,
    host: &dyn AccountExposureView,
) -> Result<BucketMargin, RejectReason> {
    gate.set_margin_mode(account, instrument, MarginMode::Isolated, host)?;
    // The bucket that backs the instrument: now its own collateral, before the pool.
    let bucket = gate
        .margin_bucket(account, instrument)
        .ok_or(RejectReason::InstrumentPoolUnassigned)?;
    gate.bucket_margin(account, bucket, host, &ZeroFeeModel, None)
}
```

- The host keeps the balance of each isolated position and serves it, with its unrealized profit and loss, through `AccountExposureView::isolated_margin`. The figures and positions of the pool must not include it. Without that method the orders of the instrument are rejected.
- Orders of an isolated instrument reserve from the free collateral of the pool what they may move to the position: margin, fees, and adverse distance to the mark. A flip reserves the whole new side.
- A loss of an isolated position never changes the margin of the pool or of another isolated position, and its profit is not free collateral of the pool.
- An order that increases the position is rejected with `IsolatedMarginInsufficient` while the balance is below the initial margin of the position. Add margin first: `check_isolated_deposit` says if the pool has it. Reductions always pass.
- `check_isolated_withdrawal` leaves in the position the greater of its initial margin and the transfer requirement of the venue, which the host supplies. `IsolatedNoWithdrawal` rejects every manual withdrawal; reducing or closing the position still releases margin.
- `settle_isolated_fill` computes the transfers of a fill. Reductions release margin in proportion and the last one releases everything. A loss beyond the margin is reported as `shortfall_quanta` and is not charged to the pool. The host applies the result, updates the position, and calls `on_fill` as one step.
- To restore a gate, apply `margin_modes()` with `restore_margin_mode` after the pools and before the leverages and the orders.

#### Funding of perpetual positions

The gate can reserve the funding that a position is expected to pay and limit what it has paid. It is off until an instrument has a configuration:

```rust
use risk_rs::prelude::*;

const HOUR: u64 = 3_600_000_000_000;

fn funding(
    gate: &mut AdmissionGate,
    instrument: InstrumentId,
    now: TimestampNs,
    next_payment: TimestampNs,
    index_price: TimedPrice,
) -> Result<(), RiskError> {
    let config = FundingConfig {
        reserve_payments: 24,
        payment_interval_ns: HOUR,
        max_rate: Some(FundingRate::new(1, 1_000)?),
        max_paid: Some(FundingPaidLimit {
            mode: FundingPaidMode::Net,
            max_quanta: 50_000,
        }),
        max_rate_age_ns: 60_000_000_000,
        max_index_age_ns: 5_000_000_000,
    };
    let data = FundingData {
        rate: FundingRate::new(1, 80_000)?, // 0.125 basis points: longs pay
        timestamp: now,
        next_payment,
        index_price,
    };
    gate.set_funding(instrument, config, data)
}
```

- The reserve is `lots * index price * rate * payments`, rounded up, and it is added to the initial margin of the side that pays. Isolated positions charge it to their own margin and the others to their pool. Funding that would be received never lowers the requirement, and the maintenance margin does not change.
- `update_funding` supplies new rates and index prices. A newer `ReferenceQuote::oracle_price` also updates the index price.
- With an old or future rate or index price, orders that add exposure are rejected and reductions pass. With a reserve, this also applies to the data of the other positions that share the collateral.
- At `max_rate` the side that pays takes no more exposure. At `max_paid` a position only accepts reductions.
- Apply each payment to the balance and call `record_funding_payment` before the next order. The payment then leaves the reserve. A repeated or lower identifier is ignored. Move `next_payment` forward only after reporting the payments before it.
- The counters follow the fills: they restart when the position closes or flips and stay after a partial reduction. `restart_funding_counters` covers a close that the gate did not see.
- A custom `MarginOracle` must not include funding: the gate adds the reserve to its result.
- The minimum distance to liquidation counts the reserve where the fills leave it: an order of an isolated instrument takes it from the pool and brings it to the position. The reserve never changes `BucketMargin::collateral_quanta`, so it does not change the auto-deleveraging indicator.
- To restore a gate, save `funding()` and load it with `restore_funding`.

#### Minimum distance to liquidation

`ScopeLimits::min_liquidation_distance_bps` asks that, after an order, every position that shares collateral with it stays at least that far from its liquidation price: `(mark - price) / mark` for a long position and `(price - mark) / mark` for a short one. The gate does not compute liquidation prices. The host gives them through `AccountExposureView::liquidation_prices`, and the gate describes the state after the order:

```rust
use risk_rs::prelude::*;

/// Gives the gate the prices of a host function, or nothing when it does not know them.
struct Prices<F>(F);

impl<F: Fn(&LiquidationQuery<'_>) -> Option<u128>> LiquidationPriceSource for Prices<F> {
    fn liquidation_price(&self, q: &LiquidationQuery<'_>) -> Result<LiquidationPrice, RiskError> {
        // `q` has the positions of the bucket after the fills, the one to price
        // (`target_position`), and the equity at their marks (`collateral_quanta`).
        Ok((self.0)(q).map_or(LiquidationPrice::Unknown, LiquidationPrice::At))
    }
}

fn require_five_percent(gate: &mut AdmissionGate, account: AccountId) -> Result<(), RiskError> {
    gate.hierarchy_mut().set_scope_limits(
        ScopeKey::Account(account),
        ScopeLimits {
            min_liquidation_distance_bps: Some(500),
            ..ScopeLimits::default()
        },
    )
}
```

- An order that adds risk needs every affected position at the minimum: all those of the cross bucket, or the isolated one and also the cross bucket of the pool that gives its margin.
- The check covers partial fills of the order, the resting orders, and the holds. It asks for one state per position that is at least as bad as any of those combinations, so it can reject an order whose full fill alone would pass. The proof is in the documentation of the module `admission::liquidation`.
- A reduction below the minimum passes if it does not make the worst case of any position shorter. A position already beyond its liquidation price has a negative distance, and its orders are rejected with `BeyondLiquidationPrice`, reductions included: use the privileged closeout.
- An unknown price or an error rejects orders that add risk with `LiquidationPriceUnknown` and lets reductions pass. `NotLiquidatable` passes.
- The source must use a maintenance margin that adds an amount per position, with a rate that does not go down with size. A margin with offsets has to answer for their worst case.
- Cost: one call per position for an order that adds risk and two for a reduction, more for positions that the orders can flip and for isolated ones. `cargo bench -p risk-rs --bench liquidation_bench` measures it without the time of the source: on a server CPU, 0.2 µs more per order with one position and 9 µs more with 128, or 0.3 µs and 12 µs for a reduction. There are no calls without the limit.
- `PreTradeGate` does not have this limit, and `HierarchicalGate::evaluate` rejects with `LiquidationPriceUnknown` the orders that add risk while it is set. Withdrawals and changes of leverage do not check it.
- In C the source is a callback of `risk_account_snapshot_t`; C++ has `risk::set_liquidation_source`, Go `AccountSnapshot.LiquidationPrice`, and Python `AccountSnapshot(liquidation_price=...)`.

The example [`minimum_liquidation_distance`](examples/src/bin/minimum_liquidation_distance.rs) gets the prices from [`liquidation-rs`](https://github.com/joaquinbejar/liquidation-rs), with maintenance tiers.

#### Auto-deleveraging (ADL) indicator

In an auto-deleveraging a venue closes profitable positions without an order of their owners, which can leave a hedged book with an uncovered leg. `AdlMonitor` watches how exposed each position is and raises an alert; it never rejects or sends an order.

```rust
use risk_rs::prelude::*;

fn watch(
    monitor: &mut AdlMonitor,
    gate: &mut AdmissionGate,
    account: AccountId,
    position: PositionEntry,
    host: &dyn AccountExposureView,
) -> Result<Option<AdlAlert>, RejectReason> {
    // The pool of the instrument, or the position itself when it is isolated.
    let bucket = gate
        .margin_bucket(account, position.instrument_id)
        .ok_or(RejectReason::InstrumentPoolUnassigned)?;
    let equity = gate.bucket_margin(account, bucket, host, &ZeroFeeModel, None)?;
    let exposure = AdlExposure {
        account,
        pool: equity.pool,
        position,
        account_value_quanta: equity.collateral_quanta,
    };
    let update = monitor.observe(&exposure).map_err(|_| RejectReason::InvalidState)?;
    Ok(update.alert)
}

/// Alert at an index of 20 and arm it again at 15, with room for 64 raised alerts.
fn new_monitor() -> Result<AdlMonitor, RiskError> {
    let thresholds = AdlThresholds::new(AdlThreshold::new(20, 1)?, AdlThreshold::new(15, 1)?)?;
    let config = AdlMonitorConfig { formula: AdlFormula::ProfitToEntry, thresholds };
    AdlMonitor::new(config, 64)
}
```

- It is an indicator and not a probability: the place in the queue also depends on other accounts.
- The host chooses the formula. `AdlFormula::MarkToEntry` is the index that a venue [publishes](https://hyperliquid.gitbook.io/hyperliquid-docs/trading/auto-deleveraging), `(mark / entry) * (notional / account value)`. It covers longs only: for a short the result is `NotDefined`, because the page does not state one.
- `AdlFormula::ProfitToEntry` is `(unrealized profit / entry notional) * (notional / account value)` and covers both sides. It is not official and no venue has confirmed it; an unofficial [analysis](https://osec.io/blog/hyperliquid-risk-engine/) describes a similar quantity.
- `PositionEntry::basis_quanta` must be the entry notional without fees, funding, or realized profit. The entry price comes from it.
- A zero basis, an account value that is not positive, a position without profit, and a closed position have their own result instead of an index.
- The alert is reported once and is armed again, without a report, at the lower threshold or when the profit disappears. Each `(account, pool, instrument)` has its own state, which a close or a flip resets. Report each close with a zero position or with `reset`.
- `raised()` and `restore` save and rebuild the state; with `feature = "serde"` the whole monitor can be saved.

## Polyglot Bindings (C11, C++20, Go, Python)

`risk-rs` provides first-class bindings for C, C++, Go, and Python backed directly by the Rust workspace:

| Binding | Directory | ABI / Runtime | Exposed Scope | Key Guarantees |
|---|---|---|---|---|
| **C11 (`risk-ffi`)** | [`risk-ffi/`](risk-ffi) | C11 ABI `0.2` (`librisk_ffi`, `risk.h`, `risk_ffi.pc.in`) | `risk-core` (`PreTradeGate`, `HierarchicalGate`, `AdmissionGate`, `RiskMonitor`, `DenseScenarioCache`, rate limiters, `BorrowTracker`, `LuldBreaker`) | `catch_unwind` + handle poisoning, `risk_u128_t`/`risk_i128_t`, zero hot-path allocations |
| **C++20 (`risk-cpp`)** | [`risk-cpp/`](risk-cpp) | Header-only (`risk.hpp`, `-std=c++20 -fno-exceptions -fno-rtti`) | C11 ABI `0.2` via RAII wrappers | Move-only handles, `risk::Result<T>` / `risk::Status`, `risk::U128` / `risk::I128` |
| **Go (`risk-go`)** | [`risk-go/`](risk-go) | Go `1.22+` CGo (`pkg-config: risk_ffi`) | C11 ABI `0.2` | `sync.Once` ABI guard, idempotent `Close()`, TLS error capture, `AdmissionScratch` (0 hot-path Go allocs) |
| **Python (`risk-py`)** | [`risk-py/`](risk-py) | Python `>=3.10` (`PyO3 0.30` `abi3-py310` + `maturin`) | `risk-core`, `risk-portfolio` (`margin`), `risk-analytics` | `risk-rs` package (`import risk_rs`), `.pyi` type stubs (`py.typed`), `pytest` + `mypy` verified |

### C11 (`risk-ffi`) & C++20 (`risk-cpp`)

Build `librisk_ffi` (static and shared library) and include [`risk-ffi/include/risk.h`](risk-ffi/include/risk.h) for C11 or [`risk-cpp/include/risk.hpp`](risk-cpp/include/risk.hpp) for zero-exception C++20:

```sh
cargo build --release -p risk-ffi
clang++ -std=c++20 -fno-exceptions -fno-rtti -Irisk-ffi/include -Irisk-cpp/include \
  your_app.cpp target/release/librisk_ffi.a -o your_app
```

### Go (`risk-go`)

Install the Go module (requires `librisk_ffi` and `risk_ffi.pc` discoverable via `PKG_CONFIG_PATH`):

```sh
go get github.com/joaquinbejar/risk-rs/risk-go@v0.6.0
```

See [`risk-go/README.md`](risk-go/README.md) or run `make go-test` from the repository root to verify with `-race` and `GOEXPERIMENT=cgocheck2`.

### Python (`risk-py`)

Install or build the `risk-rs` Python package and import `risk_rs`:

```sh
cd risk-py && maturin develop --release
```

```python
import risk_rs as risk

gate = risk.PreTradeGate()
gate.set_limits(1, risk.OrderLimits(max_order_qty=10, max_position_abs=20))
verdict = gate.evaluate(
    risk.OrderCheckInput(instrument_id=1, side=risk.Side.Buy, qty=5, current_position=0)
)
assert verdict.is_approved()
```

See [`risk-py/README.md`](risk-py/README.md) for details (`pytest` + `mypy` verified via `make py-check`).

## Performance Analysis

Full per-batch mean latency percentiles (`p50`, `p95`, `p99`, `p99.9`), sustained throughput (`ops/sec`), Criterion point estimates with 95% confidence intervals, memory footprint tables, and methodology live in [**`BENCHMARKS.md`**](BENCHMARKS.md).

Representative single-threaded baselines measured on Apple Silicon (M5 Max `arm64`, `rustc 1.100.1`, `--all-features`, release profile `lto = "thin"`, `codegen-units = 1`; absolute numbers are hardware- and workload-dependent):

| Benchmark | Batch | Batch-Mean p50 (`throughput_bench`) | Batch-Mean p99.9 (`throughput_bench`) | Sustained Throughput | Criterion Point Estimate |
|---|---:|---:|---:|---:|---:|
| `evaluate_kill_switch_halted` | 4096 | **0.73 ns** | 0.97 ns | **1,347.57 M ops/s** | **732.50 ps** |
| `evaluate_reject_position_limit` | 4096 | **2.21 ns** | 2.98 ns | **446.15 M ops/s** | **2.2527 ns** |
| `evaluate_approve_dense_1024` | 4096 | **2.28 ns** | 3.12 ns | **430.18 M ops/s** | **2.4049 ns** |
| `scaled_token_bucket_consume` | 4096 | **2.67 ns** | 3.36 ns | **369.75 M ops/s** | **1.8972 ns** |
| `evaluate_approve_sparse_1024` | 4096 | **8.87 ns** | 15.86 ns | **112.26 M ops/s** | **8.4938 ns** |
| `dense_scenario_cache_s15_evaluate_candidate_delta` (`O(S)`, `S = 15`) | 1024 | **15.26 ns** | 23.32 ns | **65.80 M ops/s** | **14.789 ns** |
| `dense_scenario_cache_s15_apply_leg_delta` (`O(S)`, `S = 15`) | 1024 | **22.79 ns** | 30.35 ns | **43.82 M ops/s** | **23.358 ns** |
| `incremental_cache_evaluate_versioned_100p_100r` | 512 | **45.90 ns** | 199.79 ns | **19.02 M ops/s** | **46.502 ns** |
| `portfolio_greeks_apply_fill` (`500` pos, `10` underlyings) | 1024 | **55.91 ns** | 67.91 ns | **17.81 M ops/s** | **56.484 ns** |
| `hierarchical_gate_6level_compiled_replaced` | 64 | **79.44 ns** | 98.31 ns | **12.45 M ops/s** | **81.758 ns** |
| `admission_reserve_rollback_hold` | 256 | **115.39 ns** | 177.41 ns | **8.54 M ops/s** | **113.47 ns** |
| `admission_reserve_commit_release` | 256 | **220.05 ns** | 294.60 ns | **4.52 M ops/s** | **216.69 ns** |
| `hierarchical_gate_6level` *(uncompiled)* | 64 | **322.91 ns** | 548.17 ns | **3.11 M ops/s** | **265.93 ns** |
| `stress_grid_500_options_15_scenarios` | 1 | **10.75 µs** | 11.96 µs | **0.09 M ops/s** | **10.354 µs** |
| `margin_rs_oracle_wide_64p_64r_5tier_18dp` | 4 | **22.85 µs** | 28.40 µs | **0.04 M ops/s** | **21.891 µs** |
| `ledoit_wolf_cov_32x32` | 4 | **34.25 µs** | 37.63 µs | **0.03 M ops/s** | **33.124 µs** |
| `mc_var_10k_paths_50_assets` *(dense cov)* | 1 | **3.46 ms** | 3.59 ms | **—** | **3.3398 ms** |

### Memory & Allocation Guarantees

- **Zero Hot-Path Heap Allocations**: Verified by [`alloc-tests/src/lib.rs`](alloc-tests/src/lib.rs) (`risk-alloc-tests`) using a custom `#[global_allocator]` counting wrapper across `PreTradeGate::evaluate`, `HierarchicalGate::evaluate`, `RingSlidingWindow`, `BucketedSlidingWindow`, `ScaledTokenBucket`, `IncrementalAccountCache` (including mixed-mark position-less `rebuild` / `apply_order` / `remove_order` / `on_fill` and differing-mark overlays when pre-sized), and `AdmissionGate` (`reserve`, `reserve_with_positions_version`, `resize`, `commit`, `on_fill`, `rollback`, `rollback_token`, `release` after startup capacity sizing and pre-registration).
- **Predictable Contiguous & Slab Storage**:
  - `PreTradeGate`, `HierarchicalGate`, and `ScopeOrderLedger` use `O(1)` dense `Vec` tables for IDs `< 4_096` and open-addressing SplitMix64 `SlotMap` hash tables for sparse IDs.
  - `AdmissionGate` pre-allocates order/pending/line slabs, open-addressing `SlotHashTable` indices, and a 4-way set-associative generation-stamped `RuleCache` (`reserve_order_capacity`, `reserve_rule_cache_with_bodies`).
  - `IncrementalAccountCache` stores resting orders in `240 B` `RestingNode`s, lazy `32 B` `ShapeNode`s, and intrusive `64 B` balanced AVL `MarkPairNode`s (`248.4 B/order` unreserved lazy index on `1M` orders; `348.61 MiB` full pre-reserved `1M`-order footprint with `materialize_scratch` via `reserve_resting_capacity`, or `275.48 MiB` via `reserve_resting_capacity_with_mark_pairs(1_000_000, 1_024)`). See [`BENCHMARKS.md`](BENCHMARKS.md) for the full footprint breakdown.

## Makefile Commands

This project includes a [`Makefile`](Makefile) for formatting, linting, MSRV, feature-matrix, testing, documentation, benchmarks, hygiene, and pre-push verification:

```sh
make fmt             # Check rustfmt formatting (cargo fmt --all -- --check)
make clippy          # Run clippy across workspace targets (default and --all-features, -D warnings)
make msrv            # Verify MSRV compilation under Rust 1.90.0 (default and --all-features)
make feature-matrix  # Check every feature combination across all workspace crates
make test            # Run workspace unit, doc, example, and integration tests (default and --all-features)
make release         # Run release-mode workspace tests and performance guards
make doc             # Build workspace rustdoc with RUSTDOCFLAGS="-D warnings"
make bench           # Run Criterion microbenchmarks (cargo bench -p risk-rs --all-features --bench core_bench)
make throughput      # Run batched percentile & throughput suite (throughput_bench)
make alloc-test      # Run the zero-heap-allocation GlobalAlloc verification suite (release)
make hygiene         # Verify public hygiene (scripts/check_public_hygiene.sh)
make ffi-header-check # Verify risk-ffi/include/risk.h matches cbindgen output
make c-test          # Run C11 ABI tests (static + shared) under ASan + UBSan
make cpp-test        # Run C++20 RAII tests (-fno-exceptions -fno-rtti) under ASan + UBSan
make go-test         # Run Go CGo tests with -race and GOEXPERIMENT=cgocheck2
make py-check        # Run Python fmt, clippy, maturin build, pytest, and mypy
make pre-push        # Run full release gate across Rust, C11, C++20, Go, Python, hygiene, and packaging
```

## Contribution, Governance & Contact

Contributions are welcome! Please read [`CONTRIBUTING.md`](CONTRIBUTING.md), [`rules/global_rules.md`](rules/global_rules.md), and [`CHANGELOG.md`](CHANGELOG.md), then:

1. Fork the repository.
2. Create a feature or bug-fix branch.
3. Make your changes and run `make pre-push` to verify formatting, clippy lints, MSRV, feature matrix, tests, docs, zero-allocation checks, public hygiene, and benchmark compilation.
4. Commit your changes and push your branch to your fork.
5. Open a pull request against `main`.

### Contact Information

- **Author**: Joaquín Béjar García
- **Email**: jb@taunais.com
- **Telegram**: [@joaquin_bejar](https://t.me/joaquin_bejar)
- **Repository**: <https://github.com/joaquinbejar/risk-rs>
- **Documentation**: <https://docs.rs/risk-rs>

**License**: MIT
