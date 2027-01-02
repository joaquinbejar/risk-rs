# Changelog

All notable changes to `risk-rs` and its workspace crates (`risk-core`, `risk-portfolio`, `risk-analytics`, `risk-rs`, `risk-ffi`) will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.8.0] - 2027-01-02

This version breaks source compatibility in Rust, the C ABI, and data saved in positional binary formats. Results do not change while the new features are not used.

### Breaking in Rust
- `RejectReason` has 34 new variants: `LeverageAboveMaximum` (`#269`), `InstrumentPoolUnassigned`, `PoolValuationMissing`, and `CollateralPoolMismatch` (`#270`), `ActionQuotaExceeded` (`#272`), `OpenOrderLimitExceeded` and `ProtectiveOrderLimitExceeded` (`#273`), nine for the oracle and mark prices (`#276`), four for the reduce-only causes (`#277`), three for the open interest limit (`#279`), four for the margin modes (`#271`), three for the distance to liquidation (`#274`), and four for funding (`#275`). An exhaustive `match` needs them.
- `NewOrderInput` and `OrderShape` have two new fields, `reduce_only` and `trigger`, and `ScopeAggregateThresholds` has `open_order_limit` (`#273`).
- `ReferenceQuote` has two new fields, `oracle_price` and `mark_price`, and now implements `Default`, so a literal can end in `..ReferenceQuote::default()`. `ScopeLimits` has `reference_prices` (`#276`), and `EffectiveOrderRule` has `reference_prices` (`#276`) and `market` (`#277`). Both end with `min_liquidation_distance_bps` (`#274`).
- `MarginQuery` has a new `leverages` field. Code that builds one needs `leverages: &[]`; a custom `MarginOracle` must apply these leverages to agree with the gate. A Python oracle receives the `leverages` keyword once an account has chosen one (`#269`).
- `MarginQuery` also has a new `pool` field. Code that builds one adds `pool: CollateralPool::default()`, or ends the literal with `..MarginQuery::default()`, which covers both new fields (`#270`).
- `AdmissionGate::resize` returns `InvalidState` when the flags of the old shape differ from those of the live order (`#273`).
- `LinearTierTable::tiers` returns an empty slice when a rate is not a whole number of basis points; `rational_tiers` always returns the exact tiers (`#268`).

### Breaking in C, C++, and Go
- The C ABI is now `0.2`: the library is `librisk_ffi.so.0.2` (`librisk_ffi.0.2.dylib` on macOS) and the Go package requires it. Programs built for `0.1` must be compiled again.
- `risk_account_snapshot_t` ends with a new field `pool_id`, `0` for the default pool (`#270`), and then `isolated` and `isolated_len`, `NULL` and `0` without isolated positions (`#271`), and `liquidation_price` and `liquidation_user_data`, `NULL` without a source of liquidation prices (`#274`).
- `risk_order_shape_t`, `risk_scope_aggregate_thresholds_t`, and `risk_scope_limits_t` are larger. `risk_new_order_input_t` keeps its size: `reduce_only` and `trigger` use bytes that were padding, so they must be set (`#273`).
- `risk_scope_limits_t` also has `reference_prices` at the end, and `risk_reference_quote_t` is larger, with `oracle_price` and `mark_price` at the end (`#276`).
- `risk_scope_limits_t` ends with `min_liquidation_distance_bps` and `has_min_liquidation_distance_bps` (`#274`).

### Breaking in saved data
- With `feature = "serde"`, `LinearTierTable` has a new `rational_tiers` field and is validated when it is read (`#268`). `NewOrderInput`, `OrderShape`, and `ScopeAggregateThresholds`, and therefore `ScopeLimits` and `HierarchicalGate`, have the new fields of `#273`. `ReferenceQuote`, `ScopeLimits`, and `EffectiveOrderRule` have those of `#276`. `EffectiveOrderRule` has `market` and `HierarchicalGate` ends with `market_states` (`#277`); without them a market is read as having no causes. `ScopeLimits` and `EffectiveOrderRule` end with `min_liquidation_distance_bps` (`#274`). Self-describing formats such as JSON still read data from 0.7.0; positional binary formats need the data to be written again.

### Added
- Exact rational margin rates: `MarginRate`, `Leverage`, `RationalMarginTier` (with `from_max_leverage`), `LinearTierTable::from_rational`, `rational_tiers`, `rate_denominator`, and `MAX_COMMON_RATE_DENOMINATOR`. Rates such as `1/15` and `1/30` are no longer rounded to basis points. Tables built from `LinearMarginTier` give the same results as before (`#268`).
- `MarginRsOracle::from_tier_table`: evaluates exact fractions without converting them to `Decimal` (`#268`).
- C `risk_rational_tier_t`, `risk_admission_gate_create_rational`, and `risk_rational_tier_from_leverage`, with their C++, Go, and Python equivalents (`#268`).
- Leverage chosen per account and instrument: `AdmissionGate::set_leverage`, `leverage`, `leverages`, and `restore_leverage`. The initial margin of positions, resting orders, and candidates becomes the whole notional divided by the leverage; the maintenance margin stays on the tiers. Without a chosen leverage nothing changes (`#269`).
- `RejectReason::LeverageAboveMaximum` (C code `27`): an order that adds exposure, or a change of leverage, is above the maximum of the tier of the resulting notional. Reductions still pass (`#269`).
- `LinearTierTable::{im_for_lots_at, margin_for_lots_at, max_leverage_for_lots, highest_max_leverage}`, `IncrementalAccountCache::{set_leverage, leverage, leverages}`, and `InstrumentLeverage` (`#269`).
- C `risk_leverage_t`, `risk_account_leverage_t`, and `risk_admission_gate_{set,restore,get}_leverage` and `risk_admission_gate_leverages`, with their C++, Go, and Python equivalents (`#269`).
- `ActionQuota`: a cumulative action quota that grows with traded volume, with a separate ceiling for cancels, a reserve for orders that reduce risk, batches with weights, resynchronization with the usage reported by the venue, and optional recovery with time. Available in Rust, C, C++, Go, and Python. New reject reason `ActionQuotaExceeded` (C code `35`) (`#272`).
- `OpenOrderLimit`: open order limit per scope, with an optional lower threshold for reduce-only and trigger orders and optional slots kept free for them. A replacement keeps its slot and is checked again if it changes between ordinary and protective (`#273`).
- `OpenOrderSchedule::limit_at`: open order limit from a base, a step of traded volume and a cap; also `risk_open_order_limit_at` in C, `open_order_limit_at` in C++ and `OpenOrderSchedule` in Go and Python (`#273`).
- `RejectReason::OpenOrderLimitExceeded` (C code `36`) and `RejectReason::ProtectiveOrderLimitExceeded` (C code `37`) (`#273`).
- Independent collateral pools per account (`#270`): `PoolId`, `CollateralPool`, `PoolValuation`, and on `AdmissionGate` `register_collateral_pool`, `set_default_pool_asset`, `assign_instrument_pool`, `change_instrument_pool`, `set_pool_valuation`, `pre_register_account_pool`, `collateral_pools`, `instrument_pools`, `instrument_pool`, `order_pool`, `pool_reserved`, and `pool_requirement`. A gate without pools decides as before.
- `AccountExposureView::pool_cash_quanta`, `pool_collateral_quanta`, and `pool_open_positions`, with defaults that serve the default pool and fail for any other (`#270`).
- `MarginRsOracle::new_for_pool`, `MarginRsOracle::from_tier_table_for_pool`, `MarginRsOracle::pool`, `IncrementalAccountCache::with_pool`, `IncrementalAccountCache::pool`, `AdmissionHold::pool`, `ScopeAggregateThresholds::has_monetary_limit`, and `Default` for `MarginQuery` (`#270`).
- The same pool operations in C (`risk_admission_gate_*_pool*`), C++, Go, and Python (`#270`). `risk_admission_gate_register_pool_rational`, `register_pool_rational` in C++, and `RegisterPoolRational` in Go register a pool with exact rates such as `1/15` (`#268`, `#270`).
- `RejectReason::InstrumentPoolUnassigned`, `PoolValuationMissing`, and `CollateralPoolMismatch` (C codes `29`, `30`, and `31`) (`#270`).
- `set_leverage` uses the tiers, positions, and collateral of the pool of the instrument, and a chosen leverage follows its instrument to another pool (`#269`, `#270`).
- `ReferencePriceLimits`, `PriceBand`, `TimedPrice`, and `check_reference_prices`: separate limits for the order against the oracle, the order against the mark, and the mark against the oracle, with a maximum age for each price. Each band can limit the adverse side, the passive side, or both, and each reject reason names the price that failed. Available in C, C++, Go, and Python. All limits are off by default (`#276`).
- Nine reject reasons for these limits, `OraclePriceMissing` to `MarkBandExceeded` (C codes `38` to `46`) (`#276`).
- Reduce-only state per market with independent causes (`#277`): `ReduceOnlyCause` (`SessionClosed`, `VenueNotice`, `RulesExpired`, `HostDefined`), set and cleared one by one with `HierarchicalGate::set_reduce_only_cause` and `clear_reduce_only_cause`. The market stays in reduce-only while any cause is active, whatever the kill switch or the scope limits say, and `Halted` still blocks everything.
- `HierarchicalGate::set_market_rules_expiry`: from that timestamp on, the market is in reduce-only without any other call from the host (`#277`).
- `HierarchicalGate::reduce_only_causes` returns every active cause. The reject reasons `ReduceOnlySessionClosed`, `ReduceOnlyVenueNotice`, `ReduceOnlyRulesExpired`, and `ReduceOnlyHostDefined` name the first one in that order (`#277`).
- `AdmissionGate::visit_exposure_adding_orders` and `exposure_adding_orders_into`: resting orders of a market that add exposure, in every account, so that the host can cancel them (`#277`).
- The same operations in C, C++, Go, and Python, with the C codes `48` to `51` for the new reject reasons (`#277`).
- Open interest limit per instrument in `AdmissionGate`, as a conservative estimate (`#279`): `OpenInterestConfig` (unit and source), `OpenInterestData`, `AccountOpenInterestCapacity`, `set_open_interest_limit`, `update_open_interest`, `update_account_open_interest_capacity`, `clear_open_interest_data`, `open_interest_usage`, and `open_interest` / `restore_open_interest` to save the state. Off by default. Available in C, C++, Go, and Python, except for saving the state.
- `AdmissionEngine::on_fill_at`: a fill with its time. With an open interest limit, a fill reported through `on_fill` keeps its capacity until `acknowledge_untimed_open_interest_fills` (`#279`).
- `RejectReason::OpenInterestCapExceeded`, `OpenInterestDataUnavailable`, and `OpenInterestDataFromFuture` (C codes `54`, `55`, and `56`) (`#279`).
- C, C++, Go, and Python: `RiskMonitor` session operations `start_session`, `rearm`, and `apply_cash_flow` (`risk_monitor_start_session`, `risk_monitor_rearm`, and `risk_monitor_apply_cash_flow` in the C ABI) (`#281`).
- Python: `filtered_historical_returns`, `filtered_historical_var_es_with_warmup`, `historical_full_reval_var_es`, and `filtered_historical_full_reval_var_es`, with `RevalPortfolio`, `RevalPosition`, and `FullRevalTailReport`. An exception raised by a pricing callable is propagated to the caller (`#281`).
- Python: `StressMode`, `MissingStressInput`, `StressEngine.with_mode`, `mode`, `missing_inputs`, and `check_stress_budget_allowing_reduction`, `StressScenario.joint_spot_vol_grid`, and the `StressScenario` properties `underlying_shocks` and `full_repriced_values` (`#281`).
- Python: `UnderlyingGreeksLimits`, `PerUnderlyingGreeksLimits`, `PortfolioGreeks.underlying_totals`, and `PortfolioGreeks.evaluate_with_underlying_limits` (`#281`).
- Python: `largest_tradable_quantity` with `QuantityGrid`, `SizingBudget`, `SizingDecision`, `SizingBinding`, and `BudgetUsage` (`#281`).
- Margin mode per account and instrument (`#271`): `MarginMode::{Cross, Isolated, IsolatedNoWithdrawal}`, set with `AdmissionGate::set_margin_mode` and read with `margin_mode`, `margin_modes`, and `restore_margin_mode`. An isolated position has its own collateral and its own margin result, and its orders reserve from the pool what they may move to it. An account in cross mode decides as before.
- `AdmissionGate::margin_bucket`, `bucket_margin`, `account_margins`, and `isolated_reserved`: what backs an instrument, and the collateral, reserve, and margin of each bucket (`#271`).
- `AdmissionGate::check_isolated_deposit`, `check_isolated_withdrawal`, and `settle_isolated_fill`: checks of manual transfers and the transfers that a fill causes, with proportional release and no residue after a full close. The host keeps the balances (`#271`).
- `AccountExposureView::isolated_margin`, which returns an `IsolatedMargin`. By default it is an error, so a view without it cannot back an isolated instrument (`#271`).
- `RejectReason::MarginModeInUse` (C code `57`), `MarginModeUnsupported` (`58`), `IsolatedWithdrawalNotAllowed` (`59`), and `IsolatedMarginInsufficient` (`60`) (`#271`).
- C `risk_isolated_margin_t`, `risk_bucket_margin_t`, `risk_isolated_fill_t`, `risk_isolated_settlement_t`, `risk_account_margin_mode_t`, and the `risk_admission_gate_*` functions of the methods above, with their C++, Go, and Python equivalents (`#271`).
- `ScopeLimits::min_liquidation_distance_bps`: minimum distance between the mark and the liquidation price of every position that an order affects, in cross and isolated margin, whatever part of the orders is filled. The host supplies the prices through `AccountExposureView::liquidation_prices` with a `LiquidationPriceSource`, which receives a `LiquidationQuery` and answers a `LiquidationPrice`. A reduction below the limit passes if it does not make the worst case of any position shorter. Off by default, and then the source is not called (`#274`).
- `RejectReason::LiquidationTooClose` (C code `61`), `LiquidationPriceUnknown` (`62`), and `BeyondLiquidationPrice` (`63`) (`#274`).
- C `risk_liquidation_price_fn`, `risk_liquidation_query_t`, and `risk_resting_order_t`; `risk::set_liquidation_source` in C++; `LiquidationPriceFunc`, `LiquidationQuery`, and `RestingOrder` in Go; and `LiquidationPrice`, `LiquidationQuery`, the `liquidation_price` argument of `AccountSnapshot`, and more properties of `RestingOrderExposure` in Python (`#274`).
- Example `minimum_liquidation_distance`, with prices from `liquidation-rs` and maintenance tiers (`#274`).
- `adl_indicator` and `AdlMonitor`: how exposed a position is to an auto-deleveraging, as an exact fraction, with an alert per account, pool, and instrument that is raised at one threshold and armed again at a lower one. The host chooses the formula: `AdlFormula::MarkToEntry` is the index that a venue publishes and covers longs only, and `AdlFormula::ProfitToEntry` covers both sides but is not official. It only reports and never rejects an order (`#278`).
- C `risk_adl_indicator` and the `risk_adl_monitor_*` functions, with their C++, Go, and Python equivalents (`#278`).
- Expected funding of perpetual positions (`#275`): `AdmissionGate::set_funding` adds to the initial margin of the position that pays what it is expected to pay in the next payments, computed on the index price. It is charged to the isolated margin or to the pool of the position, and funding that would be received never lowers the requirement. New types `FundingRate`, `FundingConfig`, `FundingData`, and `FundingTerms`. Off by default.
- `FundingConfig::max_rate` rejects more exposure on the side that pays, and `FundingConfig::max_paid` (`FundingPaidLimit`, net or gross) leaves only reductions once a position has paid too much (`#275`).
- `AdmissionGate::update_funding`, `record_funding_payment`, `restart_funding_counters`, `reserve_funding_positions`, `clear_funding`, and `funding` / `restore_funding` to save the state in a `FundingBook`. A payment with a repeated or lower identifier is ignored, and a recorded payment leaves the reserve (`#275`).
- `IncrementalAccountCache::set_funding_terms`, `funding_terms`, and `InstrumentFunding` (`#275`).
- `RejectReason::FundingRateExceeded` (C code `64`), `FundingPaidExceeded` (`65`), `StaleFundingRate` (`66`), and `LookAheadFundingRate` (`67`). An old or future index price uses `StaleOraclePrice` and `LookAheadOraclePrice` (`#275`).
- C `risk_funding_config_t`, `risk_funding_data_t`, `risk_funding_payment_t`, `risk_funding_paid_t`, `risk_funding_terms_t`, and the `risk_admission_gate_*funding*` functions, with their C++, Go, and Python equivalents, except for saving the state (`#275`).

### Changed
- `StrictCashDefaultPolicy::AllowInReduceOnly` also applies while a reduce-only cause is active (`#277`).

### Fixed
- Python: `ZeroFeeModel.sell_fee_bound` takes `instrument_id` as a keyword, as the stub and the other fee models do. It was `_instrument_id`, which is no longer accepted. The parameters of `Hold.__exit__` and `__deepcopy__` also lose their underscore, and the stub shows that those of `Hold.__exit__` are optional. A test now compares every signature with the stub (`#288`).
- `BorrowTracker::check_short_locate` counts `resting_short_sells` also when the position stays long or flat after the sale, as documented. It approved those sales without looking at the borrow. Hosts must pass only the resting orders marked as short, not every resting sell (`#282`).
- `RevalPortfolio::scenario_loss`, `RevalPortfolio::position_losses`, and `parametric_var_es` return `NonFiniteResult` when a figure overflows. They returned `Ok` with an infinite value (`#283`).
- `ledoit_wolf_constant_correlation` and `ledoit_wolf_scaled_identity` give the same shrinkage intensity at any scale of the returns. Very large or very small returns overflowed or vanished in the fourth powers, which gave full shrinkage or an error. Results for ordinary returns keep every bit (`#284`).
- `PortfolioGreeks::evaluate_with_underlying_limits` rejects with `InvalidState` when a limit of the underlying is negative. It approved every order that reduced the Greek (`#285`).
- `PortfolioGreeks::evaluate_with_greeks` does the same for the portfolio limits and the limits of the bucket of the order, in Rust and in Python (`#285`).
- `historical_full_reval_var_es` no longer fails when the sum of the tail losses overflows but their mean does not. Other results do not change (`#286`).
- The README installs a version of the Go module that has a `risk-go/` tag; `v0.7.0` has none. `make go-version-check` compares the documented version with the remote tags as a release step (`#280`).
- The release timing guards no longer fail on unchanged code because of the CPU or of other load on the host: they compare the sample sort with itself on a plain input of the same size, measure again before they fail, and use a fixed sampling salt in the feature-counter test. The library code does not change (`#287`).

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

[Unreleased]: https://github.com/joaquinbejar/risk-rs/compare/v0.8.0...HEAD
[0.8.0]: https://github.com/joaquinbejar/risk-rs/compare/v0.7.0...v0.8.0
[0.7.0]: https://github.com/joaquinbejar/risk-rs/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/joaquinbejar/risk-rs/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/joaquinbejar/risk-rs/compare/v0.4.2...v0.5.0
[0.4.2]: https://github.com/joaquinbejar/risk-rs/compare/v0.4.1...v0.4.2
[0.4.1]: https://github.com/joaquinbejar/risk-rs/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/joaquinbejar/risk-rs/releases/tag/v0.4.0
[0.1.0]: https://github.com/joaquinbejar/risk-rs/releases/tag/v0.1.0
