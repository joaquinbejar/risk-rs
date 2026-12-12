//! Regulatory Order-to-Trade Ratio (OTR) configuration and check.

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
