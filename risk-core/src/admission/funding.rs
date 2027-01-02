//! Reserve for expected funding and limits on the funding rate and the funding paid, per
//! instrument of an [`AdmissionGate`].
//!
//! The reserve is added to the requirement of the bucket that backs the position, after the tiers
//! or the oracle give their figure, so both paths charge the same amount.
//!
//! A payment is reserved until the host reports it. From then on it is part of the balance and the
//! reserve covers only the payments scheduled after it.

use super::config::AcctLineState;
use super::gate::AdmissionGate;
use crate::incremental::FundingTerms;
use crate::types::{
    AccountId, FundingConfig, FundingData, FundingPaid, FundingPayment, InstrumentId,
    InstrumentKind, NewOrderInput, PositionEntry, ReferenceQuote, RejectReason, RiskError, Side,
    TimedPrice, TimestampNs,
};

const NOT_CONFIGURED: RiskError =
    RiskError::InvalidInput("instrument has no funding configuration");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
struct InstrumentFundingState {
    instrument: InstrumentId,
    config: FundingConfig,
    data: FundingData,
}

impl InstrumentFundingState {
    fn validate(&self) -> Result<(), RiskError> {
        self.config.validate()?;
        if self.data.index_price.price_ticks == 0 {
            return Err(RiskError::InvalidInput("index price must be positive"));
        }
        Ok(())
    }

    /// Payments of the horizon scheduled after `settled_until`.
    fn payments_after(&self, settled_until: Option<TimestampNs>) -> u32 {
        let first = self.data.next_payment.0;
        let total = self.config.reserve_payments;
        match settled_until {
            Some(t) if t.0 >= first && self.config.payment_interval_ns > 0 => {
                let settled = (t.0 - first) / self.config.payment_interval_ns;
                u64::from(total)
                    .saturating_sub(settled.saturating_add(1))
                    .try_into()
                    .unwrap_or(total)
            }
            _ => total,
        }
    }

    fn check_rate_time(&self, now: TimestampNs) -> Result<(), RejectReason> {
        if self.data.timestamp > now {
            return Err(RejectReason::LookAheadFundingRate);
        }
        if now.0 - self.data.timestamp.0 > self.config.max_rate_age_ns {
            return Err(RejectReason::StaleFundingRate);
        }
        Ok(())
    }

    fn check_reserve_times(&self, now: TimestampNs) -> Result<(), RejectReason> {
        self.check_rate_time(now)?;
        let index_time = self.data.index_price.timestamp;
        if index_time > now {
            return Err(RejectReason::LookAheadOraclePrice);
        }
        if now.0 - index_time.0 > self.config.max_index_age_ns {
            return Err(RejectReason::StaleOraclePrice);
        }
        Ok(())
    }
}

/// Counters of one position. They stay, at zero, after the position closes: `settled_until` tells
/// which payments are already in the balance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
struct PositionFunding {
    account: AccountId,
    instrument: InstrumentId,
    /// Position that the counters belong to, as of the last payment or fill.
    position_lots: i64,
    settled_until: TimestampNs,
    paid: FundingPaid,
}

impl PositionFunding {
    const fn key(&self) -> (AccountId, InstrumentId) {
        (self.account, self.instrument)
    }
}

/// Funding configuration, data and counters of an [`AdmissionGate`].
///
/// Read it with [`AdmissionGate::funding`] and load a saved copy with
/// [`AdmissionGate::restore_funding`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FundingBook {
    instruments: Vec<InstrumentFundingState>,
    positions: Vec<PositionFunding>,
}

impl FundingBook {
    fn index_of(&self, instrument: InstrumentId) -> Result<usize, usize> {
        self.instruments
            .binary_search_by_key(&instrument, |e| e.instrument)
    }

    fn find(&self, instrument: InstrumentId) -> Option<&InstrumentFundingState> {
        self.index_of(instrument).ok().map(|i| &self.instruments[i])
    }

    fn position_index(&self, account: AccountId, instrument: InstrumentId) -> Result<usize, usize> {
        self.positions
            .binary_search_by_key(&(account, instrument), PositionFunding::key)
    }

    fn position(&self, account: AccountId, instrument: InstrumentId) -> Option<&PositionFunding> {
        self.position_index(account, instrument)
            .ok()
            .map(|i| &self.positions[i])
    }

    /// Configuration of `instrument`.
    #[must_use]
    pub fn config(&self, instrument: InstrumentId) -> Option<FundingConfig> {
        self.find(instrument).map(|e| e.config)
    }

    /// Latest data accepted for `instrument`, with the newest index price seen.
    #[must_use]
    pub fn data(&self, instrument: InstrumentId) -> Option<FundingData> {
        self.find(instrument).map(|e| e.data)
    }

    /// Funding of the position of `(account, instrument)` since it was opened.
    #[must_use]
    pub fn paid(&self, account: AccountId, instrument: InstrumentId) -> FundingPaid {
        self.position(account, instrument)
            .map_or_else(FundingPaid::default, |p| p.paid)
    }

    /// Terms that the reserve of `account` uses now: its payments are those not reported yet.
    ///
    /// Returns `None` if the instrument has no reserve.
    #[must_use]
    pub fn terms(&self, account: AccountId, instrument: InstrumentId) -> Option<FundingTerms> {
        let entry = self.find(instrument)?;
        if entry.config.reserve_payments == 0 {
            return None;
        }
        let settled_until = self.position(account, instrument).map(|p| p.settled_until);
        Some(FundingTerms {
            rate: entry.data.rate,
            payments: entry.payments_after(settled_until),
            index_price_ticks: entry.data.index_price.price_ticks,
        })
    }

    /// Keeps the index price of an order quote if it is newer than the stored one.
    #[inline]
    pub(super) fn note_index_price(
        &mut self,
        instrument: InstrumentId,
        quote: Option<&ReferenceQuote>,
        now: TimestampNs,
    ) {
        if self.instruments.is_empty() {
            return;
        }
        if let Some(price) = quote.and_then(|q| q.oracle_price)
            && price.timestamp <= now
            && price.price_ticks > 0
            && let Ok(i) = self.index_of(instrument)
        {
            store_newest(&mut self.instruments[i].data.index_price, price);
        }
    }

    /// Restarts every counter of an instrument without positions that changes pool, and so unit.
    pub(super) fn restart_instrument(&mut self, instrument: InstrumentId) {
        for p in &mut self.positions {
            if p.instrument == instrument {
                p.paid = FundingPaid::default();
                p.position_lots = 0;
            }
        }
    }

    fn validate(&self) -> Result<(), RiskError> {
        let sorted = self
            .instruments
            .windows(2)
            .all(|w| w[0].instrument < w[1].instrument)
            && self.positions.windows(2).all(|w| w[0].key() < w[1].key());
        if !sorted {
            return Err(RiskError::InvalidInput("malformed funding book"));
        }
        self.instruments
            .iter()
            .try_for_each(InstrumentFundingState::validate)
    }
}

fn store_newest(current: &mut TimedPrice, new: TimedPrice) -> bool {
    let accepted = new.timestamp >= current.timestamp;
    if accepted {
        *current = new;
    }
    accepted
}

/// Funding reserve of a bucket.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct FundingReserve {
    /// Reserve of the positions alone.
    pub(super) positions: i128,
    /// Reserve with the worst fills of the orders.
    pub(super) with_orders: i128,
}

impl FundingReserve {
    /// Adds the reserve to the requirement of the bucket.
    pub(super) fn add_to_required(self, required: i128) -> Result<i128, RejectReason> {
        required
            .checked_add(self.with_orders)
            .ok_or(RejectReason::ArithmeticOverflow)
    }

    /// Adds the reserve to the initial margin of the positions of the bucket.
    pub(super) fn add_to_positions(self, margin: i128) -> Result<i128, RejectReason> {
        margin
            .checked_add(self.positions)
            .ok_or(RejectReason::ArithmeticOverflow)
    }
}

/// Lots and contract terms of one instrument for the reserve.
#[derive(Debug, Clone, Copy)]
struct FundingLine {
    instrument: InstrumentId,
    position_lots: i64,
    orders: (u64, u64),
    lot_size: u128,
    contract_num: u128,
    contract_den: u128,
}

fn order_lots(line: &AcctLineState) -> Result<(u64, u64), RejectReason> {
    line.resting_buys
        .checked_add(line.pending_buys)
        .zip(line.resting_sells.checked_add(line.pending_sells))
        .ok_or(RejectReason::ArithmeticOverflow)
}

/// Candidate order with the position and the other orders of its instrument.
#[derive(Debug, Clone, Copy)]
pub(super) struct FundingCandidate<'a> {
    pub(super) order: &'a NewOrderInput,
    pub(super) position_lots: i64,
    /// Lots of the other buys and sells, without a replaced order.
    pub(super) orders: (u64, u64),
}

impl AdmissionGate {
    /// Sets the funding reserve and limits of `instrument`, with its current data.
    ///
    /// It replaces the configuration and the data, also when `data` is older than the current one.
    /// The counters of the positions stay.
    ///
    /// # Errors
    /// Returns [`RiskError`] on an invalid configuration or a zero index price. Nothing changes then.
    pub fn set_funding(
        &mut self,
        instrument: InstrumentId,
        config: FundingConfig,
        data: FundingData,
    ) -> Result<(), RiskError> {
        let entry = InstrumentFundingState {
            instrument,
            config,
            data,
        };
        entry.validate()?;
        match self.funding.index_of(instrument) {
            Ok(i) => self.funding.instruments[i] = entry,
            Err(i) => self.funding.instruments.insert(i, entry),
        }
        Ok(())
    }

    /// Removes the funding reserve and limits of `instrument`, its data and its counters.
    ///
    /// Returns `false` if it had none.
    pub fn clear_funding(&mut self, instrument: InstrumentId) -> bool {
        let Ok(i) = self.funding.index_of(instrument) else {
            return false;
        };
        self.funding.instruments.remove(i);
        self.funding
            .positions
            .retain(|p| p.instrument != instrument);
        true
    }

    /// Supplies a new rate and index price.
    ///
    /// The rate and the index price are kept or replaced separately: each one only if it is not
    /// older than the current one. An order evaluated with a newer
    /// [`ReferenceQuote::oracle_price`] also updates the index price. Returns `true` if the rate
    /// was accepted.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] if the instrument has no funding configuration or the
    /// index price is zero. Nothing changes then.
    pub fn update_funding(
        &mut self,
        instrument: InstrumentId,
        data: FundingData,
    ) -> Result<bool, RiskError> {
        let i = self
            .funding
            .index_of(instrument)
            .map_err(|_| NOT_CONFIGURED)?;
        let current = &mut self.funding.instruments[i].data;
        if data.index_price.price_ticks == 0 {
            return Err(RiskError::InvalidInput("index price must be positive"));
        }
        store_newest(&mut current.index_price, data.index_price);
        let accepted = data.timestamp >= current.timestamp;
        if accepted {
            *current = FundingData {
                index_price: current.index_price,
                ..data
            };
        }
        Ok(accepted)
    }

    /// Counts a funding payment of a position. Call it when the payment enters the balance: from
    /// then on the reserve of the position covers only later payments.
    ///
    /// Returns `false` and changes nothing if the payment was already counted, that is, if its
    /// identifier is not above the last one. A position on the other side of the last one known
    /// starts new counters. The first payment of an `(account, instrument)` can allocate: see
    /// [`Self::reserve_funding_positions`].
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] if the instrument has no funding configuration, the
    /// position is zero, or a new identifier comes with a time that is not later than the last one,
    /// and [`RiskError::ArithmeticOverflow`] if a counter does not fit. Nothing changes then.
    pub fn record_funding_payment(
        &mut self,
        account: AccountId,
        instrument: InstrumentId,
        payment: FundingPayment,
    ) -> Result<bool, RiskError> {
        self.funding.find(instrument).ok_or(NOT_CONFIGURED)?;
        if payment.position_lots == 0 {
            return Err(RiskError::InvalidInput(
                "a funding payment needs the position that it applies to",
            ));
        }
        let slot = self.funding.position_index(account, instrument);
        let mut paid = FundingPaid::default();
        if let Ok(i) = slot {
            let last = &self.funding.positions[i];
            let later = payment.timestamp > last.settled_until;
            let same_side = last.position_lots.signum() == payment.position_lots.signum();
            match last.paid.last_payment_id {
                Some(id) if same_side && payment.id <= id => return Ok(false),
                Some(_) if same_side && !later => {
                    return Err(RiskError::InvalidInput(
                        "a new funding payment must be later than the last one",
                    ));
                }
                _ if !later => return Ok(false),
                _ => {}
            }
            if same_side {
                paid = last.paid;
            }
        }
        let side = if payment.amount_quanta > 0 {
            &mut paid.paid_quanta
        } else {
            &mut paid.received_quanta
        };
        *side = side
            .checked_add(payment.amount_quanta.unsigned_abs())
            .ok_or(RiskError::ArithmeticOverflow)?;
        paid.last_payment_id = Some(payment.id);
        let entry = PositionFunding {
            account,
            instrument,
            position_lots: payment.position_lots,
            settled_until: payment.timestamp,
            paid,
        };
        match slot {
            Ok(i) => self.funding.positions[i] = entry,
            Err(i) => self.funding.positions.insert(i, entry),
        }
        Ok(true)
    }

    /// Starts new funding counters for a position that closed without a fill of this gate, for
    /// example in a liquidation. Fills of the gate do it on their own.
    ///
    /// The payments already reported stay out of the reserve. Returns `false` if there was nothing
    /// to restart.
    pub fn restart_funding_counters(
        &mut self,
        account: AccountId,
        instrument: InstrumentId,
    ) -> bool {
        let Ok(i) = self.funding.position_index(account, instrument) else {
            return false;
        };
        let entry = &mut self.funding.positions[i];
        entry.paid = FundingPaid::default();
        entry.position_lots = 0;
        true
    }

    /// Reserves memory for the counters of `additional` more positions.
    pub fn reserve_funding_positions(&mut self, additional: usize) {
        self.funding.positions.reserve(additional);
    }

    /// Funding configuration, data and counters. Save it to restore the gate later.
    #[must_use]
    pub const fn funding(&self) -> &FundingBook {
        &self.funding
    }

    /// Loads a saved [`FundingBook`], replacing the current one.
    ///
    /// # Errors
    /// Returns [`RiskError`] if the book is malformed. Nothing changes then.
    pub fn restore_funding(&mut self, book: FundingBook) -> Result<(), RiskError> {
        book.validate()?;
        self.funding = book;
        Ok(())
    }

    /// Follows a fill. The counters restart when the position closes, flips or opens again.
    pub(super) fn note_funding_fill(
        &mut self,
        line_slot: usize,
        kind: InstrumentKind,
        side: Side,
        filled_lots: u64,
    ) {
        if self.funding.positions.is_empty() || kind == InstrumentKind::Spot {
            return;
        }
        let line = &self.acct_lines[line_slot];
        let Ok(i) = self
            .funding
            .position_index(line.account, line.instrument_id)
        else {
            return;
        };
        let entry = &mut self.funding.positions[i];
        let before = line
            .tracked_position
            .unwrap_or_else(|| i128::from(entry.position_lots));
        let after = match side {
            Side::Buy => before.saturating_add(i128::from(filled_lots)),
            Side::Sell => before.saturating_sub(i128::from(filled_lots)),
        };
        if before.signum() != after.signum() {
            entry.paid = FundingPaid::default();
        }
        entry.position_lots =
            i64::try_from(after).unwrap_or(if after > 0 { i64::MAX } else { i64::MIN });
    }

    /// Rejects an order that adds exposure when the rate or the funding paid reached its limit.
    pub(super) fn check_funding_limits(
        &self,
        account: AccountId,
        order: &NewOrderInput,
        position_lots: i64,
        now: TimestampNs,
    ) -> Result<(), RejectReason> {
        if self.funding.instruments.is_empty() || order.kind == InstrumentKind::Spot {
            return Ok(());
        }
        let Some(entry) = self.funding.find(order.instrument_id) else {
            return Ok(());
        };
        if let Some(max) = entry.config.max_rate {
            entry.check_rate_time(now)?;
            if entry.data.rate.is_paid_by(order.side) && entry.data.rate.reaches(max) {
                return Err(RejectReason::FundingRateExceeded);
            }
        }
        // Counters of a position that the host no longer reports do not count.
        if let Some(limit) = entry.config.max_paid
            && let Some(position) = self.funding.position(account, order.instrument_id)
            && position.position_lots.signum() == position_lots.signum()
            && position.paid.reaches(limit)
        {
            return Err(RejectReason::FundingPaidExceeded);
        }
        Ok(())
    }

    /// Funding reserve of the positions and orders of the bucket `acct_slot`.
    ///
    /// `positions` gives the positions when the lines do not follow them, as with an oracle.
    /// With `fresh_at`, old data of any instrument that counts is an error.
    pub(super) fn bucket_funding_reserve(
        &self,
        acct_slot: usize,
        positions: Option<&[PositionEntry]>,
        candidate: Option<FundingCandidate<'_>>,
        fresh_at: Option<TimestampNs>,
    ) -> Result<FundingReserve, RejectReason> {
        let mut total = FundingReserve::default();
        if self.funding.instruments.is_empty() {
            return Ok(total);
        }
        let candidate = candidate.filter(|c| c.order.kind != InstrumentKind::Spot);
        let skip = candidate.map(|c| c.order.instrument_id);
        for pos in positions.unwrap_or(&[]) {
            if pos.kind == InstrumentKind::Spot || Some(pos.instrument_id) == skip {
                continue;
            }
            let orders = self
                .get_line_slot_for_acct(acct_slot, pos.instrument_id)
                .map_or(Ok((0, 0)), |slot| order_lots(&self.acct_lines[slot]))?;
            let line = FundingLine {
                instrument: pos.instrument_id,
                position_lots: pos.position_lots,
                orders,
                lot_size: pos.lot_size,
                contract_num: pos.contract_num,
                contract_den: pos.contract_den,
            };
            self.add_funding_line(acct_slot, &line, fresh_at, &mut total)?;
        }
        let mut cursor = self.accounts[acct_slot].head_line;
        while let Some(slot) = cursor {
            let l = &self.acct_lines[slot];
            cursor = l.next_line;
            if !l.active || l.kind == InstrumentKind::Spot || Some(l.instrument_id) == skip {
                continue;
            }
            let orders = order_lots(l)?;
            let position_lots = match positions {
                None => l.pos_lots,
                Some(_) if orders == (0, 0) => continue,
                Some(all) if all.iter().any(|p| p.instrument_id == l.instrument_id) => continue,
                Some(_) => 0,
            };
            let line = FundingLine {
                instrument: l.instrument_id,
                position_lots,
                orders,
                lot_size: l.lot_size,
                contract_num: l.contract_num,
                contract_den: l.contract_den,
            };
            self.add_funding_line(acct_slot, &line, fresh_at, &mut total)?;
        }
        if let Some(c) = candidate {
            let (buys, sells) = match c.order.side {
                Side::Buy => (c.orders.0.checked_add(c.order.qty_lots), Some(c.orders.1)),
                Side::Sell => (Some(c.orders.0), c.orders.1.checked_add(c.order.qty_lots)),
            };
            let line = FundingLine {
                instrument: c.order.instrument_id,
                position_lots: c.position_lots,
                orders: buys.zip(sells).ok_or(RejectReason::ArithmeticOverflow)?,
                lot_size: c.order.lot_size,
                contract_num: c.order.contract_num,
                contract_den: c.order.contract_den,
            };
            self.add_funding_line(acct_slot, &line, fresh_at, &mut total)?;
        }
        Ok(total)
    }

    fn add_funding_line(
        &self,
        acct_slot: usize,
        line: &FundingLine,
        fresh_at: Option<TimestampNs>,
        total: &mut FundingReserve,
    ) -> Result<(), RejectReason> {
        if line.position_lots == 0 && line.orders == (0, 0) {
            return Ok(());
        }
        let acct = &self.accounts[acct_slot];
        let Some(terms) = self.funding.terms(acct.account, line.instrument) else {
            return Ok(());
        };
        if let Some(now) = fresh_at
            && let Some(entry) = self.funding.find(line.instrument)
        {
            entry.check_reserve_times(now)?;
        }
        let quantum = self.pools.cash_quantum(acct.pool_idx);
        let positions = terms.reserve(
            i128::from(line.position_lots),
            line.lot_size,
            line.contract_num,
            line.contract_den,
            quantum,
        );
        let with_orders = terms.reserve_with_orders(
            self.config.fill_subset_semantics,
            line.position_lots,
            line.orders.0,
            line.orders.1,
            line.lot_size,
            line.contract_num,
            line.contract_den,
            quantum,
        );
        let (Ok(positions), Ok(with_orders)) = (positions, with_orders) else {
            return Err(RejectReason::ArithmeticOverflow);
        };
        *total = FundingReserve {
            positions: total.add_to_positions(positions)?,
            with_orders: total.add_to_required(with_orders)?,
        };
        Ok(())
    }
}
