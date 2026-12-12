//! Path-independent zero-division scaled integer token bucket.

use crate::types::{RiskError, TimestampNs};

const TOKEN_SCALE: u128 = 1_000_000_000;
const NS_PER_SEC: u128 = 1_000_000_000;

/// Path-independent scaled integer token bucket (ADR 0004 §3.2).
///
/// Stores tokens in units of `10^-9` tokens so `refill_per_sec` nanoseconds advances
/// by `dt * rate_per_sec` with **zero integer division**. Refilling across arbitrary
/// sub-steps produces the identical token balance as a single step of total `dt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ScaledTokenBucket {
    scaled_tokens: u128,
    capacity_scaled: u128,
    rate_per_sec: u128,
    last_ts: TimestampNs,
    exempt_cancels: bool,
}

impl ScaledTokenBucket {
    /// Creates a full token bucket with capacity `capacity` tokens refilling at
    /// `rate_per_sec` tokens per second.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] when `capacity == 0` or `rate_per_sec == 0`,
    /// or [`RiskError::ArithmeticOverflow`] when scaled capacity overflows `u128`.
    pub fn new(
        capacity: u64,
        rate_per_sec: u64,
        initial_ts: TimestampNs,
        exempt_cancels: bool,
    ) -> Result<Self, RiskError> {
        if capacity == 0 || rate_per_sec == 0 {
            return Err(RiskError::InvalidConfig(
                "token bucket capacity and rate_per_sec must be positive",
            ));
        }
        let capacity_scaled = u128::from(capacity)
            .checked_mul(TOKEN_SCALE)
            .ok_or(RiskError::ArithmeticOverflow)?;
        // Note: TOKEN_SCALE == NS_PER_SEC == 10^9, so adding `dt_ns * rate_per_sec` adds
        // `(dt_ns / 10^9) * rate_per_sec * TOKEN_SCALE` with zero integer division.
        let _ = NS_PER_SEC;
        Ok(Self {
            scaled_tokens: capacity_scaled,
            capacity_scaled,
            rate_per_sec: u128::from(rate_per_sec),
            last_ts: initial_ts,
            exempt_cancels,
        })
    }

    /// Refills scaled tokens deterministically without division.
    ///
    /// Backward timestamps (`now < last_ts`) execute `dt = now.saturating_sub(last_ts) == 0`.
    ///
    /// # Errors
    /// Returns [`RiskError::ArithmeticOverflow`] if `dt * rate_per_sec` overflows `u128`.
    pub fn refill(&mut self, now: TimestampNs) -> Result<(), RiskError> {
        let dt = u128::from(now.0.saturating_sub(self.last_ts.0));
        if now.0 > self.last_ts.0 {
            self.last_ts = now;
        }
        if dt == 0 {
            return Ok(());
        }
        let added = dt
            .checked_mul(self.rate_per_sec)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let next = self.scaled_tokens.saturating_add(added);
        self.scaled_tokens = if next > self.capacity_scaled {
            self.capacity_scaled
        } else {
            next
        };
        Ok(())
    }

    /// Attempts to consume `cost` tokens at timestamp `now`.
    ///
    /// # Errors
    /// Propagates [`RiskError::ArithmeticOverflow`] from [`Self::refill`] or scaling.
    pub fn try_consume(
        &mut self,
        now: TimestampNs,
        cost: u64,
        is_cancel: bool,
    ) -> Result<bool, RiskError> {
        self.refill(now)?;
        if is_cancel && self.exempt_cancels {
            return Ok(true);
        }
        let cost_scaled = u128::from(cost)
            .checked_mul(TOKEN_SCALE)
            .ok_or(RiskError::ArithmeticOverflow)?;
        if self.scaled_tokens < cost_scaled {
            return Ok(false);
        }
        self.scaled_tokens -= cost_scaled;
        Ok(true)
    }

    /// Returns exact current scaled token balance (in `10^-9` token units).
    #[must_use]
    pub const fn scaled_tokens(&self) -> u128 {
        self.scaled_tokens
    }

    /// Returns whole integer available tokens (`floor`).
    #[must_use]
    pub const fn whole_tokens(&self) -> u64 {
        (self.scaled_tokens / TOKEN_SCALE) as u64
    }
}
