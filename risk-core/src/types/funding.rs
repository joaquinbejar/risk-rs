//! Funding rate, limits and payments of perpetual positions.

use super::enums::Side;
use super::error::RiskError;
use super::ids::TimestampNs;
use super::orders::TimedPrice;

const fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

/// Funding rate of one payment as an exact signed fraction, always in lowest terms.
///
/// With a positive rate longs pay and shorts receive. With a negative rate it is the opposite.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "RawFundingRate"))]
pub struct FundingRate {
    num: i64,
    den: u64,
}

impl FundingRate {
    /// Builds the rate `num / den` and reduces it to lowest terms. For example, `1 / 80_000`
    /// is 0.125 basis points.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] if `den` is zero.
    pub const fn new(num: i64, den: u64) -> Result<Self, RiskError> {
        if den == 0 {
            return Err(RiskError::InvalidConfig(
                "funding rate denominator must be positive",
            ));
        }
        let g = gcd(num.unsigned_abs(), den);
        Ok(Self {
            num: (num as i128 / g as i128) as i64,
            den: den / g,
        })
    }

    /// Signed numerator in lowest terms.
    #[must_use]
    pub const fn num(self) -> i64 {
        self.num
    }

    /// Denominator in lowest terms (always positive).
    #[must_use]
    pub const fn den(self) -> u64 {
        self.den
    }

    /// Returns `true` if a position opened by `side` pays this rate.
    #[inline]
    #[must_use]
    pub const fn is_paid_by(self, side: Side) -> bool {
        match side {
            Side::Buy => self.num > 0,
            Side::Sell => self.num < 0,
        }
    }

    /// Returns `true` if `|self| >= |limit|`, compared exactly.
    #[inline]
    #[must_use]
    pub const fn reaches(self, limit: Self) -> bool {
        self.num.unsigned_abs() as u128 * limit.den as u128
            >= limit.num.unsigned_abs() as u128 * self.den as u128
    }
}

/// Unvalidated wire form of a funding rate.
#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
struct RawFundingRate {
    num: i64,
    den: u64,
}

#[cfg(feature = "serde")]
impl TryFrom<RawFundingRate> for FundingRate {
    type Error = RiskError;

    fn try_from(raw: RawFundingRate) -> Result<Self, RiskError> {
        Self::new(raw.num, raw.den)
    }
}

/// How the payments of a position are added for its limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum FundingPaidMode {
    /// Funding paid less funding received.
    #[default]
    Net,
    /// Funding paid, without deducting what was received.
    Gross,
}

/// Limit on the funding paid by a position since it was opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FundingPaidLimit {
    /// How the payments are added.
    pub mode: FundingPaidMode,
    /// Amount, in cash quanta of the pool of the instrument, at which the limit is reached.
    pub max_quanta: u128,
}

/// Funding reserve and limits of an instrument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FundingConfig {
    /// Number of payments that the reserve covers, from [`FundingData::next_payment`]. With
    /// `0` there is no reserve.
    pub reserve_payments: u32,
    /// Time between two payments in nanoseconds (`> 0` with a reserve).
    pub payment_interval_ns: u64,
    /// Rate (`> 0`) at which no more exposure is accepted on the side that pays it.
    pub max_rate: Option<FundingRate>,
    /// Limit on the funding paid by each position.
    pub max_paid: Option<FundingPaidLimit>,
    /// Maximum age of the rate in nanoseconds, for the reserve and for `max_rate`.
    pub max_rate_age_ns: u64,
    /// Maximum age of the index price in nanoseconds, for the reserve.
    pub max_index_age_ns: u64,
}

impl FundingConfig {
    /// Validates the interval and the limits.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] if there is a reserve with a zero interval, or a limit
    /// that is not positive.
    pub const fn validate(&self) -> Result<(), RiskError> {
        if self.reserve_payments > 0 && self.payment_interval_ns == 0 {
            return Err(RiskError::InvalidConfig(
                "a funding reserve needs a positive payment interval",
            ));
        }
        if let Some(rate) = self.max_rate
            && rate.num <= 0
        {
            return Err(RiskError::InvalidConfig(
                "maximum funding rate must be positive",
            ));
        }
        if let Some(limit) = self.max_paid
            && limit.max_quanta == 0
        {
            return Err(RiskError::InvalidConfig(
                "maximum funding paid must be positive",
            ));
        }
        Ok(())
    }
}

/// Current funding rate of an instrument and the prices that it applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FundingData {
    /// Expected rate of each payment.
    pub rate: FundingRate,
    /// Time of the rate.
    pub timestamp: TimestampNs,
    /// Time of the first payment that the reserve covers. Move it forward only after reporting
    /// the payments before it.
    pub next_payment: TimestampNs,
    /// Index price, which gives the notional that pays. It is not the mark price.
    pub index_price: TimedPrice,
}

/// One funding payment of a position, already applied to the balance by the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FundingPayment {
    /// Identifier, which increases with each payment of the position.
    pub id: u64,
    /// Scheduled time of the payment.
    pub timestamp: TimestampNs,
    /// Signed position that paid or received (not zero).
    pub position_lots: i64,
    /// Amount in cash quanta of the pool: positive when paid, negative when received.
    pub amount_quanta: i128,
}

/// Funding of a position since it was opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FundingPaid {
    /// Sum of the payments made, in cash quanta of the pool.
    pub paid_quanta: u128,
    /// Sum of the payments received, in cash quanta of the pool.
    pub received_quanta: u128,
    /// Identifier of the last payment counted.
    pub last_payment_id: Option<u64>,
}

impl FundingPaid {
    /// Returns `true` when the funding paid has reached `limit`.
    #[inline]
    #[must_use]
    pub const fn reaches(&self, limit: FundingPaidLimit) -> bool {
        let paid = match limit.mode {
            FundingPaidMode::Gross => self.paid_quanta,
            FundingPaidMode::Net => self.paid_quanta.saturating_sub(self.received_quanta),
        };
        paid >= limit.max_quanta
    }
}
