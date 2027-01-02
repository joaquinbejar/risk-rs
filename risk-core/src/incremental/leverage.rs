//! Leverage chosen per `(account, instrument)` and its effect on initial margin.

use super::cache::IncrementalAccountCache;
use super::rate::Leverage;
use super::tiers::{LinearTierTable, U256};
use crate::traits::quantize_fee_quanta;
use crate::types::{InstrumentId, RiskError};

/// Leverage that an account chose for one instrument.
///
/// It sets the initial margin of positions, resting orders and the candidate to
/// `notional / leverage`. Maintenance margin stays on the tier table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct InstrumentLeverage {
    /// Instrument the choice applies to.
    pub instrument_id: InstrumentId,
    /// Chosen leverage.
    pub leverage: Leverage,
}

impl InstrumentLeverage {
    /// Finds the leverage of `instrument` in a slice sorted by `instrument_id`.
    ///
    /// `None` means that the tier table sets the initial margin.
    #[inline]
    #[must_use]
    pub fn find(sorted: &[Self], instrument: InstrumentId) -> Option<Leverage> {
        if sorted.is_empty() {
            return None;
        }
        sorted
            .binary_search_by_key(&instrument, |entry| entry.instrument_id)
            .ok()
            .map(|idx| sorted[idx].leverage)
    }

    /// Sets or clears one entry and keeps `entries` sorted.
    pub(crate) fn store(
        entries: &mut Vec<Self>,
        instrument: InstrumentId,
        leverage: Option<Leverage>,
    ) {
        match (
            entries.binary_search_by_key(&instrument, |entry| entry.instrument_id),
            leverage,
        ) {
            (Ok(idx), Some(leverage)) => entries[idx].leverage = leverage,
            (Ok(idx), None) => {
                entries.remove(idx);
            }
            (Err(idx), Some(leverage)) => entries.insert(
                idx,
                Self {
                    instrument_id: instrument,
                    leverage,
                },
            ),
            (Err(_), None) => {}
        }
    }
}

impl LinearTierTable {
    /// Initial margin of `lots` under an optional chosen leverage, rounded up once to
    /// `cash_quantum`.
    ///
    /// With a leverage the margin is the whole notional divided by it, without the progressive
    /// tiers. With `None` the result is the one of [`Self::im_for_lots`].
    ///
    /// The maximum leverage of the tier is **not** checked here: see
    /// [`Self::max_leverage_for_lots`].
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] on zero multipliers or
    /// [`RiskError::ArithmeticOverflow`] if the notional or the margin does not fit.
    #[inline]
    pub fn im_for_lots_at(
        &self,
        leverage: Option<Leverage>,
        lots: i128,
        mark_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
    ) -> Result<i128, RiskError> {
        match leverage {
            None => self.im_for_lots(lots, mark_ticks, lot_size, contract_num, contract_den),
            Some(leverage) => self.im_at_leverage(
                leverage,
                raw_notional(lots, mark_ticks, lot_size, contract_num, contract_den)?,
                contract_den,
            ),
        }
    }

    /// `(initial_margin, maintenance_margin)` of `lots` under an optional chosen leverage.
    ///
    /// The maintenance margin always comes from the tier table.
    ///
    /// # Errors
    /// Same conditions as [`Self::im_for_lots_at`].
    #[inline]
    pub fn margin_for_lots_at(
        &self,
        leverage: Option<Leverage>,
        lots: i128,
        mark_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
    ) -> Result<(i128, i128), RiskError> {
        let tiered =
            self.margin_for_lots(lots, mark_ticks, lot_size, contract_num, contract_den)?;
        if leverage.is_none() {
            return Ok(tiered);
        }
        let im = self.im_for_lots_at(
            leverage,
            lots,
            mark_ticks,
            lot_size,
            contract_num,
            contract_den,
        )?;
        Ok((im, tiered.1))
    }

    /// Maximum leverage that the tier of this notional allows: the inverse of its initial rate.
    ///
    /// A notional equal to a tier floor still belongs to the tier below.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] on zero multipliers or
    /// [`RiskError::ArithmeticOverflow`] if the notional does not fit.
    pub fn max_leverage_for_lots(
        &self,
        lots: i128,
        mark_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
    ) -> Result<Leverage, RiskError> {
        let raw = raw_notional(lots, mark_ticks, lot_size, contract_num, contract_den)?;
        let tiers = self.rational_tiers();
        let above = tiers.partition_point(|tier| {
            tier.floor_notional
                .checked_mul(contract_den)
                .is_some_and(|floor| raw > floor)
        });
        Ok(tiers[above.saturating_sub(1)].initial_rate.inverse())
    }

    /// Maximum leverage of the first tier, which no other tier exceeds.
    #[must_use]
    pub fn highest_max_leverage(&self) -> Leverage {
        self.rational_tiers()[0].initial_rate.inverse()
    }

    fn im_at_leverage(
        &self,
        leverage: Leverage,
        raw: u128,
        contract_den: u128,
    ) -> Result<i128, RiskError> {
        if raw == 0 {
            return Ok(0);
        }
        let (lev_num, lev_den) = (u128::from(leverage.num()), u128::from(leverage.den()));
        let quantum = self.cash_quantum;
        if let (Some(num), Some(den)) =
            (raw.checked_mul(lev_den), contract_den.checked_mul(lev_num))
            && den.checked_mul(quantum).is_some()
        {
            return quantize_fee_quanta(num, den, quantum, true);
        }
        let den = wide_product(contract_den, lev_num, quantum)?;
        let units = U256::mul_u128(raw, lev_den).div_ceil_to_u128(den)?;
        units
            .checked_mul(quantum)
            .and_then(|quanta| i128::try_from(quanta).ok())
            .ok_or(RiskError::ArithmeticOverflow)
    }
}

/// Notional times `contract_den`.
#[inline]
pub(super) fn raw_notional(
    lots: i128,
    mark_ticks: u128,
    lot_size: u128,
    contract_num: u128,
    contract_den: u128,
) -> Result<u128, RiskError> {
    if lot_size == 0 || contract_num == 0 || contract_den == 0 {
        return Err(RiskError::InvalidInput(
            "lot_size, contract_num, and contract_den must be positive",
        ));
    }
    lots.unsigned_abs()
        .checked_mul(mark_ticks)
        .and_then(|v| v.checked_mul(lot_size))
        .and_then(|v| v.checked_mul(contract_num))
        .ok_or(RiskError::ArithmeticOverflow)
}

/// `a * b * c` in 256 bits; fails when no pair of factors fits in 128 bits.
pub(super) fn wide_product(a: u128, b: u128, c: u128) -> Result<U256, RiskError> {
    [(a, b, c), (a, c, b), (b, c, a)]
        .into_iter()
        .find_map(|(x, y, z)| x.checked_mul(y).map(|xy| U256::mul_u128(xy, z)))
        .ok_or(RiskError::ArithmeticOverflow)
}

impl IncrementalAccountCache {
    /// Leverage chosen for `instrument`, or `None` when the tier table applies.
    #[inline]
    #[must_use]
    pub fn leverage(&self, instrument: InstrumentId) -> Option<Leverage> {
        InstrumentLeverage::find(&self.leverages, instrument)
    }

    /// Every chosen leverage, sorted by instrument. Save it to restore the cache later.
    #[must_use]
    pub fn leverages(&self) -> &[InstrumentLeverage] {
        &self.leverages
    }

    /// Sets or clears the leverage of `instrument` and recomputes only its line.
    ///
    /// The choice survives [`Self::rebuild`] and the removal of the line. The cache computes
    /// margin figures only: it does not check the collateral nor the maximum leverage of the
    /// tier. [`AdmissionGate::set_leverage`](crate::AdmissionGate::set_leverage) does both.
    ///
    /// # Errors
    /// Returns [`RiskError::ArithmeticOverflow`] if the totals do not fit; nothing changes then.
    pub fn set_leverage(
        &mut self,
        instrument: InstrumentId,
        leverage: Option<Leverage>,
    ) -> Result<(), RiskError> {
        if self.leverage(instrument) == leverage {
            return Ok(());
        }
        if let Some(existing) = self.lines.get(instrument).copied() {
            let mut line = existing;
            line.leverage = leverage;
            self.commit_line_delta(instrument, Some(&existing), line)?;
        }
        InstrumentLeverage::store(&mut self.leverages, instrument, leverage);
        Ok(())
    }
}
