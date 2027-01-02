//! Reserve for the expected funding of a position and its use in [`IncrementalAccountCache`].

use super::cache::IncrementalAccountCache;
use super::leverage::{raw_notional, wide_product};
use super::tiers::U256;
use crate::traits::quantize_fee_quanta;
use crate::types::{
    FillSubsetSemantics, FundingRate, InstrumentId, InstrumentKind, NewOrderInput, RejectReason,
    RiskError, Side,
};

/// What sets the funding reserve of an instrument: a rate, a number of payments and the price
/// that gives the notional.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FundingTerms {
    /// Expected rate of each payment.
    pub rate: FundingRate,
    /// Payments to reserve.
    pub payments: u32,
    /// Index price in ticks.
    pub index_price_ticks: u128,
}

impl FundingTerms {
    /// Funding that `lots` are expected to pay, rounded up once to `cash_quantum`.
    ///
    /// The result is zero for the side that receives.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] on zero multipliers or quantum, or
    /// [`RiskError::ArithmeticOverflow`] if the amount does not fit.
    pub fn reserve(
        &self,
        lots: i128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
        cash_quantum: u128,
    ) -> Result<i128, RiskError> {
        let side = if lots < 0 { Side::Sell } else { Side::Buy };
        if lots == 0 || self.payments == 0 || !self.rate.is_paid_by(side) {
            return Ok(0);
        }
        let raw = raw_notional(
            lots,
            self.index_price_ticks,
            lot_size,
            contract_num,
            contract_den,
        )?;
        let num = u128::from(self.rate.num().unsigned_abs()) * u128::from(self.payments);
        let rate_den = u128::from(self.rate.den());
        if let (Some(num), Some(den)) = (raw.checked_mul(num), contract_den.checked_mul(rate_den))
            && den.checked_mul(cash_quantum).is_some()
        {
            return quantize_fee_quanta(num, den, cash_quantum, true);
        }
        let den = wide_product(contract_den, rate_den, cash_quantum)?;
        U256::mul_u128(raw, num)
            .div_ceil_to_u128(den)?
            .checked_mul(cash_quantum)
            .and_then(|quanta| i128::try_from(quanta).ok())
            .ok_or(RiskError::ArithmeticOverflow)
    }

    /// Reserve of a position with `buys` and `sells` resting lots: the largest one over the
    /// fills that `semantics` considers.
    ///
    /// # Errors
    /// Same conditions as [`Self::reserve`].
    #[allow(clippy::too_many_arguments)]
    pub fn reserve_with_orders(
        &self,
        semantics: FillSubsetSemantics,
        position_lots: i64,
        buys: u64,
        sells: u64,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
        cash_quantum: u128,
    ) -> Result<i128, RiskError> {
        let q = i128::from(position_lots);
        let (bought, sold) = (q + i128::from(buys), q - i128::from(sells));
        let lots = match semantics {
            FillSubsetSemantics::AllOrdersFilled => bought - i128::from(sells),
            // The reserve grows with the lots of the side that pays.
            FillSubsetSemantics::WorstCaseFillSubset if self.rate.num() > 0 => bought.max(0),
            FillSubsetSemantics::WorstCaseFillSubset => sold.min(0),
        };
        self.reserve(lots, lot_size, contract_num, contract_den, cash_quantum)
    }
}

/// Funding terms of one instrument in an [`IncrementalAccountCache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct InstrumentFunding {
    /// Instrument that the terms apply to.
    pub instrument_id: InstrumentId,
    /// Terms of the reserve.
    pub terms: FundingTerms,
}

impl IncrementalAccountCache {
    /// Every funding term, sorted by instrument. Save it to restore the cache later.
    #[must_use]
    pub fn funding_terms(&self) -> &[InstrumentFunding] {
        &self.funding
    }

    /// Sets or clears the funding terms of `instrument`.
    ///
    /// Every evaluation adds the reserve to the requirement, also when the figures come from the
    /// fallback oracle, which must not include it. The cost grows with the number of instruments
    /// with terms. The terms survive [`Self::rebuild`]. The cache does not check the age of the
    /// rate nor count payments: [`AdmissionGate`](crate::AdmissionGate) does both.
    pub fn set_funding_terms(&mut self, instrument: InstrumentId, terms: Option<FundingTerms>) {
        match (
            self.funding
                .binary_search_by_key(&instrument, |entry| entry.instrument_id),
            terms,
        ) {
            (Ok(idx), Some(terms)) => self.funding[idx].terms = terms,
            (Ok(idx), None) => {
                self.funding.remove(idx);
            }
            (Err(idx), Some(terms)) => self.funding.insert(
                idx,
                InstrumentFunding {
                    instrument_id: instrument,
                    terms,
                },
            ),
            (Err(_), None) => {}
        }
    }

    /// Adds the funding reserve of the account after `cand` to an evaluation result.
    #[inline]
    pub(super) fn with_funding(
        &self,
        result: (bool, i128, i128),
        cand: &NewOrderInput,
    ) -> Result<(bool, i128, i128), RejectReason> {
        if self.funding.is_empty() {
            return Ok(result);
        }
        let (_, available, required) = result;
        let mut required = required;
        for entry in &self.funding {
            let reserve = self
                .funding_reserve_of(entry, cand)
                .map_err(|_| RejectReason::ArithmeticOverflow)?;
            required = required
                .checked_add(reserve)
                .ok_or(RejectReason::ArithmeticOverflow)?;
        }
        Ok((available >= required, available, required))
    }

    fn funding_reserve_of(
        &self,
        entry: &InstrumentFunding,
        cand: &NewOrderInput,
    ) -> Result<i128, RiskError> {
        let line = self.lines.get(entry.instrument_id);
        let cand = (cand.instrument_id == entry.instrument_id).then_some(cand);
        let Some((kind, lot_size, num, den)) = line
            .map(|l| (l.kind, l.lot_size, l.contract_num, l.contract_den))
            .or_else(|| cand.map(|c| (c.kind, c.lot_size, c.contract_num, c.contract_den)))
        else {
            return Ok(0);
        };
        if kind == InstrumentKind::Spot {
            return Ok(0);
        }
        let (q, mut buys, mut sells) = match line {
            Some(l) if l.accum_bad => return Err(RiskError::ArithmeticOverflow),
            Some(l) => (l.q_lots, l.buys_lots, l.sells_lots),
            None => (0, 0, 0),
        };
        if let Some(c) = cand {
            let side = match c.side {
                Side::Buy => &mut buys,
                Side::Sell => &mut sells,
            };
            *side = side
                .checked_add(c.qty_lots)
                .ok_or(RiskError::ArithmeticOverflow)?;
        }
        entry.terms.reserve_with_orders(
            self.semantics,
            q,
            buys,
            sells,
            lot_size,
            num,
            den,
            self.tier_table.cash_quantum,
        )
    }
}
