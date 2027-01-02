//! Conservative open interest cap per instrument, checked by [`AdmissionGate`] before an order
//! is sent.
//!
//! Every figure here is an **estimate**. An order only adds open interest when its counterparty
//! also opens, which is not known in advance, so the gate assumes that an order adds all the
//! exposure that it opens. The venue can still accept or reject differently.
//!
//! Capacity in use has two parts:
//!
//! - **Resting**: what the live orders and the unsettled holds of the instrument would open. It is
//!   derived from the order aggregates of the gate, so a cancel, a rollback or a partial fill
//!   returns the exact amount.
//! - **Unconfirmed fills**: the opening part of each fill, kept until the host supplies data with
//!   a later timestamp than the fill.

use super::gate::AdmissionGate;
use crate::types::{
    AccountId, InstrumentId, InstrumentKind, NewOrderInput, RejectReason, RiskError, Side,
    TimestampNs,
};

/// Fills tracked one by one per instrument. Further ones are merged, keeping the latest time.
const MAX_UNCONFIRMED_FILLS: usize = 16;

/// Unit of the open interest, cap and available capacity figures of an instrument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum OpenInterestUnit {
    /// Integer lots.
    #[default]
    Lots,
    /// Notional in quote quanta. Lots are valued at the mark price of the candidate order.
    Notional,
}

/// Figure that bounds the orders of an instrument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum OpenInterestSource {
    /// Estimate from [`OpenInterestData`]: open interest plus the capacity in use by every account
    /// of the gate plus the order must not exceed the cap.
    #[default]
    ConservativeEstimate,
    /// Authoritative [`AccountOpenInterestCapacity`] of the account: the capacity in use by that
    /// account plus the order must not exceed it.
    AccountCapacity,
}

/// Open interest limit configuration of an instrument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct OpenInterestConfig {
    /// Unit of every figure supplied for the instrument.
    pub unit: OpenInterestUnit,
    /// Which figure applies.
    pub source: OpenInterestSource,
    /// Maximum age of the data in nanoseconds. Older data rejects orders that add exposure.
    pub max_data_age_ns: u64,
}

/// Open interest and cap of a market at `timestamp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct OpenInterestData {
    /// Current open interest in the configured unit.
    pub open_interest: u128,
    /// Open interest cap in the configured unit.
    pub cap: u128,
    /// Time of the data. It must include every fill before this time.
    pub timestamp: TimestampNs,
}

/// Capacity that an account can still open in a market at `timestamp`.
///
/// The figure must not deduct the resting orders of the account: the gate reserves those itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AccountOpenInterestCapacity {
    /// Available capacity in the configured unit.
    pub available: u128,
    /// Time of the data. It must include every fill before this time.
    pub timestamp: TimestampNs,
}

/// Estimated capacity in use, in lots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct OpenInterestUsage {
    /// Lots that live orders and unsettled holds would open.
    pub resting_lots: u128,
    /// Lots opened by fills that the data of the host does not include yet.
    pub unconfirmed_fill_lots: u128,
}

impl OpenInterestUsage {
    /// Sum of both parts, or `None` on overflow.
    #[must_use]
    pub const fn total_lots(self) -> Option<u128> {
        self.resting_lots.checked_add(self.unconfirmed_fill_lots)
    }
}

/// Opening part of one or more fills. `account == None` after merging different accounts: it then
/// counts for all of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
struct UnconfirmedFill {
    account: Option<AccountId>,
    lots: u128,
    latest: TimestampNs,
    /// At least one fill came without a time: no data can confirm it.
    untimed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
struct InstrumentOpenInterest {
    instrument: InstrumentId,
    config: OpenInterestConfig,
    market: Option<OpenInterestData>,
    accounts: Vec<(AccountId, AccountOpenInterestCapacity)>,
    fills: [UnconfirmedFill; MAX_UNCONFIRMED_FILLS],
    fills_len: usize,
    /// Latest fill already discarded as confirmed: earlier data can never be accepted again.
    confirmed_until: Option<TimestampNs>,
}

impl InstrumentOpenInterest {
    fn account_data(&self, account: AccountId) -> Option<&AccountOpenInterestCapacity> {
        self.accounts
            .binary_search_by_key(&account, |(a, _)| *a)
            .ok()
            .map(|i| &self.accounts[i].1)
    }

    /// Time of the data that confirms the fills of `account`.
    fn data_time(&self, account: Option<AccountId>) -> Option<TimestampNs> {
        match self.config.source {
            OpenInterestSource::ConservativeEstimate => self.market.map(|d| d.timestamp),
            OpenInterestSource::AccountCapacity => account
                .and_then(|a| self.account_data(a))
                .map(|d| d.timestamp),
        }
    }

    fn is_confirmed(&self, fill: &UnconfirmedFill, account: Option<AccountId>) -> bool {
        !fill.untimed && self.data_time(account).is_some_and(|t| t > fill.latest)
    }

    fn unconfirmed_lots(&self, account: Option<AccountId>) -> Option<u128> {
        self.fills[..self.fills_len]
            .iter()
            .filter(|f| account.is_none() || f.account.is_none() || f.account == account)
            .filter(|f| !self.is_confirmed(f, f.account.or(account)))
            .try_fold(0_u128, |sum, f| sum.checked_add(f.lots))
    }

    fn discard_confirmed(&mut self) {
        let mut kept = 0;
        for i in 0..self.fills_len {
            let fill = self.fills[i];
            if self.is_confirmed(&fill, fill.account) {
                self.confirmed_until = self.confirmed_until.max(Some(fill.latest));
            } else {
                self.fills[kept] = fill;
                kept += 1;
            }
        }
        self.fills_len = kept;
    }

    fn record_fill(&mut self, account: AccountId, lots: u128, time: Option<TimestampNs>) {
        let fill = UnconfirmedFill {
            account: Some(account),
            lots,
            latest: time.unwrap_or(TimestampNs(0)),
            untimed: time.is_none(),
        };
        if let Some(same) = self.fills[..self.fills_len].iter_mut().find(|f| {
            f.account == fill.account && f.untimed == fill.untimed && f.latest == fill.latest
        }) {
            same.lots = same.lots.saturating_add(lots);
            return;
        }
        if self.fills_len == MAX_UNCONFIRMED_FILLS {
            self.discard_confirmed();
        }
        if self.fills_len < MAX_UNCONFIRMED_FILLS {
            self.fills[self.fills_len] = fill;
            self.fills_len += 1;
            return;
        }
        // No room: merge with the last fill of the account, or else with the last one of all. The
        // result waits for the later of both times, so capacity is never returned early.
        let slot = self
            .fills
            .iter()
            .rposition(|f| f.account == fill.account && f.untimed == fill.untimed)
            .unwrap_or(MAX_UNCONFIRMED_FILLS - 1);
        let merged = &mut self.fills[slot];
        if merged.account != fill.account {
            merged.account = None;
        }
        merged.lots = merged.lots.saturating_add(lots);
        merged.latest = merged.latest.max(fill.latest);
        merged.untimed |= fill.untimed;
    }

    fn accepts(&self, current: Option<TimestampNs>, new: TimestampNs) -> bool {
        current.is_none_or(|t| new >= t) && self.confirmed_until.is_none_or(|t| new > t)
    }
}

/// Open interest limits, data and unconfirmed fills of an [`AdmissionGate`].
///
/// Read it with [`AdmissionGate::open_interest`] and load a saved copy with
/// [`AdmissionGate::restore_open_interest`]. The resting part is not stored here: it follows from
/// the orders of the gate.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct OpenInterestBook {
    instruments: Vec<InstrumentOpenInterest>,
    /// Time of the fill being applied by `on_fill_at`.
    #[cfg_attr(feature = "serde", serde(skip))]
    fill_time: Option<TimestampNs>,
}

impl OpenInterestBook {
    fn find(&self, instrument: InstrumentId) -> Option<&InstrumentOpenInterest> {
        self.instruments
            .binary_search_by_key(&instrument, |e| e.instrument)
            .ok()
            .map(|i| &self.instruments[i])
    }

    fn find_mut(&mut self, instrument: InstrumentId) -> Option<&mut InstrumentOpenInterest> {
        self.instruments
            .binary_search_by_key(&instrument, |e| e.instrument)
            .ok()
            .map(|i| &mut self.instruments[i])
    }

    fn find_mut_or_err(
        &mut self,
        instrument: InstrumentId,
    ) -> Result<&mut InstrumentOpenInterest, RiskError> {
        self.find_mut(instrument).ok_or(RiskError::InvalidInput(
            "instrument has no open interest limit",
        ))
    }

    /// Limit configured for `instrument`.
    #[must_use]
    pub fn config(&self, instrument: InstrumentId) -> Option<OpenInterestConfig> {
        self.find(instrument).map(|e| e.config)
    }

    /// Latest market data accepted for `instrument`.
    #[must_use]
    pub fn market_data(&self, instrument: InstrumentId) -> Option<OpenInterestData> {
        self.find(instrument).and_then(|e| e.market)
    }

    /// Latest authoritative capacity accepted for `(account, instrument)`.
    #[must_use]
    pub fn account_capacity(
        &self,
        account: AccountId,
        instrument: InstrumentId,
    ) -> Option<AccountOpenInterestCapacity> {
        self.find(instrument)
            .and_then(|e| e.account_data(account))
            .copied()
    }

    fn validate(&self) -> Result<(), RiskError> {
        let sorted = self
            .instruments
            .windows(2)
            .all(|w| w[0].instrument < w[1].instrument)
            && self
                .instruments
                .iter()
                .all(|e| e.accounts.windows(2).all(|w| w[0].0 < w[1].0));
        if !sorted
            || self
                .instruments
                .iter()
                .any(|e| e.fills_len > MAX_UNCONFIRMED_FILLS)
        {
            return Err(RiskError::InvalidInput("malformed open interest book"));
        }
        Ok(())
    }
}

/// Lots that the resting orders of one account open from `position` in the worst fill order.
fn opening_lots(position: i128, buys: u64, sells: u64) -> u128 {
    let magnitude = position.unsigned_abs();
    let (long, short) = if position > 0 {
        (magnitude, 0)
    } else {
        (0, magnitude)
    };
    u128::from(buys).saturating_sub(short) + u128::from(sells).saturating_sub(long)
}

fn check_data_time(
    timestamp: TimestampNs,
    now: TimestampNs,
    max_age_ns: u64,
) -> Result<(), RejectReason> {
    if timestamp > now {
        return Err(RejectReason::OpenInterestDataFromFuture);
    }
    if now.0 - timestamp.0 > max_age_ns {
        return Err(RejectReason::OpenInterestDataUnavailable);
    }
    Ok(())
}

impl AdmissionGate {
    /// Sets or removes the open interest limit of `instrument`.
    ///
    /// Until the host supplies data, orders that add exposure are rejected. Supply data taken after
    /// the last fill that happened before this call: earlier fills are not tracked. A change of
    /// unit discards the data, and removing the limit discards the data and the unconfirmed fills.
    pub fn set_open_interest_limit(
        &mut self,
        instrument: InstrumentId,
        config: Option<OpenInterestConfig>,
    ) {
        let book = &mut self.open_interest.instruments;
        match (
            book.binary_search_by_key(&instrument, |e| e.instrument),
            config,
        ) {
            (Ok(i), None) => {
                book.remove(i);
            }
            (Err(_), None) => {}
            (Ok(i), Some(config)) => {
                let entry = &mut book[i];
                if entry.config.unit != config.unit {
                    entry.market = None;
                    entry.accounts.clear();
                }
                entry.config = config;
            }
            (Err(i), Some(config)) => book.insert(
                i,
                InstrumentOpenInterest {
                    instrument,
                    config,
                    market: None,
                    accounts: Vec::new(),
                    fills: [UnconfirmedFill::default(); MAX_UNCONFIRMED_FILLS],
                    fills_len: 0,
                    confirmed_until: None,
                },
            ),
        }
    }

    /// Supplies the open interest and the cap of a market, used by
    /// [`OpenInterestSource::ConservativeEstimate`].
    ///
    /// Fills before `data.timestamp` stop counting as capacity in use. Returns `false` and changes
    /// nothing when the data is older than the current one.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] if the instrument has no open interest limit.
    pub fn update_open_interest(
        &mut self,
        instrument: InstrumentId,
        data: OpenInterestData,
    ) -> Result<bool, RiskError> {
        let entry = self.open_interest.find_mut_or_err(instrument)?;
        let accepted = entry.accepts(entry.market.map(|d| d.timestamp), data.timestamp);
        if accepted {
            entry.market = Some(data);
        }
        Ok(accepted)
    }

    /// Supplies the authoritative capacity of an account, used by
    /// [`OpenInterestSource::AccountCapacity`]. The first call for an account can allocate.
    ///
    /// Returns `false` and changes nothing when the data is older than the current one.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] if the instrument has no open interest limit.
    pub fn update_account_open_interest_capacity(
        &mut self,
        account: AccountId,
        instrument: InstrumentId,
        capacity: AccountOpenInterestCapacity,
    ) -> Result<bool, RiskError> {
        let entry = self.open_interest.find_mut_or_err(instrument)?;
        let current = entry.account_data(account).map(|d| d.timestamp);
        if !entry.accepts(current, capacity.timestamp) {
            return Ok(false);
        }
        match entry.accounts.binary_search_by_key(&account, |(a, _)| *a) {
            Ok(i) => entry.accounts[i].1 = capacity,
            Err(i) => entry.accounts.insert(i, (account, capacity)),
        }
        Ok(true)
    }

    /// Discards the data of `instrument`, for example after a wrong timestamp in the future. Orders
    /// that add exposure are rejected until new data arrives. Unconfirmed fills are kept.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] if the instrument has no open interest limit.
    pub fn clear_open_interest_data(&mut self, instrument: InstrumentId) -> Result<(), RiskError> {
        let entry = self.open_interest.find_mut_or_err(instrument)?;
        entry.market = None;
        entry.accounts.clear();
        Ok(())
    }

    /// Declares that the current data of `instrument` already includes every fill reported without a
    /// time through [`AdmissionEngine::on_fill`](super::AdmissionEngine::on_fill).
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] if the instrument has no open interest limit.
    pub fn acknowledge_untimed_open_interest_fills(
        &mut self,
        instrument: InstrumentId,
    ) -> Result<(), RiskError> {
        let entry = self.open_interest.find_mut_or_err(instrument)?;
        let mut kept = 0;
        for i in 0..entry.fills_len {
            let mut fill = entry.fills[i];
            // A merged record can also hold timed fills, which still wait for their data.
            if fill.untimed && fill.latest == TimestampNs(0) {
                continue;
            }
            fill.untimed = false;
            entry.fills[kept] = fill;
            kept += 1;
        }
        entry.fills_len = kept;
        Ok(())
    }

    /// Estimated capacity in use on `instrument` by one account, or by the whole gate with `None`.
    ///
    /// Returns `None` if the instrument has no open interest limit, or on overflow.
    #[must_use]
    pub fn open_interest_usage(
        &self,
        instrument: InstrumentId,
        account: Option<AccountId>,
    ) -> Option<OpenInterestUsage> {
        let entry = self.open_interest.find(instrument)?;
        Some(OpenInterestUsage {
            resting_lots: self.resting_opening_lots(instrument, account, None)?,
            unconfirmed_fill_lots: entry.unconfirmed_lots(account)?,
        })
    }

    /// Open interest limits, data and unconfirmed fills, to inspect or save them.
    #[must_use]
    pub const fn open_interest(&self) -> &OpenInterestBook {
        &self.open_interest
    }

    /// Replaces the open interest state with a saved copy.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] if `book` is malformed; the current state is then kept.
    pub fn restore_open_interest(&mut self, book: OpenInterestBook) -> Result<(), RiskError> {
        book.validate()?;
        self.open_interest = book;
        Ok(())
    }

    /// Sums what the orders on `instrument` would open, skipping the line `except`.
    fn resting_opening_lots(
        &self,
        instrument: InstrumentId,
        account: Option<AccountId>,
        except: Option<usize>,
    ) -> Option<u128> {
        let Some(mark) = self.get_mark(instrument) else {
            return Some(0);
        };
        let mut total = 0_u128;
        for head in [mark.clean_head_line, mark.dirty_head_line] {
            let mut cursor = head;
            while let Some(slot) = cursor {
                let line = &self.acct_lines[slot];
                cursor = line.next_in_inst;
                if except == Some(slot) || account.is_some_and(|a| a != line.account) {
                    continue;
                }
                let buys = line.resting_buys.checked_add(line.pending_buys)?;
                let sells = line.resting_sells.checked_add(line.pending_sells)?;
                let position = line.tracked_position.unwrap_or(0);
                total = total.checked_add(opening_lots(position, buys, sells))?;
            }
        }
        Some(total)
    }

    /// Checks the open interest limit for a candidate that adds `delta_buys` or `delta_sells` to its
    /// account line. An order that opens nothing always passes, whatever the state of the data.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn check_open_interest(
        &self,
        account: AccountId,
        order: &NewOrderInput,
        position: i64,
        line_slot: Option<usize>,
        delta_buys: u64,
        delta_sells: u64,
        now: TimestampNs,
    ) -> Result<(), RejectReason> {
        // Spot has no open interest.
        if self.open_interest.instruments.is_empty() || order.kind == InstrumentKind::Spot {
            return Ok(());
        }
        let Some(entry) = self.open_interest.find(order.instrument_id) else {
            return Ok(());
        };
        let overflow = RejectReason::ArithmeticOverflow;
        let (buys, sells) = line_slot
            .map_or(Some((0, 0)), |slot| {
                let line = &self.acct_lines[slot];
                Some((
                    line.resting_buys.checked_add(line.pending_buys)?,
                    line.resting_sells.checked_add(line.pending_sells)?,
                ))
            })
            .ok_or(overflow)?;
        let position = i128::from(position);
        let after = opening_lots(
            position,
            buys.checked_add(delta_buys).ok_or(overflow)?,
            sells.checked_add(delta_sells).ok_or(overflow)?,
        );
        if after <= opening_lots(position, buys, sells) {
            return Ok(());
        }

        let (scope, already_open, limit) = match entry.config.source {
            OpenInterestSource::ConservativeEstimate => {
                let data = entry
                    .market
                    .ok_or(RejectReason::OpenInterestDataUnavailable)?;
                check_data_time(data.timestamp, now, entry.config.max_data_age_ns)?;
                (None, data.open_interest, data.cap)
            }
            OpenInterestSource::AccountCapacity => {
                let data = entry
                    .account_data(account)
                    .ok_or(RejectReason::OpenInterestDataUnavailable)?;
                check_data_time(data.timestamp, now, entry.config.max_data_age_ns)?;
                (Some(account), 0, data.available)
            }
        };

        let used_lots = self
            .resting_opening_lots(order.instrument_id, scope, line_slot)
            .and_then(|v| v.checked_add(after))
            .and_then(|v| v.checked_add(entry.unconfirmed_lots(scope)?))
            .ok_or(overflow)?;
        let used = match entry.config.unit {
            OpenInterestUnit::Lots => used_lots,
            OpenInterestUnit::Notional => {
                if order.mark_price_ticks == 0 {
                    return Err(RejectReason::InvalidState);
                }
                used_lots
                    .checked_mul(order.mark_price_ticks)
                    .and_then(|v| v.checked_mul(order.lot_size))
                    .and_then(|v| v.checked_mul(order.contract_num))
                    .ok_or(overflow)?
                    .div_ceil(order.contract_den)
            }
        };
        if already_open.checked_add(used).ok_or(overflow)? > limit {
            return Err(RejectReason::OpenInterestCapExceeded);
        }
        Ok(())
    }

    /// Sets the time of the next fill applied through `on_fill`.
    pub(super) fn set_open_interest_fill_time(&mut self, time: Option<TimestampNs>) {
        self.open_interest.fill_time = time;
    }

    /// Moves the opening part of a fill from the resting reserve to the unconfirmed fills, and
    /// advances the tracked position of the line.
    pub(super) fn note_open_interest_fill(
        &mut self,
        line_slot: usize,
        kind: InstrumentKind,
        side: Side,
        filled_lots: u64,
    ) {
        if kind == InstrumentKind::Spot {
            return;
        }
        let line = &mut self.acct_lines[line_slot];
        let position = line.tracked_position.unwrap_or(0);
        let (buys, sells, signed) = match side {
            Side::Buy => (filled_lots, 0, i128::from(filled_lots)),
            Side::Sell => (0, filled_lots, -i128::from(filled_lots)),
        };
        let opened = opening_lots(position, buys, sells);
        line.tracked_position = Some(position.saturating_add(signed));
        let (account, instrument) = (line.account, line.instrument_id);
        let time = self.open_interest.fill_time;
        if opened > 0
            && let Some(entry) = self.open_interest.find_mut(instrument)
        {
            entry.record_fill(account, opened, time);
        }
    }
}
