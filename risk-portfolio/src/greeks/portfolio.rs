//! Portfolio Greeks aggregation and pre-trade sensitivity gating.

use std::collections::BTreeMap;

use risk_core::{RejectReason, RiskError, Side, UnderlyingId};
use rust_decimal::Decimal;

use super::types::{ExpiryBucket, GreeksPosition, GreeksTotals, UnitGreeks};

#[cfg(feature = "serde")]
pub(super) mod map_as_vec {
    use std::collections::BTreeMap;

    use serde::de::{SeqAccess, Visitor};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<K, V, S>(map: &BTreeMap<K, V>, serializer: S) -> Result<S::Ok, S::Error>
    where
        K: Serialize,
        V: Serialize,
        S: Serializer,
    {
        serializer.collect_seq(map.iter())
    }

    pub fn deserialize<'de, K, V, D>(deserializer: D) -> Result<BTreeMap<K, V>, D::Error>
    where
        K: Ord + Deserialize<'de>,
        V: Deserialize<'de>,
        D: Deserializer<'de>,
    {
        struct MapVecVisitor<K, V>(std::marker::PhantomData<(K, V)>);

        impl<'de, K, V> Visitor<'de> for MapVecVisitor<K, V>
        where
            K: Ord + Deserialize<'de>,
            V: Deserialize<'de>,
        {
            type Value = BTreeMap<K, V>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a sequence of (key, value) pairs")
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut map = BTreeMap::new();
                while let Some((k, v)) = seq.next_element()? {
                    map.insert(k, v);
                }
                Ok(map)
            }
        }

        deserializer.deserialize_seq(MapVecVisitor(std::marker::PhantomData))
    }
}

/// Absolute limits checked on portfolio-wide and expiry-bucketed Greeks.
///
/// A negative limit is invalid: every order that it applies to is rejected with
/// [`RejectReason::InvalidState`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct GreeksLimits {
    /// Maximum `|net_delta|`.
    pub max_abs_delta: Option<Decimal>,
    /// Maximum `|dollar_delta|`.
    pub max_abs_dollar_delta: Option<Decimal>,
    /// Maximum `|beta_weighted_dollar_delta|`.
    pub max_abs_beta_dollar_delta: Option<Decimal>,
    /// Maximum `|net_gamma|`.
    pub max_abs_gamma: Option<Decimal>,
    /// Maximum `|one_pct_dollar_gamma|`.
    pub max_abs_dollar_gamma: Option<Decimal>,
    /// Maximum `|vega|`.
    pub max_abs_vega: Option<Decimal>,
    /// Maximum `|theta|`.
    pub max_abs_theta: Option<Decimal>,
    /// Per-bucket `(|gamma|, |vega|)` ceilings.
    #[cfg_attr(feature = "serde", serde(with = "map_as_vec"))]
    pub bucket_limits: BTreeMap<ExpiryBucket, (Option<Decimal>, Option<Decimal>)>,
}

impl GreeksLimits {
    /// Checks the portfolio limits and the limits of `bucket`.
    fn has_negative_limit(&self, bucket: ExpiryBucket) -> bool {
        let (bucket_gamma, bucket_vega) =
            self.bucket_limits.get(&bucket).copied().unwrap_or_default();
        [
            self.max_abs_delta,
            self.max_abs_dollar_delta,
            self.max_abs_beta_dollar_delta,
            self.max_abs_gamma,
            self.max_abs_dollar_gamma,
            self.max_abs_vega,
            self.max_abs_theta,
            bucket_gamma,
            bucket_vega,
        ]
        .iter()
        .flatten()
        .any(|max| *max < Decimal::ZERO)
    }
}

/// Deterministic portfolio Greeks aggregator with O(1) incremental pre-trade gating.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PortfolioGreeks {
    /// Portfolio-wide totals across all underlyings & buckets.
    pub totals: GreeksTotals,
    /// Deterministic `BTreeMap` breakdown by `(UnderlyingId, ExpiryBucket)`.
    #[cfg_attr(feature = "serde", serde(with = "map_as_vec"))]
    pub by_underlying_bucket: BTreeMap<(UnderlyingId, ExpiryBucket), GreeksTotals>,
    /// Aggregated per-bucket totals across underlyings.
    #[cfg_attr(feature = "serde", serde(with = "map_as_vec"))]
    pub by_bucket: BTreeMap<ExpiryBucket, GreeksTotals>,
}

impl PortfolioGreeks {
    /// Builds aggregated portfolio Greeks deterministically in `(UnderlyingId, ExpiryBucket)` order.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] for non-positive multiplier/underlying price, or
    /// [`RiskError::ArithmeticOverflow`] on checked overflow.
    pub fn from_positions(positions: &[GreeksPosition]) -> Result<Self, RiskError> {
        let mut out = Self::default();
        for pos in positions {
            if pos.multiplier <= Decimal::ZERO || pos.underlying_price <= Decimal::ZERO {
                return Err(RiskError::InvalidInput(
                    "GreeksPosition requires positive multiplier and underlying_price",
                ));
            }
            let scale = pos
                .contracts
                .checked_mul(pos.multiplier)
                .ok_or(RiskError::ArithmeticOverflow)?;
            let delta =
                GreeksTotals::from_scaled(scale, pos.underlying_price, pos.beta, &pos.unit_greeks)?;
            out.apply_fill(pos.underlying_id, pos.bucket, delta)?;
        }
        Ok(out)
    }

    /// Applies an incremental fill/position Greeks delta to `totals`, `by_underlying_bucket`, and
    /// `by_bucket` atomically.
    ///
    /// # Errors
    /// Returns [`RiskError::ArithmeticOverflow`] if any aggregated sensitivity overflows (leaving
    /// `self` unchanged).
    pub fn apply_fill(
        &mut self,
        underlying: UnderlyingId,
        bucket: ExpiryBucket,
        delta: GreeksTotals,
    ) -> Result<(), RiskError> {
        let mut next_totals = self.totals;
        next_totals.checked_add_assign(&delta)?;

        let mut next_ub = self
            .by_underlying_bucket
            .get(&(underlying, bucket))
            .copied()
            .unwrap_or_default();
        next_ub.checked_add_assign(&delta)?;

        let mut next_b = self.by_bucket.get(&bucket).copied().unwrap_or_default();
        next_b.checked_add_assign(&delta)?;

        self.totals = next_totals;
        if let Some(entry) = self.by_underlying_bucket.get_mut(&(underlying, bucket)) {
            *entry = next_ub;
        } else {
            self.by_underlying_bucket
                .insert((underlying, bucket), next_ub);
        }
        if let Some(entry) = self.by_bucket.get_mut(&bucket) {
            *entry = next_b;
        } else {
            self.by_bucket.insert(bucket, next_b);
        }
        Ok(())
    }

    /// Evaluates a candidate order in `O(1)` against cached [`PortfolioGreeks`] and [`GreeksLimits`].
    ///
    /// Strictly Greek-reducing orders are permitted even when the current portfolio breaches a limit
    /// (every breached Greek magnitude shrinks strictly, ADR 0005 §1).
    ///
    /// # Errors
    /// Returns [`RejectReason::InvalidState`] (also when a limit that applies is negative),
    /// [`RejectReason::ArithmeticOverflow`], or [`RejectReason::GreeksLimitExceeded`].
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_with_greeks(
        &self,
        limits: &GreeksLimits,
        underlying_id: UnderlyingId,
        bucket: ExpiryBucket,
        side: Side,
        qty_contracts: Decimal,
        multiplier: Decimal,
        underlying_price: Decimal,
        beta: Decimal,
        unit_greeks: &UnitGreeks,
    ) -> Result<(), RejectReason> {
        let _ = underlying_id;
        if qty_contracts <= Decimal::ZERO
            || multiplier <= Decimal::ZERO
            || underlying_price <= Decimal::ZERO
            || limits.has_negative_limit(bucket)
        {
            return Err(RejectReason::InvalidState);
        }
        let signed_q = match side {
            Side::Buy => qty_contracts,
            Side::Sell => -qty_contracts,
        };
        let scale = signed_q
            .checked_mul(multiplier)
            .ok_or(RejectReason::ArithmeticOverflow)?;

        let delta = GreeksTotals::from_scaled(scale, underlying_price, beta, unit_greeks)
            .map_err(|_| RejectReason::ArithmeticOverflow)?;

        let mut next = self.totals;
        next.checked_add_assign(&delta)
            .map_err(|_| RejectReason::ArithmeticOverflow)?;

        let check_metric = |cur: Decimal, nxt: Decimal, lim: Option<Decimal>| -> bool {
            let Some(max) = lim else { return true };
            if nxt.abs() <= max {
                return true;
            }
            // Allow strictly risk-reducing delta on an already breached Greek.
            cur.abs() > max && nxt.abs() < cur.abs()
        };

        if !check_metric(self.totals.net_delta, next.net_delta, limits.max_abs_delta)
            || !check_metric(
                self.totals.dollar_delta,
                next.dollar_delta,
                limits.max_abs_dollar_delta,
            )
            || !check_metric(
                self.totals.beta_weighted_dollar_delta,
                next.beta_weighted_dollar_delta,
                limits.max_abs_beta_dollar_delta,
            )
            || !check_metric(self.totals.net_gamma, next.net_gamma, limits.max_abs_gamma)
            || !check_metric(
                self.totals.one_pct_dollar_gamma,
                next.one_pct_dollar_gamma,
                limits.max_abs_dollar_gamma,
            )
            || !check_metric(self.totals.vega, next.vega, limits.max_abs_vega)
            || !check_metric(self.totals.theta, next.theta, limits.max_abs_theta)
        {
            return Err(RejectReason::GreeksLimitExceeded);
        }

        if let Some(&(max_bg, max_bv)) = limits.bucket_limits.get(&bucket) {
            let cur_b = self.by_bucket.get(&bucket).copied().unwrap_or_default();
            let nxt_bg = cur_b
                .net_gamma
                .checked_add(delta.net_gamma)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let nxt_bv = cur_b
                .vega
                .checked_add(delta.vega)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            if !check_metric(cur_b.net_gamma, nxt_bg, max_bg)
                || !check_metric(cur_b.vega, nxt_bv, max_bv)
            {
                return Err(RejectReason::GreeksLimitExceeded);
            }
        }

        Ok(())
    }
}
