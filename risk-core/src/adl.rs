//! Auto-deleveraging (ADL) exposure indicator and per-position alert.
//!
//! In an auto-deleveraging a venue closes profitable positions of other accounts, without an order
//! of their owners, when a liquidation finds no counterparty. Candidates are ranked by profit and
//! by leverage, so a host can watch how much each position stands out.
//!
//! The result is an *indicator* and not a probability: the place in the queue also depends on the
//! positions of every other account, which the host does not see. [`AdlMonitor`] only reports: it
//! never rejects or sends an order.
//!
//! # Inputs
//! - The notional is `|lots| * mark * lot_size * contract_num / contract_den`, always absolute.
//! - The entry notional is the magnitude of [`PositionEntry::basis_quanta`]. No other part of the
//!   crate fixes whether that figure includes fees, so for this module the host must supply
//!   `|lots| * entry_price * lot_size * contract_num / contract_den` **without** fees, funding, or
//!   realized profit. A fee inside the basis moves the entry price and therefore the indicator.
//!   The sign of a short basis is ignored; a negative basis of a long is an error.
//! - The account value is the equity that backs the position, with unrealized profit and loss: the
//!   figure of its pool in cross margin, or its own collateral when it is isolated. The
//!   `collateral_quanta` of [`AdmissionGate::bucket_margin`](crate::AdmissionGate::bucket_margin)
//!   is that figure for both.

use core::cmp::Ordering;

use crate::types::{AccountId, InstrumentId, PoolId, PositionEntry, RiskError, Side};

/// Formula of the indicator. The host chooses it; there is no default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AdlFormula {
    /// `(mark_price / entry_price) * (notional / account_value)`, for long positions only.
    ///
    /// This is the index that a venue
    /// [publishes](https://hyperliquid.gitbook.io/hyperliquid-docs/trading/auto-deleveraging).
    /// The page does not say how it applies to shorts, so a short gives
    /// [`AdlIndicator::NotDefined`].
    MarkToEntry,
    /// `(unrealized_profit / entry_notional) * (notional / account_value)`, for both sides.
    ///
    /// The profit takes the side into account: `notional - entry_notional` for a long and
    /// `entry_notional - notional` for a short. **This formula is not official and no venue has
    /// confirmed it.** An unofficial
    /// [analysis](https://osec.io/blog/hyperliquid-risk-engine/) describes a similar quantity. For
    /// profitable positions it is the score that the ranking of `liquidation-rs`
    /// (`AdlRankingPolicy`) uses on the venue side.
    ProfitToEntry,
}

const fn gcd(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// `a * b * c` in little-endian 64-bit limbs; it always fits.
fn wide_product(a: u128, b: u128, c: u64) -> [u64; 5] {
    let mut out = [0_u64; 5];
    for (i, x) in [a as u64, (a >> 64) as u64].into_iter().enumerate() {
        let mut carry = 0_u128;
        for (j, y) in [b as u64, (b >> 64) as u64].into_iter().enumerate() {
            let t = u128::from(x) * u128::from(y) + u128::from(out[i + j]) + carry;
            out[i + j] = t as u64;
            carry = t >> 64;
        }
        out[i + 2] = carry as u64;
    }
    let mut carry = 0_u128;
    for limb in &mut out {
        let t = u128::from(*limb) * u128::from(c) + carry;
        *limb = t as u64;
        carry = t >> 64;
    }
    out
}

/// Exact value of the indicator: the product of two fractions, each in lowest terms.
///
/// The factors are kept apart so that every comparison is exact and cannot overflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "RawIndex"))]
pub struct AdlIndex {
    price_num: u128,
    price_den: u128,
    leverage_num: u128,
    leverage_den: u128,
}

impl AdlIndex {
    /// `(numerator, denominator)` of the price factor: mark over entry price for
    /// [`AdlFormula::MarkToEntry`], profit over entry notional for [`AdlFormula::ProfitToEntry`].
    #[must_use]
    pub const fn price_factor(&self) -> (u128, u128) {
        (self.price_num, self.price_den)
    }

    /// `(numerator, denominator)` of the leverage factor: notional over account value.
    #[must_use]
    pub const fn leverage_factor(&self) -> (u128, u128) {
        (self.leverage_num, self.leverage_den)
    }

    /// The whole index as one `(numerator, denominator)` in lowest terms.
    ///
    /// # Errors
    /// Returns [`RiskError::ArithmeticOverflow`] if it does not fit in two `u128`. The index is
    /// still valid and [`Self::cmp_threshold`] still exact.
    pub fn to_fraction(self) -> Result<(u128, u128), RiskError> {
        let g1 = gcd(self.price_num, self.leverage_den);
        let g2 = gcd(self.leverage_num, self.price_den);
        (self.price_num / g1)
            .checked_mul(self.leverage_num / g2)
            .zip((self.price_den / g2).checked_mul(self.leverage_den / g1))
            .ok_or(RiskError::ArithmeticOverflow)
    }

    /// Exact comparison of the index with `threshold`.
    #[must_use]
    pub fn cmp_threshold(&self, threshold: AdlThreshold) -> Ordering {
        let index = wide_product(self.price_num, self.leverage_num, threshold.den);
        let limit = wide_product(self.price_den, self.leverage_den, threshold.num);
        index.iter().rev().cmp(limit.iter().rev())
    }
}

/// Serialized form of [`AdlIndex`], checked before use.
#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
struct RawIndex {
    price_num: u128,
    price_den: u128,
    leverage_num: u128,
    leverage_den: u128,
}

#[cfg(feature = "serde")]
impl TryFrom<RawIndex> for AdlIndex {
    type Error = RiskError;

    fn try_from(r: RawIndex) -> Result<Self, RiskError> {
        let lowest = |num, den| num != 0 && den != 0 && gcd(num, den) == 1;
        if !lowest(r.price_num, r.price_den) || !lowest(r.leverage_num, r.leverage_den) {
            return Err(RiskError::InvalidInput(
                "ADL index factors must be positive and in lowest terms",
            ));
        }
        Ok(Self {
            price_num: r.price_num,
            price_den: r.price_den,
            leverage_num: r.leverage_num,
            leverage_den: r.leverage_den,
        })
    }
}

/// Result of [`adl_indicator`]. Every case without an index is explicit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AdlIndicator {
    /// There is no position.
    Flat,
    /// The basis is zero, so there is no entry price.
    ZeroEntryPrice,
    /// The chosen formula does not cover the side of the position.
    NotDefined,
    /// The position has no profit at the mark price, so it is not a candidate.
    NotInProfit,
    /// The account value is zero or negative, so there is no leverage.
    NonPositiveAccountValue,
    /// The exact index.
    Index(AdlIndex),
}

/// Computes the ADL indicator of one position.
///
/// `account_value_quanta` is the equity that backs the position; see the
/// [module documentation](self) for what each input must contain. When several cases apply, the
/// result is the first one in the order of [`AdlIndicator`].
///
/// # Errors
/// Returns:
/// - [`RiskError::InvalidInput`] for an open position with a zero mark price or contract term, or
///   for a long with a negative basis.
/// - [`RiskError::ArithmeticOverflow`] if the notional or a factor does not fit in `u128`.
pub fn adl_indicator(
    formula: AdlFormula,
    position: &PositionEntry,
    account_value_quanta: i128,
) -> Result<AdlIndicator, RiskError> {
    if position.position_lots == 0 {
        return Ok(AdlIndicator::Flat);
    }
    let is_long = position.position_lots > 0;
    if position.mark_price_ticks == 0
        || position.lot_size == 0
        || position.contract_num == 0
        || position.contract_den == 0
    {
        return Err(RiskError::InvalidInput(
            "ADL indicator needs a positive mark price, lot size, and contract multiplier",
        ));
    }
    if is_long && position.basis_quanta < 0 {
        return Err(RiskError::InvalidInput(
            "ADL indicator needs a basis that is not negative for a long position",
        ));
    }
    let basis = position.basis_quanta.unsigned_abs();
    if basis == 0 {
        return Ok(AdlIndicator::ZeroEntryPrice);
    }
    if formula == AdlFormula::MarkToEntry && !is_long {
        return Ok(AdlIndicator::NotDefined);
    }

    let raw = u128::from(position.position_lots.unsigned_abs())
        .checked_mul(position.mark_price_ticks)
        .and_then(|v| v.checked_mul(position.lot_size))
        .and_then(|v| v.checked_mul(position.contract_num))
        .ok_or(RiskError::ArithmeticOverflow)?;
    // The notional is `num / den` cash quanta in lowest terms; `entry` has the same denominator.
    let g = gcd(raw, position.contract_den);
    let (num, den) = (raw / g, position.contract_den / g);
    let entry = basis
        .checked_mul(den)
        .ok_or(RiskError::ArithmeticOverflow)?;
    let profit = if is_long {
        num.checked_sub(entry)
    } else {
        entry.checked_sub(num)
    };
    let Some(profit) = profit.filter(|&p| p != 0) else {
        return Ok(AdlIndicator::NotInProfit);
    };
    if account_value_quanta <= 0 {
        return Ok(AdlIndicator::NonPositiveAccountValue);
    }

    let price = match formula {
        AdlFormula::MarkToEntry => num,
        AdlFormula::ProfitToEntry => profit,
    };
    let g_price = gcd(price, entry);
    let account_value = account_value_quanta.unsigned_abs();
    let g_value = gcd(num, account_value);
    Ok(AdlIndicator::Index(AdlIndex {
        price_num: price / g_price,
        price_den: entry / g_price,
        leverage_num: num / g_value,
        leverage_den: (account_value / g_value)
            .checked_mul(den)
            .ok_or(RiskError::ArithmeticOverflow)?,
    }))
}

/// Value of the index that raises or clears an alert, as an exact fraction in lowest terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "RawThreshold"))]
pub struct AdlThreshold {
    num: u64,
    den: u64,
}

impl AdlThreshold {
    /// Builds the threshold `num / den`.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] if `den == 0`.
    pub const fn new(num: u64, den: u64) -> Result<Self, RiskError> {
        if den == 0 {
            return Err(RiskError::InvalidConfig(
                "ADL threshold denominator must be positive",
            ));
        }
        let g = gcd(num as u128, den as u128) as u64;
        Ok(Self {
            num: num / g,
            den: den / g,
        })
    }

    /// Numerator in lowest terms.
    #[must_use]
    pub const fn num(self) -> u64 {
        self.num
    }

    /// Denominator in lowest terms (always positive).
    #[must_use]
    pub const fn den(self) -> u64 {
        self.den
    }
}

#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
struct RawThreshold {
    num: u64,
    den: u64,
}

#[cfg(feature = "serde")]
impl TryFrom<RawThreshold> for AdlThreshold {
    type Error = RiskError;

    fn try_from(r: RawThreshold) -> Result<Self, RiskError> {
        Self::new(r.num, r.den)
    }
}

/// Pair of thresholds with a gap between them, so that an index that moves around one value does
/// not repeat the alert.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "RawThresholds"))]
pub struct AdlThresholds {
    raise: AdlThreshold,
    clear: AdlThreshold,
}

impl AdlThresholds {
    /// The alert is raised when `index >= raise` and re-armed when `index <= clear`.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] unless `clear < raise`.
    pub const fn new(raise: AdlThreshold, clear: AdlThreshold) -> Result<Self, RiskError> {
        if (clear.num as u128) * (raise.den as u128) >= (raise.num as u128) * (clear.den as u128) {
            return Err(RiskError::InvalidConfig(
                "ADL clear threshold must be below the raise threshold",
            ));
        }
        Ok(Self { raise, clear })
    }

    /// Lowest index that raises the alert.
    #[must_use]
    pub const fn raise(self) -> AdlThreshold {
        self.raise
    }

    /// Highest index that re-arms the alert.
    #[must_use]
    pub const fn clear(self) -> AdlThreshold {
        self.clear
    }
}

#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
struct RawThresholds {
    raise: AdlThreshold,
    clear: AdlThreshold,
}

#[cfg(feature = "serde")]
impl TryFrom<RawThresholds> for AdlThresholds {
    type Error = RiskError;

    fn try_from(r: RawThresholds) -> Result<Self, RiskError> {
        Self::new(r.raise, r.clear)
    }
}

/// Parameters of an [`AdlMonitor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AdlMonitorConfig {
    /// Formula of the indicator.
    pub formula: AdlFormula,
    /// Thresholds of every position without its own; see [`AdlMonitor::observe_with`].
    pub thresholds: AdlThresholds,
}

/// One position next to the equity that backs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AdlExposure {
    /// Account of the position.
    pub account: AccountId,
    /// Collateral pool of the instrument ([`PoolId::DEFAULT`] without pools).
    pub pool: PoolId,
    /// The position, with zero lots once it is closed.
    pub position: PositionEntry,
    /// Equity of the pool in cross margin, or of the position when it is isolated.
    pub account_value_quanta: i128,
}

/// Position whose alert is raised: the state that [`AdlMonitor`] keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AdlRaisedPosition {
    /// Account of the position.
    pub account: AccountId,
    /// Collateral pool of the instrument.
    pub pool: PoolId,
    /// Instrument of the position.
    pub instrument: InstrumentId,
    /// Side of the position: [`Side::Buy`] for a long and [`Side::Sell`] for a short.
    pub side: Side,
}

type Key = (AccountId, PoolId, InstrumentId);

impl AdlRaisedPosition {
    const fn key(&self) -> Key {
        (self.account, self.pool, self.instrument)
    }
}

/// Alert of one position. It asks for nothing: the host decides what to do.
///
/// [`RiskAction::EmitAlert`](crate::RiskAction) carries one scope and cannot name an account and
/// an instrument together, so this alert has its own type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AdlAlert {
    /// The affected position.
    pub position: AdlRaisedPosition,
    /// Index that raised the alert.
    pub index: AdlIndex,
}

/// Result of one observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AdlUpdate {
    /// Indicator of the position, equal to the result of [`adl_indicator`].
    pub indicator: AdlIndicator,
    /// Whether the alert of the position is raised after the observation.
    pub raised: bool,
    /// The alert, only in the observation that raises it.
    pub alert: Option<AdlAlert>,
}

/// Alert state per `(account, pool, instrument)`.
///
/// | Observation | Effect on the alert |
/// |---|---|
/// | index at or above `raise` | Raised; reported once. |
/// | index between both thresholds | Unchanged. |
/// | index at or below `clear`, or [`AdlIndicator::NotInProfit`] | Re-armed without a report. |
/// | [`AdlIndicator::Flat`], or the other side | State of the old position discarded first. |
/// | any other result without an index | Unchanged: the exposure is unknown. |
///
/// Report each close with a zero position or with [`Self::reset`]: a position that closes and
/// opens again on the same side between two observations looks like the same one.
///
/// Only raised alerts use memory. It is reserved on creation, so no observation allocates.
#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "AdlMonitorState"))]
pub struct AdlMonitor {
    config: AdlMonitorConfig,
    max_raised: u32,
    /// Sorted by key, at most `max_raised` entries.
    raised: Vec<AdlRaisedPosition>,
}

impl Clone for AdlMonitor {
    fn clone(&self) -> Self {
        // A derived clone would drop the spare capacity and allocate in a later observation.
        let mut raised = Vec::with_capacity(self.raised.capacity());
        raised.extend_from_slice(&self.raised);
        Self {
            config: self.config,
            max_raised: self.max_raised,
            raised,
        }
    }
}

impl AdlMonitor {
    /// Creates a monitor that can hold `max_raised` raised alerts at the same time.
    ///
    /// The number of open positions is always enough.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] if `max_raised == 0` or its memory is not available.
    pub fn new(config: AdlMonitorConfig, max_raised: u32) -> Result<Self, RiskError> {
        if max_raised == 0 {
            return Err(RiskError::InvalidConfig(
                "ADL monitor must hold at least one raised alert",
            ));
        }
        let mut raised = Vec::new();
        usize::try_from(max_raised)
            .ok()
            .and_then(|n| raised.try_reserve_exact(n).ok())
            .ok_or(RiskError::InvalidConfig(
                "ADL monitor memory is not available",
            ))?;
        Ok(Self {
            config,
            max_raised,
            raised,
        })
    }

    /// Parameters of the monitor.
    #[must_use]
    pub const fn config(&self) -> &AdlMonitorConfig {
        &self.config
    }

    /// Largest number of alerts that can be raised at the same time.
    #[must_use]
    pub const fn max_raised(&self) -> u32 {
        self.max_raised
    }

    /// Raised alerts in order of account, pool, and instrument.
    ///
    /// Save them with the configuration and pass each one to [`Self::restore`] to rebuild the
    /// monitor.
    #[must_use]
    pub fn raised(&self) -> &[AdlRaisedPosition] {
        &self.raised
    }

    /// Whether the alert of a position is raised.
    #[must_use]
    pub fn is_raised(&self, account: AccountId, pool: PoolId, instrument: InstrumentId) -> bool {
        self.find(&(account, pool, instrument)).is_ok()
    }

    /// Evaluates a position with the thresholds of the configuration and updates its alert.
    ///
    /// # Errors
    /// Returns the errors of [`adl_indicator`], or [`RiskError::InvalidInput`] when an alert must
    /// be raised and `max_raised` are raised already. Nothing changes on error.
    pub fn observe(&mut self, exposure: &AdlExposure) -> Result<AdlUpdate, RiskError> {
        self.observe_with(exposure, self.config.thresholds)
    }

    /// Like [`Self::observe`], with thresholds of its own for this position.
    ///
    /// The monitor does not store them: pass them in each observation of the position.
    ///
    /// # Errors
    /// The same as [`Self::observe`].
    pub fn observe_with(
        &mut self,
        exposure: &AdlExposure,
        thresholds: AdlThresholds,
    ) -> Result<AdlUpdate, RiskError> {
        let indicator = adl_indicator(
            self.config.formula,
            &exposure.position,
            exposure.account_value_quanta,
        )?;
        let position = AdlRaisedPosition {
            account: exposure.account,
            pool: exposure.pool,
            instrument: exposure.position.instrument_id,
            side: if exposure.position.position_lots < 0 {
                Side::Sell
            } else {
                Side::Buy
            },
        };
        let slot = self.find(&position.key());
        let was_raised = slot.is_ok_and(|i| self.raised[i].side == position.side);
        let (raised, index) = match indicator {
            AdlIndicator::Index(index) => {
                let raised = if was_raised {
                    index.cmp_threshold(thresholds.clear) == Ordering::Greater
                } else {
                    index.cmp_threshold(thresholds.raise) != Ordering::Less
                };
                (raised, Some(index))
            }
            AdlIndicator::Flat | AdlIndicator::NotInProfit => (false, None),
            AdlIndicator::ZeroEntryPrice
            | AdlIndicator::NotDefined
            | AdlIndicator::NonPositiveAccountValue => (was_raised, None),
        };
        match (slot, raised) {
            (Ok(i), true) => self.raised[i] = position,
            (Ok(i), false) => {
                self.raised.remove(i);
            }
            (Err(i), true) => self.insert(i, position)?,
            (Err(_), false) => {}
        }
        Ok(AdlUpdate {
            indicator,
            raised,
            alert: index
                .filter(|_| raised && !was_raised)
                .map(|index| AdlAlert { position, index }),
        })
    }

    /// Discards the state of a position, for example when it closes. Returns whether its alert
    /// was raised.
    pub fn reset(&mut self, account: AccountId, pool: PoolId, instrument: InstrumentId) -> bool {
        let slot = self.find(&(account, pool, instrument));
        slot.is_ok_and(|i| {
            self.raised.remove(i);
            true
        })
    }

    /// Marks an alert as raised without reporting it. Use it only to restore saved state.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] if `max_raised` alerts are raised already. Nothing
    /// changes on error.
    pub fn restore(&mut self, position: AdlRaisedPosition) -> Result<(), RiskError> {
        match self.find(&position.key()) {
            Ok(i) => self.raised[i] = position,
            Err(i) => self.insert(i, position)?,
        }
        Ok(())
    }

    fn find(&self, key: &Key) -> Result<usize, usize> {
        self.raised.binary_search_by(|entry| entry.key().cmp(key))
    }

    fn insert(&mut self, at: usize, position: AdlRaisedPosition) -> Result<(), RiskError> {
        if self.raised.len() as u64 >= u64::from(self.max_raised) {
            return Err(RiskError::InvalidInput(
                "ADL monitor already holds max_raised alerts",
            ));
        }
        self.raised.insert(at, position);
        Ok(())
    }
}

/// Serialized form of [`AdlMonitor`], checked before it becomes a live monitor.
#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
struct AdlMonitorState {
    config: AdlMonitorConfig,
    max_raised: u32,
    raised: Vec<AdlRaisedPosition>,
}

#[cfg(feature = "serde")]
impl TryFrom<AdlMonitorState> for AdlMonitor {
    type Error = RiskError;

    fn try_from(s: AdlMonitorState) -> Result<Self, RiskError> {
        if !s.raised.is_sorted_by(|a, b| a.key() < b.key()) {
            return Err(RiskError::InvalidInput(
                "ADL monitor alerts must be sorted and unique",
            ));
        }
        let mut monitor = Self::new(s.config, s.max_raised)?;
        for position in s.raised {
            monitor.restore(position)?;
        }
        Ok(monitor)
    }
}
