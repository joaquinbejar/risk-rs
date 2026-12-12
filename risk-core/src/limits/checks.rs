//! Price-band, freshness, notional, and account position-limit checks.

use crate::traits::AccountExposureView;
use crate::types::{
    AccountId, InstrumentId, NewOrderInput, ReferenceQuote, RejectReason, Side, TimestampNs,
};

const BPS_SCALE: u128 = 10_000;

/// Checks market-data freshness and fat-finger price bands using zero-division
/// `u128` cross-multiplication (**I8**, ADR 0004 §4).
///
/// # Errors
/// Returns [`RejectReason`] if market data is look-ahead, stale, invalid, or outside `band_bps`.
pub fn check_price_band_and_freshness(
    side: Side,
    limit_price_ticks: u128,
    quote: &ReferenceQuote,
    now: TimestampNs,
    max_md_age_ns: Option<u64>,
    band_bps: Option<u32>,
) -> Result<(), RejectReason> {
    if quote.timestamp.0 > now.0 {
        return Err(RejectReason::LookAheadMarketData);
    }
    if let Some(max_age) = max_md_age_ns
        && now.0 - quote.timestamp.0 > max_age
    {
        return Err(RejectReason::StaleMarketData);
    }
    let Some(band) = band_bps else {
        return Ok(());
    };
    if band >= 10_000 {
        return Err(RejectReason::InvalidState);
    }
    let ref_price = quote.mark_ticks.unwrap_or(quote.index_ticks);
    if ref_price == 0 {
        return Err(RejectReason::PriceBandExceeded);
    }
    let lhs = limit_price_ticks
        .checked_mul(BPS_SCALE)
        .ok_or(RejectReason::ArithmeticOverflow)?;
    let band_u128 = u128::from(band);
    match side {
        Side::Buy => {
            let max_allowed = ref_price
                .checked_mul(BPS_SCALE + band_u128)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            if lhs > max_allowed {
                return Err(RejectReason::PriceBandExceeded);
            }
        }
        Side::Sell => {
            let min_allowed = ref_price
                .checked_mul(BPS_SCALE - band_u128)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            if lhs < min_allowed {
                return Err(RejectReason::PriceBandExceeded);
            }
        }
    }
    Ok(())
}

/// Returns the effective price in ticks used for order and scope notional checks.
///
/// For sell orders, returns `max(order.limit_price_ticks, reference_or_mark_price_ticks)`
/// using `quote` reference price and `order.mark_price_ticks` so low-limit aggressive sells
/// cannot bypass notional caps.
#[inline]
#[must_use]
pub fn effective_order_notional_price(
    order: &NewOrderInput,
    quote: Option<&ReferenceQuote>,
) -> u128 {
    match order.side {
        Side::Buy => order.limit_price_ticks,
        Side::Sell => {
            let ref_ticks = quote
                .map_or(0, |q| q.mark_ticks.unwrap_or(q.index_ticks))
                .max(order.mark_price_ticks);
            order.limit_price_ticks.max(ref_ticks)
        }
    }
}

/// Computes order notional `(qty * price * lot_size * contract_num) / contract_den` (ceiling),
/// using `quote` reference price + `order.mark_price_ticks` as a floor for sell orders.
///
/// # Errors
/// Returns [`RejectReason::InvalidState`] if `contract_den == 0` or
/// [`RejectReason::ArithmeticOverflow`] on `u128` overflow.
#[inline]
pub fn compute_order_notional_with_ref(
    order: &NewOrderInput,
    quote: Option<&ReferenceQuote>,
) -> Result<u128, RejectReason> {
    if order.contract_den == 0 {
        return Err(RejectReason::InvalidState);
    }
    let price = effective_order_notional_price(order, quote);
    let num = u128::from(order.qty_lots)
        .checked_mul(price)
        .and_then(|v| v.checked_mul(order.lot_size))
        .and_then(|v| v.checked_mul(order.contract_num))
        .ok_or(RejectReason::ArithmeticOverflow)?;
    let q = num / order.contract_den;
    let r = num % order.contract_den;
    if r == 0 {
        Ok(q)
    } else {
        q.checked_add(1).ok_or(RejectReason::ArithmeticOverflow)
    }
}

/// Computes order notional `(qty * price * lot_size * contract_num) / contract_den` (ceiling),
/// flooring sell order price at `order.mark_price_ticks`.
///
/// # Errors
/// Returns [`RejectReason::InvalidState`] if `contract_den == 0` or
/// [`RejectReason::ArithmeticOverflow`] on `u128` overflow.
#[inline]
pub fn compute_order_notional(order: &NewOrderInput) -> Result<u128, RejectReason> {
    compute_order_notional_with_ref(order, None)
}

/// Convenience helper evaluating `max_position_abs` directly against [`AccountExposureView`].
///
/// # Errors
/// Returns [`RejectReason::InvalidState`] on host lookup error, [`RejectReason::ArithmeticOverflow`]
/// on overflow, or [`RejectReason::PositionLimitExceeded`] when the limit is breached.
#[inline]
pub fn check_account_position_limit(
    view: &dyn AccountExposureView,
    account: AccountId,
    instrument: InstrumentId,
    side: Side,
    qty_lots: u64,
    max_position_abs: i128,
) -> Result<(), RejectReason> {
    let cur = view
        .position_lots(account, instrument)
        .map_err(|_| RejectReason::InvalidState)?;
    let delta = match side {
        Side::Buy => i128::from(qty_lots),
        Side::Sell => -i128::from(qty_lots),
    };
    let next = i128::from(cur)
        .checked_add(delta)
        .ok_or(RejectReason::ArithmeticOverflow)?;
    if max_position_abs < 0 || next.unsigned_abs() > max_position_abs.unsigned_abs() {
        return Err(RejectReason::PositionLimitExceeded);
    }
    Ok(())
}
