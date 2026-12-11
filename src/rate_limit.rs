//! Deterministic, allocation-free rate limiters and Order-to-Trade Ratio (OTR)
//! controls (ADR 0004 §3).
//!
//! All limiters use caller-supplied [`TimestampNs`], zero wall clocks, zero division
//! on token-bucket refills, and treat backward timestamps (`now < last`) safely
//! without resetting windows or refilling tokens.

use crate::types::{RiskError, TimestampNs};

const TOKEN_SCALE: u128 = 1_000_000_000;
const NS_PER_SEC: u128 = 1_000_000_000;

/// Fixed-capacity circular ring sliding-window rate limiter (`O(1)` amortized,
/// zero heap allocation on `check_and_record`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RingSlidingWindow {
    ring: Vec<TimestampNs>,
    head: usize,
    count: usize,
    capacity: usize,
    window_ns: u64,
    last_ts: TimestampNs,
    exempt_cancels: bool,
}

impl RingSlidingWindow {
    /// Allocates a fixed-capacity ring buffer once at setup.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] when `max_commands == 0` or `window_ns == 0`.
    pub fn new(
        max_commands: usize,
        window_ns: u64,
        exempt_cancels: bool,
    ) -> Result<Self, RiskError> {
        if max_commands == 0 || window_ns == 0 {
            return Err(RiskError::InvalidConfig(
                "ring rate limit requires max_commands > 0 and window_ns > 0",
            ));
        }
        Ok(Self {
            ring: vec![TimestampNs(0); max_commands],
            head: 0,
            count: 0,
            capacity: max_commands,
            window_ns,
            last_ts: TimestampNs(0),
            exempt_cancels,
        })
    }

    fn evict_expired(&mut self, effective_now: u64) {
        while self.count > 0 {
            let oldest = self.ring[self.head].0;
            if oldest
                .checked_add(self.window_ns)
                .is_some_and(|exp| exp <= effective_now)
            {
                self.head = (self.head + 1) % self.capacity;
                self.count -= 1;
            } else {
                break;
            }
        }
    }

    /// Evaluates whether a command at `now` is permitted and records it if so.
    ///
    /// Backward timestamps (`now < last_ts`) clamp to `last_ts` so expired entries are
    /// not falsely kept or evicted and windows never reset.
    pub fn check_and_record(&mut self, now: TimestampNs, is_cancel: bool) -> bool {
        if is_cancel && self.exempt_cancels {
            return true;
        }
        let effective_now = now.0.max(self.last_ts.0);
        self.last_ts = TimestampNs(effective_now);
        self.evict_expired(effective_now);
        if self.count >= self.capacity {
            return false;
        }
        let tail = (self.head + self.count) % self.capacity;
        self.ring[tail] = TimestampNs(effective_now);
        self.count += 1;
        true
    }

    /// Number of commands currently within the active sliding window.
    #[must_use]
    pub const fn current_count(&self) -> usize {
        self.count
    }
}

/// Fixed-bucket sliding window counter for high-volume thresholds (e.g. `100_000`
/// commands/min) bounding memory to `O(buckets)` with `O(1)` amortized checks and
/// zero hot-path allocations.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BucketedSlidingWindow {
    buckets: Vec<u64>,
    bucket_epochs: Vec<u64>,
    bucket_width_ns: u64,
    num_buckets: usize,
    max_commands: u64,
    total: u64,
    last_epoch: u64,
    counted_from_epoch: u64,
    last_ts: TimestampNs,
    exempt_cancels: bool,
}

impl BucketedSlidingWindow {
    /// Creates a fixed-bucket sliding window covering at least `window_ns` nanoseconds
    /// using `bucket_width_ns = window_ns.div_ceil(num_buckets as u64)` and
    /// `num_buckets + 1` epoch slots (`cur_epoch.saturating_sub(num_buckets)..=cur_epoch`)
    /// so the active span is always `>= window_ns` regardless of intra-bucket phase.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] when `max_commands == 0`, `num_buckets == 0`, or
    /// `window_ns < num_buckets as u64`.
    pub fn new(
        max_commands: u64,
        window_ns: u64,
        num_buckets: usize,
        exempt_cancels: bool,
    ) -> Result<Self, RiskError> {
        let nb_u64 = u64::try_from(num_buckets).map_err(|_| RiskError::ArithmeticOverflow)?;
        if max_commands == 0 || num_buckets == 0 || window_ns < nb_u64 {
            return Err(RiskError::InvalidConfig(
                "bucketed rate limit requires positive capacity, buckets, and window_ns >= buckets",
            ));
        }
        let slot_count = num_buckets
            .checked_add(1)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let bucket_width_ns = window_ns.div_ceil(nb_u64);
        Ok(Self {
            buckets: vec![0; slot_count],
            bucket_epochs: vec![0; slot_count],
            bucket_width_ns,
            num_buckets,
            max_commands,
            total: 0,
            last_epoch: 0,
            counted_from_epoch: 0,
            last_ts: TimestampNs(0),
            exempt_cancels,
        })
    }

    /// Checks and records one command in `O(1)` amortized time with zero allocations.
    pub fn check_and_record(&mut self, now: TimestampNs, is_cancel: bool) -> bool {
        if is_cancel && self.exempt_cancels {
            return true;
        }
        let effective_now = now.0.max(self.last_ts.0);
        self.last_ts = TimestampNs(effective_now);

        let cur_epoch = effective_now / self.bucket_width_ns;
        let nb_u64 = self.num_buckets as u64;
        let slot_count_u64 = self.buckets.len() as u64;
        if cur_epoch > self.last_epoch {
            let cur_min = cur_epoch.saturating_sub(nb_u64);
            if self.total == 0 || cur_min > self.last_epoch {
                self.total = 0;
                self.counted_from_epoch = cur_min;
            } else if cur_min > self.counted_from_epoch {
                for epoch in self.counted_from_epoch..cur_min {
                    let slot = usize::try_from(epoch % slot_count_u64).unwrap_or(0);
                    if self.buckets[slot] > 0 && self.bucket_epochs[slot] == epoch {
                        self.total -= self.buckets[slot];
                        self.buckets[slot] = 0;
                    }
                }
                self.counted_from_epoch = cur_min;
            }
            self.last_epoch = cur_epoch;
        }

        if self.total >= self.max_commands {
            return false;
        }

        let slot = usize::try_from(cur_epoch % slot_count_u64).unwrap_or(0);
        if self.bucket_epochs[slot] != cur_epoch {
            self.bucket_epochs[slot] = cur_epoch;
            self.buckets[slot] = 0;
        }
        self.buckets[slot] = self.buckets[slot].saturating_add(1);
        self.total = self.total.saturating_add(1);
        true
    }
}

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

/// Regulatory Order-to-Trade Ratio (OTR) state & check (ADR 0004 §3.3).
///
/// Rejects new non-exempt orders when `order_messages > free_allowance + max_ratio * max(1, fills)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct OtrConfig {
    /// Free order-message allowance before ratio binds.
    pub free_allowance: u64,
    /// Maximum allowed order messages per fill (`>= 1`).
    pub max_ratio: u64,
    /// Exempt strictly risk-reducing orders in addition to cancels.
    pub exempt_reduce_only: bool,
}

/// Evaluates whether a new order respects the OTR cap given current counts.
#[inline]
#[must_use]
pub fn check_otr(
    order_messages: u64,
    fills: u64,
    cfg: &OtrConfig,
    is_cancel: bool,
    is_reduce_only: bool,
) -> bool {
    if is_cancel || (cfg.exempt_reduce_only && is_reduce_only) {
        return true;
    }
    let fill_base = fills.max(1);
    let max_allowed = cfg
        .free_allowance
        .saturating_add(fill_base.saturating_mul(cfg.max_ratio));
    order_messages.saturating_add(1) <= max_allowed
}
