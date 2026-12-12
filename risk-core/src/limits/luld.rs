//! Limit-Up / Limit-Down (LULD) volatility circuit breaker.

use crate::types::{RejectReason, RiskError, TimestampNs};

const BPS_SCALE: u128 = 10_000;

/// Limit-Up / Limit-Down (LULD) volatility circuit breaker using checked `u128`
/// cross-multiplication with zero division (ADR 0004 §4.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LuldBreaker {
    /// Deviation threshold in basis points (`< 10_000`).
    threshold_bps: u32,
    /// Anchor rolling window in nanoseconds.
    window_ns: u64,
    /// Cooldown halt duration in nanoseconds after tripping.
    cooldown_ns: u64,
    anchor_price_ticks: u128,
    anchor_ts: TimestampNs,
    cooldown_until: Option<TimestampNs>,
}

impl LuldBreaker {
    /// Creates an initialized LULD breaker with anchor `initial_price_ticks`.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] when `threshold_bps >= 10_000` or
    /// `initial_price_ticks == 0` or `window_ns == 0`.
    pub const fn new(
        threshold_bps: u32,
        window_ns: u64,
        cooldown_ns: u64,
        initial_price_ticks: u128,
        now: TimestampNs,
    ) -> Result<Self, RiskError> {
        if threshold_bps >= 10_000 || initial_price_ticks == 0 || window_ns == 0 {
            return Err(RiskError::InvalidConfig(
                "LULD breaker requires 0 <= threshold_bps < 10_000, window_ns > 0, and anchor > 0",
            ));
        }
        Ok(Self {
            threshold_bps,
            window_ns,
            cooldown_ns,
            anchor_price_ticks: initial_price_ticks,
            anchor_ts: now,
            cooldown_until: None,
        })
    }

    /// Returns `true` if currently inside a LULD cooldown halt at `now`.
    #[inline]
    #[must_use]
    pub const fn is_halted(&self, now: TimestampNs) -> bool {
        match self.cooldown_until {
            Some(until) => now.0 < until.0,
            None => false,
        }
    }

    /// Evaluates a new reference price tick and updates rolling anchor or trips cooldown.
    ///
    /// # Errors
    /// Returns [`RejectReason::CircuitBreakerTripped`] or [`RejectReason::ArithmeticOverflow`].
    pub fn observe_price(
        &mut self,
        price_ticks: u128,
        now: TimestampNs,
    ) -> Result<(), RejectReason> {
        if self.is_halted(now) {
            return Err(RejectReason::CircuitBreakerTripped);
        }
        if price_ticks == 0 {
            return Err(RejectReason::CircuitBreakerTripped);
        }
        // Reset rolling window anchor once cooldown expired or window elapsed forward.
        let elapsed = now.0.saturating_sub(self.anchor_ts.0);
        if self.cooldown_until.is_some_and(|until| now.0 >= until.0) || elapsed >= self.window_ns {
            self.cooldown_until = None;
            self.anchor_price_ticks = price_ticks;
            self.anchor_ts = now;
            return Ok(());
        }

        let diff = price_ticks.abs_diff(self.anchor_price_ticks);
        let lhs = diff
            .checked_mul(BPS_SCALE)
            .ok_or(RejectReason::ArithmeticOverflow)?;
        let rhs = self
            .anchor_price_ticks
            .checked_mul(u128::from(self.threshold_bps))
            .ok_or(RejectReason::ArithmeticOverflow)?;
        if lhs > rhs {
            let until = now.0.saturating_add(self.cooldown_ns);
            self.cooldown_until = Some(TimestampNs(until));
            return Err(RejectReason::CircuitBreakerTripped);
        }
        Ok(())
    }
}
