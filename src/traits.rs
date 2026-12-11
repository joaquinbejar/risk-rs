//! Read-only host interfaces, margin oracle trait, and relative-to-limit `FeeModel`
//! contracts.

use crate::types::{
    AccountId, FeeTreatment, FillSubsetSemantics, InstrumentId, InstrumentKind, NewOrderInput,
    PositionEntry, ReferenceQuote, RiskError, ScopeKey, SellFeeBound, Side,
};

/// Read-only host balance and position interface (ADR 0002, ADR 0003).
///
/// `risk-rs` never duplicates authoritative balances or fills into a shadow ledger.
pub trait AccountExposureView {
    /// Available quote cash in cash quanta (signed; negative indicates debt).
    fn cash_quanta(&self, account: AccountId) -> Result<i128, RiskError>;

    /// Total equity/collateral valuation in cash quanta.
    fn collateral_quanta(&self, account: AccountId) -> Result<i128, RiskError>;

    /// Base asset balance in base quanta (spot inventory).
    fn base_quanta(&self, account: AccountId, asset: u64) -> Result<i128, RiskError>;

    /// Signed position in lots for `(account, instrument)`.
    fn position_lots(&self, account: AccountId, instrument: InstrumentId)
    -> Result<i64, RiskError>;

    /// Signed cost basis in cash quanta for `(account, instrument)`.
    fn basis_quanta(&self, account: AccountId, instrument: InstrumentId)
    -> Result<i128, RiskError>;

    /// Active open positions and derivative terms for `account`.
    fn open_positions(&self, account: AccountId) -> Result<&[PositionEntry], RiskError>;
}

/// Read-only host view for strategy-, underlying-, account-, and firm-level positions
/// and notionals (ADR 0004 §1).
pub trait ScopeExposureView {
    /// Signed position in lots attributed to `(scope, instrument)`.
    fn scope_position_lots(
        &self,
        scope: ScopeKey,
        instrument: InstrumentId,
    ) -> Result<i64, RiskError>;

    /// Gross notional across all positions in `scope` (quote quanta).
    fn scope_gross_notional(&self, scope: ScopeKey) -> Result<i128, RiskError>;

    /// Signed net notional across all positions in `scope` (quote quanta).
    fn scope_net_notional(&self, scope: ScopeKey) -> Result<i128, RiskError>;

    /// Total equity in `scope` for leverage checks (returns `None` if leverage cap is unused).
    fn scope_equity_quanta(&self, scope: ScopeKey) -> Result<Option<i128>, RiskError>;
}

/// Freshness-aware market reference price source.
pub trait PriceSource {
    /// Returns the latest quote for `instrument`, or `None` if unavailable.
    fn quote(&self, instrument: InstrumentId) -> Option<ReferenceQuote>;
}

/// Resting order description passed into [`MarginOracle::evaluate_margin`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RestingOrderExposure {
    /// Target instrument identifier.
    pub instrument_id: InstrumentId,
    /// Instrument kind.
    pub kind: InstrumentKind,
    /// Order side.
    pub side: Side,
    /// Remaining open lots (`> 0`).
    pub qty_lots: u64,
    /// Limit price in ticks.
    pub limit_price_ticks: u128,
    /// Mark price at query epoch in ticks.
    pub mark_price_ticks: u128,
    /// Underlying index price at query epoch in ticks.
    pub index_price_ticks: u128,
    /// Lot size (`>= 1`).
    pub lot_size: u128,
    /// Contract numerator (`>= 1`).
    pub contract_num: u128,
    /// Contract denominator (`>= 1`).
    pub contract_den: u128,
    /// Tick size (`>= 1`).
    pub tick_size: u128,
    /// Precomputed worst-case execution loss + fee in cash quanta (matching `FeeTreatment`).
    pub frag_loss_quanta: i128,
    /// Precomputed raw mark loss `max(0, d_o)` or signed `d_o` without resting fees (for `Adr0014`).
    pub raw_loss_quanta: i128,
    /// Cash reservation excluded from additive `dv_i` (to avoid double counting with `RES`).
    pub res_excluded: bool,
    /// Cash reservation amount in quanta (principal + fee for Spot buys).
    pub res_quanta: i128,
}

/// Query payload passed to [`MarginOracle::evaluate_margin`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MarginQuery<'a> {
    /// Target account.
    pub account: AccountId,
    /// Current account collateral in cash quanta.
    pub collateral_quanta: i128,
    /// Active fee treatment mode.
    pub fee_treatment: FeeTreatment,
    /// Account's open positions.
    pub positions: &'a [PositionEntry],
    /// Resting orders committed on the account (including candidate order when evaluating).
    pub resting_orders: &'a [RestingOrderExposure],
    /// Optional candidate order under risk-reducing evaluation.
    pub candidate: Option<&'a NewOrderInput>,
}

/// Full-path margin requirement returned by [`MarginOracle::evaluate_margin`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MarginResult {
    /// Portfolio initial margin requirement across positions only (`B(P)` or `sum im(Q_i)`).
    pub initial_margin_positions_only: i128,
    /// Portfolio maintenance margin requirement.
    pub maintenance_margin: i128,
    /// Total margin + adverse order loss requirement under the oracle's `FillSubsetSemantics`.
    pub required_with_orders: i128,
}

/// Authoritative margin rule abstraction against which incremental caches are differentially
/// tested and to which out-of-domain queries fall back (ADR 0002, ADR 0003).
pub trait MarginOracle {
    /// Fill-subset semantics implemented by this oracle (must match `IncrementalAccountCache`).
    fn fill_subset_semantics(&self) -> FillSubsetSemantics;

    /// Evaluates full-precision margin requirements for `query`.
    ///
    /// # Errors
    /// Returns [`RiskError`] on invalid inputs, arithmetic overflow, or unsupported instruments.
    fn evaluate_margin(&self, query: &MarginQuery<'_>) -> Result<MarginResult, RiskError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum FeeScheduleKey {
    Zero,
    Proportional(ProportionalFeeModel),
    UnderlyingCapped(UnderlyingCappedFeeModel),
    Custom { namespace: u128, revision: u64 },
}

/// Opaque identity for a [`FeeModel`] schedule and all of its output-affecting parameters.
///
/// Returned by [`FeeModel::schedule_identity`] to opt a fee schedule into
/// [`IncrementalAccountCache`](crate::IncrementalAccountCache) differing-mark overlay memoization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FeeScheduleIdentity(FeeScheduleKey);

impl FeeScheduleIdentity {
    /// Constructs a custom fee schedule identity from a unique `namespace` and `revision`.
    ///
    /// - `namespace` identifies the schedule family or instance (use a domain-separated 128-bit
    ///   identifier unique to the `FeeModel` implementation or schedule instance so independent
    ///   schedules never collide).
    /// - `revision` MUST change whenever any output-affecting fee parameter changes (including
    ///   changes via interior mutability on the same instance).
    /// - Equal [`FeeScheduleIdentity`] values MUST guarantee identical outputs across all
    ///   [`FeeModel`] methods for all inputs. If this cannot be guaranteed, leave
    ///   [`FeeModel::schedule_identity`] returning `None`.
    #[must_use]
    #[inline]
    pub const fn custom(namespace: u128, revision: u64) -> Self {
        Self(FeeScheduleKey::Custom {
            namespace,
            revision,
        })
    }

    #[must_use]
    #[inline]
    pub(crate) const fn zero() -> Self {
        Self(FeeScheduleKey::Zero)
    }

    #[must_use]
    #[inline]
    pub(crate) const fn proportional(model: ProportionalFeeModel) -> Self {
        Self(FeeScheduleKey::Proportional(model))
    }

    #[must_use]
    #[inline]
    pub(crate) const fn underlying_capped(model: UnderlyingCappedFeeModel) -> Self {
        Self(FeeScheduleKey::UnderlyingCapped(model))
    }
}

/// Relative-to-limit host fee contract with explicit sell-side price monotonicity regime
/// (ADR 0003 §2, Review Rounds 4–5).
///
/// Custom `FeeModel` implementations used with
/// [`FeeTreatment::RestingFeesIncluded`] on
/// differing-mark overlays in [`IncrementalAccountCache`](crate::IncrementalAccountCache) should
/// implement [`Self::schedule_identity`] via [`FeeScheduleIdentity::custom`] (updating the
/// revision whenever any output-affecting parameter changes) to enable `O(1)` per-line overlay
/// memoization; leaving [`Self::schedule_identity`] as `None` falls back to `O(R_line)`
/// conservative recomputation on every differing-mark evaluation with resting orders (and
/// increments
/// [`CacheStats::overlay_unmemoizable_misses`](crate::CacheStats::overlay_unmemoizable_misses)).
/// Under [`FeeTreatment::Adr0014`], resting-order risk terms do not
/// depend on `FeeModel`, so overlays memoize in `O(1)` regardless of [`Self::schedule_identity`].
pub trait FeeModel {
    /// Whole-order worst-case fee `max(maker, taker)` at `price_ticks` and `index_ticks`
    /// (used verbatim on LHS under `FeeTreatment::Adr0014`).
    fn max_fee_order(
        &self,
        instrument: InstrumentId,
        side: Side,
        price_ticks: u128,
        qty_lots: u64,
        index_ticks: u128,
    ) -> Result<i128, RiskError>;

    /// Index-independent fragmentation-safe 1-lot fee upper bound (including any flat per-fill
    /// surcharge `f_flat` and worst-case premium caps), satisfying I4 across arbitrary partial
    /// fills and index movements under `FeeTreatment::RestingFeesIncluded`.
    fn max_fee_per_lot_index_independent(
        &self,
        instrument: InstrumentId,
        side: Side,
        price_ticks: u128,
    ) -> Result<i128, RiskError>;

    /// Epoch-scoped 1-lot ceiling fee bound at `index_ticks` for `FeeTreatment::Adr0014` `RES`.
    fn max_fee_per_lot_at_index(
        &self,
        instrument: InstrumentId,
        side: Side,
        price_ticks: u128,
        index_ticks: u128,
    ) -> Result<i128, RiskError>;

    /// Declares how a sell fill's fee behaves when executing at `p' >= limit_ticks`.
    fn sell_fee_bound(&self, instrument: InstrumentId) -> SellFeeBound;

    /// Host-certified worst combined `(execution loss vs mark + fee)` per lot when
    /// `sell_fee_bound == SellFeeBound::RequiresCertifiedIntervalBound`.
    fn certified_max_loss_plus_fee_per_lot(
        &self,
        instrument: InstrumentId,
        side: Side,
        limit_ticks: u128,
        mark_ticks: u128,
        index_ticks: u128,
    ) -> Result<Option<i128>, RiskError>;

    /// Optional sound identity for this fee schedule and all output-affecting parameters.
    ///
    /// Custom `FeeModel`s used with
    /// [`FeeTreatment::RestingFeesIncluded`] on
    /// differing-mark overlays should implement this method using
    /// `FeeScheduleIdentity::custom(namespace, revision)` so
    /// [`IncrementalAccountCache`](crate::IncrementalAccountCache) can memoize the per-line
    /// overlay in `O(1)` across repeat evaluations; otherwise every differing-mark evaluation on
    /// an instrument with resting orders pays `O(R_line)` to re-scan that line's resting orders
    /// and increments
    /// [`CacheStats::overlay_unmemoizable_misses`](crate::CacheStats::overlay_unmemoizable_misses).
    /// Under [`FeeTreatment::Adr0014`], resting-order risk terms do
    /// not depend on `FeeModel`, so differing-mark overlays memoize in `O(1)` even when this
    /// returns `None`.
    ///
    /// Implementations returning `Some(id)` MUST guarantee that equal [`FeeScheduleIdentity`]
    /// values produce identical outputs across all [`FeeModel`] methods for all inputs, and MUST
    /// update the identity whenever any output-affecting parameter changes.
    ///
    /// Returning `None` (the default) disables cross-call fee-dependent overlay memoization so
    /// differing-mark overlays with resting orders under `RestingFeesIncluded` recompute
    /// conservatively in `O(R_line)` on every call.
    #[inline]
    fn schedule_identity(&self) -> Option<FeeScheduleIdentity> {
        None
    }
}

/// Zero-fee host schedule (`0` across all methods; `SellFeeBound::NonIncreasing`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct ZeroFeeModel;

impl FeeModel for ZeroFeeModel {
    fn max_fee_order(
        &self,
        _instrument: InstrumentId,
        _side: Side,
        _price_ticks: u128,
        _qty_lots: u64,
        _index_ticks: u128,
    ) -> Result<i128, RiskError> {
        Ok(0)
    }

    fn max_fee_per_lot_index_independent(
        &self,
        _instrument: InstrumentId,
        _side: Side,
        _price_ticks: u128,
    ) -> Result<i128, RiskError> {
        Ok(0)
    }

    fn max_fee_per_lot_at_index(
        &self,
        _instrument: InstrumentId,
        _side: Side,
        _price_ticks: u128,
        _index_ticks: u128,
    ) -> Result<i128, RiskError> {
        Ok(0)
    }

    fn sell_fee_bound(&self, _instrument: InstrumentId) -> SellFeeBound {
        SellFeeBound::NonIncreasing
    }

    fn certified_max_loss_plus_fee_per_lot(
        &self,
        _instrument: InstrumentId,
        _side: Side,
        _limit_ticks: u128,
        _mark_ticks: u128,
        _index_ticks: u128,
    ) -> Result<Option<i128>, RiskError> {
        Ok(None)
    }

    #[inline]
    fn schedule_identity(&self) -> Option<FeeScheduleIdentity> {
        Some(FeeScheduleIdentity::zero())
    }
}

/// Helpers for checked integer fee division (`ceil` vs `truncate`).
#[inline]
pub(crate) fn ceil_div_u128(num: u128, den: u128) -> Result<u128, RiskError> {
    if den == 0 {
        return Err(RiskError::InvalidInput("denominator must be positive"));
    }
    let q = num / den;
    let r = num % den;
    if r == 0 {
        Ok(q)
    } else {
        q.checked_add(1).ok_or(RiskError::ArithmeticOverflow)
    }
}

/// Quantizes `raw_num / raw_den` to multiples of `cash_quantum`, rounding up or toward zero.
#[inline]
pub(crate) fn quantize_fee_quanta(
    raw_num: u128,
    raw_den: u128,
    cash_quantum: u128,
    ceil: bool,
) -> Result<i128, RiskError> {
    if raw_den == 0 || cash_quantum == 0 {
        return Err(RiskError::InvalidInput(
            "fee denominator and cash_quantum must be positive",
        ));
    }
    let den = raw_den
        .checked_mul(cash_quantum)
        .ok_or(RiskError::ArithmeticOverflow)?;
    let units = if ceil {
        ceil_div_u128(raw_num, den)?
    } else {
        raw_num / den
    };
    let quanta = units
        .checked_mul(cash_quantum)
        .ok_or(RiskError::ArithmeticOverflow)?;
    i128::try_from(quanta).map_err(|_| RiskError::ArithmeticOverflow)
}

/// Linear notional/premium fee schedule (`rate_bps <= 10_000`) plus optional flat per-fill
/// fee `flat_per_fill_quanta`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ProportionalFeeModel {
    /// Worst-case `max(maker_bps, taker_bps)` in basis points (`<= 10_000`).
    pub max_rate_bps: u32,
    /// Fixed per-fill surcharge in cash quanta (`>= 0`).
    pub flat_per_fill_quanta: u128,
    /// Lot size multiplier (`>= 1`).
    pub lot_size: u128,
    /// Contract numerator (`>= 1`).
    pub contract_num: u128,
    /// Contract denominator (`>= 1`).
    pub contract_den: u128,
    /// Cash quantum grid unit (`>= 1`).
    pub cash_quantum: u128,
    /// Whether `max_fee_order` truncates toward zero (Xynthex `round_fee` parity) instead of ceiling.
    pub truncate_whole_order: bool,
}

impl ProportionalFeeModel {
    fn validate(&self) -> Result<(), RiskError> {
        if self.max_rate_bps > 10_000
            || self.lot_size == 0
            || self.contract_num == 0
            || self.contract_den == 0
            || self.cash_quantum == 0
        {
            return Err(RiskError::InvalidConfig(
                "invalid proportional fee schedule parameters",
            ));
        }
        Ok(())
    }

    fn compute_fee(&self, price_ticks: u128, qty_lots: u64, ceil: bool) -> Result<i128, RiskError> {
        self.validate()?;
        let notional_num = u128::from(qty_lots)
            .checked_mul(price_ticks)
            .and_then(|v| v.checked_mul(self.lot_size))
            .and_then(|v| v.checked_mul(self.contract_num))
            .ok_or(RiskError::ArithmeticOverflow)?;
        let fee_num = notional_num
            .checked_mul(u128::from(self.max_rate_bps))
            .ok_or(RiskError::ArithmeticOverflow)?;
        let fee_den = self
            .contract_den
            .checked_mul(10_000)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let var_quanta = quantize_fee_quanta(fee_num, fee_den, self.cash_quantum, ceil)?;
        let flat =
            i128::try_from(self.flat_per_fill_quanta).map_err(|_| RiskError::ArithmeticOverflow)?;
        var_quanta
            .checked_add(flat)
            .ok_or(RiskError::ArithmeticOverflow)
    }
}

impl FeeModel for ProportionalFeeModel {
    fn max_fee_order(
        &self,
        _instrument: InstrumentId,
        _side: Side,
        price_ticks: u128,
        qty_lots: u64,
        _index_ticks: u128,
    ) -> Result<i128, RiskError> {
        self.compute_fee(price_ticks, qty_lots, !self.truncate_whole_order)
    }

    fn max_fee_per_lot_index_independent(
        &self,
        _instrument: InstrumentId,
        _side: Side,
        price_ticks: u128,
    ) -> Result<i128, RiskError> {
        self.compute_fee(price_ticks, 1, true)
    }

    fn max_fee_per_lot_at_index(
        &self,
        _instrument: InstrumentId,
        _side: Side,
        price_ticks: u128,
        _index_ticks: u128,
    ) -> Result<i128, RiskError> {
        self.compute_fee(price_ticks, 1, true)
    }

    fn sell_fee_bound(&self, _instrument: InstrumentId) -> SellFeeBound {
        SellFeeBound::BoundedByNotionalDelta
    }

    fn certified_max_loss_plus_fee_per_lot(
        &self,
        _instrument: InstrumentId,
        _side: Side,
        _limit_ticks: u128,
        _mark_ticks: u128,
        _index_ticks: u128,
    ) -> Result<Option<i128>, RiskError> {
        Ok(None)
    }

    #[inline]
    fn schedule_identity(&self) -> Option<FeeScheduleIdentity> {
        Some(FeeScheduleIdentity::proportional(*self))
    }
}

/// Option underlying-notional fee capped at a fraction of option premium (Xynthex
/// `UnderlyingCapped` scheme): `min(rate_bps * index, cap_bps * premium) * qty * l * M + f_flat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct UnderlyingCappedFeeModel {
    /// Rate on underlying index in basis points (`<= 10_000`).
    pub rate_bps: u32,
    /// Cap fraction of option premium in basis points (`<= 10_000`, e.g., `1_250` for 12.5%).
    pub cap_bps: u32,
    /// Flat per-fill surcharge in cash quanta.
    pub flat_per_fill_quanta: u128,
    /// Lot size (`>= 1`).
    pub lot_size: u128,
    /// Contract numerator (`>= 1`).
    pub contract_num: u128,
    /// Contract denominator (`>= 1`).
    pub contract_den: u128,
    /// Cash quantum grid unit (`>= 1`).
    pub cash_quantum: u128,
    /// Whether `max_fee_order` truncates toward zero.
    pub truncate_whole_order: bool,
}

impl UnderlyingCappedFeeModel {
    fn compute_fee(
        &self,
        price_ticks: u128,
        qty_lots: u64,
        index_ticks: Option<u128>,
        ceil: bool,
    ) -> Result<i128, RiskError> {
        if self.rate_bps > 10_000
            || self.cap_bps > 10_000
            || self.lot_size == 0
            || self.contract_num == 0
            || self.contract_den == 0
            || self.cash_quantum == 0
        {
            return Err(RiskError::InvalidConfig(
                "invalid UnderlyingCapped fee parameters",
            ));
        }
        let scale = u128::from(qty_lots)
            .checked_mul(self.lot_size)
            .and_then(|v| v.checked_mul(self.contract_num))
            .ok_or(RiskError::ArithmeticOverflow)?;
        let cap_num = price_ticks
            .checked_mul(u128::from(self.cap_bps))
            .and_then(|v| v.checked_mul(scale))
            .ok_or(RiskError::ArithmeticOverflow)?;
        let raw_num = match index_ticks {
            Some(idx) => {
                let idx_num = idx
                    .checked_mul(u128::from(self.rate_bps))
                    .and_then(|v| v.checked_mul(scale))
                    .ok_or(RiskError::ArithmeticOverflow)?;
                idx_num.min(cap_num)
            }
            None => cap_num,
        };
        let fee_den = self
            .contract_den
            .checked_mul(10_000)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let var_quanta = quantize_fee_quanta(raw_num, fee_den, self.cash_quantum, ceil)?;
        let flat =
            i128::try_from(self.flat_per_fill_quanta).map_err(|_| RiskError::ArithmeticOverflow)?;
        var_quanta
            .checked_add(flat)
            .ok_or(RiskError::ArithmeticOverflow)
    }
}

impl FeeModel for UnderlyingCappedFeeModel {
    fn max_fee_order(
        &self,
        _instrument: InstrumentId,
        _side: Side,
        price_ticks: u128,
        qty_lots: u64,
        index_ticks: u128,
    ) -> Result<i128, RiskError> {
        self.compute_fee(
            price_ticks,
            qty_lots,
            Some(index_ticks),
            !self.truncate_whole_order,
        )
    }

    fn max_fee_per_lot_index_independent(
        &self,
        _instrument: InstrumentId,
        _side: Side,
        price_ticks: u128,
    ) -> Result<i128, RiskError> {
        self.compute_fee(price_ticks, 1, None, true)
    }

    fn max_fee_per_lot_at_index(
        &self,
        _instrument: InstrumentId,
        _side: Side,
        price_ticks: u128,
        index_ticks: u128,
    ) -> Result<i128, RiskError> {
        self.compute_fee(price_ticks, 1, Some(index_ticks), true)
    }

    fn sell_fee_bound(&self, _instrument: InstrumentId) -> SellFeeBound {
        SellFeeBound::BoundedByNotionalDelta
    }

    fn certified_max_loss_plus_fee_per_lot(
        &self,
        _instrument: InstrumentId,
        _side: Side,
        _limit_ticks: u128,
        _mark_ticks: u128,
        _index_ticks: u128,
    ) -> Result<Option<i128>, RiskError> {
        Ok(None)
    }

    #[inline]
    fn schedule_identity(&self) -> Option<FeeScheduleIdentity> {
        Some(FeeScheduleIdentity::underlying_capped(*self))
    }
}
