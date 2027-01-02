//! Collateral pools: independent margin buckets inside one account.

use super::ids::AssetId;

/// Identifier of a collateral pool inside an account.
///
/// Positions, resting orders, reserves and collateral of one pool never back another pool. The
/// same identifier is used by every account: the pool of an order is `(account, PoolId)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PoolId(pub u64);

impl PoolId {
    /// Pool used by hosts that keep a single collateral figure per account.
    pub const DEFAULT: Self = Self(0);

    /// Returns `true` for [`PoolId::DEFAULT`].
    #[inline]
    #[must_use]
    pub const fn is_default(self) -> bool {
        self.0 == 0
    }
}

impl From<u64> for PoolId {
    #[inline]
    fn from(value: u64) -> Self {
        Self(value)
    }
}

impl From<u32> for PoolId {
    #[inline]
    fn from(value: u32) -> Self {
        Self(u64::from(value))
    }
}

/// A collateral pool: its identifier, the asset it is funded with, and its cash quantum.
///
/// Amounts of two pools can be added only when both `asset` and `cash_quantum` are equal
/// ([`CollateralPool::same_unit`]), or through a host supplied [`PoolValuation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CollateralPool {
    /// Pool identifier.
    pub id: PoolId,
    /// Collateral asset of the pool.
    pub asset: AssetId,
    /// Minimum cash quantum unit of the pool (`>= 1`).
    pub cash_quantum: u128,
}

impl Default for CollateralPool {
    fn default() -> Self {
        Self {
            id: PoolId::DEFAULT,
            asset: AssetId(0),
            cash_quantum: 1,
        }
    }
}

impl CollateralPool {
    /// Returns `true` when amounts of both pools are expressed in the same asset and quantum.
    #[inline]
    #[must_use]
    pub const fn same_unit(&self, other: &Self) -> bool {
        self.asset.0 == other.asset.0 && self.cash_quantum == other.cash_quantum
    }
}

/// Host supplied value of one cash unit of a pool, in cash units of the default pool.
///
/// Notionals are converted as `amount * numerator / denominator`, rounded up once. The crate
/// holds no exchange rates and does not age this value: the host replaces or removes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PoolValuation {
    /// Numerator (`>= 1`).
    pub numerator: u128,
    /// Denominator (`>= 1`).
    pub denominator: u128,
}
