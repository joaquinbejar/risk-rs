//! Ring-buffer and bucketed sliding-window rate limiters.

use crate::types::{RiskError, TimestampNs};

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
