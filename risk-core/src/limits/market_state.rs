//! Reduce-only causes of a single market and the expiry of its rules.

use crate::types::{KillSwitchMode, RejectReason, TimestampNs};

/// Independent cause that puts one market in reduce-only.
///
/// The variants are declared in reporting order: when several causes are active, the reject
/// reason names the first one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ReduceOnlyCause {
    /// The trading session of the market is closed.
    SessionClosed,
    /// The venue announced a restriction, such as a delisting or a settlement.
    VenueNotice,
    /// The market rules known to the host have expired.
    ///
    /// Derived from the expiry and the timestamp of each call. It cannot be set or cleared by hand.
    RulesExpired,
    /// Any other cause owned by the host.
    HostDefined,
}

impl ReduceOnlyCause {
    /// Every cause, in reporting order.
    pub const ALL: [Self; 4] = [
        Self::SessionClosed,
        Self::VenueNotice,
        Self::RulesExpired,
        Self::HostDefined,
    ];

    /// Bit of this cause in [`ReduceOnlyCauses::bits`]. The values are stable.
    #[inline]
    #[must_use]
    pub const fn bit(self) -> u8 {
        match self {
            Self::SessionClosed => 1,
            Self::VenueNotice => 1 << 1,
            Self::RulesExpired => 1 << 2,
            Self::HostDefined => 1 << 3,
        }
    }

    /// Reject reason that names this cause.
    #[inline]
    #[must_use]
    pub const fn reject_reason(self) -> RejectReason {
        match self {
            Self::SessionClosed => RejectReason::ReduceOnlySessionClosed,
            Self::VenueNotice => RejectReason::ReduceOnlyVenueNotice,
            Self::RulesExpired => RejectReason::ReduceOnlyRulesExpired,
            Self::HostDefined => RejectReason::ReduceOnlyHostDefined,
        }
    }
}

/// Fixed set of [`ReduceOnlyCause`] bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "u8", into = "u8"))]
pub struct ReduceOnlyCauses(u8);

impl ReduceOnlyCauses {
    /// Set without causes.
    pub const EMPTY: Self = Self(0);

    const MASK: u8 = 0b1111;

    /// Builds a set from raw bits, or `None` when `bits` contains an unknown cause.
    #[inline]
    #[must_use]
    pub const fn from_bits(bits: u8) -> Option<Self> {
        if bits & !Self::MASK == 0 {
            Some(Self(bits))
        } else {
            None
        }
    }

    /// Raw bits, as defined by [`ReduceOnlyCause::bit`].
    #[inline]
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Returns `true` when no cause is active.
    #[inline]
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` when `cause` is in the set.
    #[inline]
    #[must_use]
    pub const fn contains(self, cause: ReduceOnlyCause) -> bool {
        self.0 & cause.bit() != 0
    }

    /// Returns the set with `cause` added.
    #[inline]
    #[must_use]
    pub const fn with(self, cause: ReduceOnlyCause) -> Self {
        Self(self.0 | cause.bit())
    }

    /// Returns the set with `cause` removed.
    #[inline]
    #[must_use]
    pub const fn without(self, cause: ReduceOnlyCause) -> Self {
        Self(self.0 & !cause.bit())
    }

    /// First cause in reporting order, or `None` when the set is empty.
    #[inline]
    #[must_use]
    pub fn first(self) -> Option<ReduceOnlyCause> {
        self.iter().next()
    }

    /// Iterates over the causes in reporting order.
    pub fn iter(self) -> impl Iterator<Item = ReduceOnlyCause> {
        ReduceOnlyCause::ALL
            .into_iter()
            .filter(move |cause| self.contains(*cause))
    }
}

impl From<ReduceOnlyCauses> for u8 {
    fn from(causes: ReduceOnlyCauses) -> Self {
        causes.0
    }
}

impl TryFrom<u8> for ReduceOnlyCauses {
    type Error = &'static str;

    fn try_from(bits: u8) -> Result<Self, Self::Error> {
        Self::from_bits(bits).ok_or("unknown reduce-only cause bits")
    }
}

/// Reduce-only state of one market: the causes set by the host and the expiry of its rules.
///
/// The expiry is kept as a timestamp and compared on every call, so a compiled rule never goes
/// stale when the time passes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MarketState {
    /// Causes set by the host.
    pub causes: ReduceOnlyCauses,
    /// Instant from which the market rules are expired (`now >= rules_expire_at`).
    pub rules_expire_at: Option<TimestampNs>,
}

impl MarketState {
    /// Returns `true` when there is neither a cause nor an expiry.
    #[inline]
    #[must_use]
    pub const fn is_clear(&self) -> bool {
        self.causes.is_empty() && self.rules_expire_at.is_none()
    }

    /// Causes active at `now`, including [`ReduceOnlyCause::RulesExpired`] from the expiry on.
    #[inline]
    #[must_use]
    pub const fn active_causes(&self, now: TimestampNs) -> ReduceOnlyCauses {
        match self.rules_expire_at {
            Some(expiry) if now.0 >= expiry.0 => self.causes.with(ReduceOnlyCause::RulesExpired),
            _ => self.causes,
        }
    }

    /// Mode that this state imposes at `now`: `ReduceOnly` while any cause is active.
    #[inline]
    #[must_use]
    pub const fn mode(&self, now: TimestampNs) -> KillSwitchMode {
        if self.active_causes(now).is_empty() {
            KillSwitchMode::Active
        } else {
            KillSwitchMode::ReduceOnly
        }
    }
}
