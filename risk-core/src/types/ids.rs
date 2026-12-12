//! Strongly typed identifiers and hierarchical scope keys.

/// Logical monotonic timestamp in nanoseconds supplied by the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TimestampNs(pub u64);

macro_rules! id_newtype {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
        #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
        pub struct $name(pub u64);

        impl From<u64> for $name {
            #[inline]
            fn from(value: u64) -> Self {
                Self(value)
            }
        }

        impl From<u32> for $name {
            #[inline]
            fn from(value: u32) -> Self {
                Self(u64::from(value))
            }
        }
    };
}

id_newtype!(
    /// Unique account identifier.
    AccountId
);
id_newtype!(
    /// Unique tradable instrument identifier.
    InstrumentId
);
id_newtype!(
    /// Unique order identifier.
    OrderId
);
id_newtype!(
    /// Unique strategy or sub-book identifier.
    StrategyId
);
id_newtype!(
    /// Unique underlying asset/index identifier.
    UnderlyingId
);
id_newtype!(
    /// Unique venue or matching-engine identifier.
    VenueId
);
id_newtype!(
    /// Unique collateral or settlement asset identifier.
    AssetId
);

/// Hierarchical scope key ordered from broadest (`Global`) to narrowest (`Instrument`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ScopeKey {
    /// Venue-wide global scope.
    Global,
    /// Specific trading venue.
    Venue(VenueId),
    /// Specific trading account.
    Account(AccountId),
    /// Specific strategy/desk sub-account.
    Strategy(StrategyId),
    /// Specific underlying asset family.
    Underlying(UnderlyingId),
    /// Specific tradable instrument.
    Instrument(InstrumentId),
}
