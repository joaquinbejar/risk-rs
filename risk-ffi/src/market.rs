//! C11 FFI bindings for per-market reduce-only causes, rule expiry, and the query of the resting
//! orders that add exposure.

#![allow(non_camel_case_types)]

use risk_core::prelude::*;

use crate::admission::risk_admission_gate_t;
use crate::error::{
    RISK_STATUS_INVALID_ALIGNMENT, RISK_STATUS_INVALID_ENUM, RISK_STATUS_NULL_POINTER,
    record_risk_error, risk_status_t,
};
use crate::guard::{decode_slice, guard_call, guard_mut, guard_ref, validate_out_ptr};
use crate::hierarchical::risk_hierarchical_gate_t;
use crate::types::{RISK_SIDE_BUY, RISK_SIDE_SELL, decode_bool, risk_side_t};

/// Bit of one reduce-only cause, or the OR of several (`uint32_t`).
pub type risk_reduce_only_cause_t = u32;
/// The trading session of the market is closed (`ReduceOnlyCause::SessionClosed`).
pub const RISK_REDUCE_ONLY_CAUSE_SESSION_CLOSED: risk_reduce_only_cause_t = 1;
/// The venue announced a restriction (`ReduceOnlyCause::VenueNotice`).
pub const RISK_REDUCE_ONLY_CAUSE_VENUE_NOTICE: risk_reduce_only_cause_t = 2;
/// The market rules have expired (`ReduceOnlyCause::RulesExpired`, read only).
pub const RISK_REDUCE_ONLY_CAUSE_RULES_EXPIRED: risk_reduce_only_cause_t = 4;
/// Any other cause owned by the host (`ReduceOnlyCause::HostDefined`).
pub const RISK_REDUCE_ONLY_CAUSE_HOST_DEFINED: risk_reduce_only_cause_t = 8;

/// Signed position of one account, for `risk_admission_gate_exposure_adding_orders`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_account_position_t {
    /// Account ID.
    pub account_id: u64,
    /// Signed position in lots on the queried instrument.
    pub position_lots: i64,
}

/// Resting order that adds exposure.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_exposure_adding_order_t {
    /// Order ID.
    pub order_id: u64,
    /// Account that owns the order.
    pub account_id: u64,
    /// Lots still open.
    pub remaining_lots: u64,
    /// Order side.
    pub side: risk_side_t,
    /// `1` when a cancel was already sent and is not confirmed yet.
    pub pending_cancel: u8,
    /// Explicit zero padding.
    pub _pad: [u8; 3],
}

fn decode_cause(cause: risk_reduce_only_cause_t) -> Result<ReduceOnlyCause, risk_status_t> {
    ReduceOnlyCause::ALL
        .into_iter()
        .find(|c| u32::from(c.bit()) == cause)
        .ok_or(RISK_STATUS_INVALID_ENUM)
}

fn set_cause(
    gate: &mut HierarchicalGate,
    instrument_id: u64,
    cause: risk_reduce_only_cause_t,
    active: u8,
) -> Result<(), risk_status_t> {
    let cause = decode_cause(cause)?;
    let instrument = InstrumentId(instrument_id);
    let result = if decode_bool(active)? {
        gate.set_reduce_only_cause(instrument, cause)
    } else {
        gate.clear_reduce_only_cause(instrument, cause)
    };
    result.map(|_| ()).map_err(|e| record_risk_error(&e))
}

/// Positions of the queried instrument by account. A missing or repeated account is an error.
struct AccountPositions<'a>(&'a [risk_account_position_t]);

impl AccountExposureView for AccountPositions<'_> {
    fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Err(RiskError::InvalidInput("only positions are available"))
    }

    fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Err(RiskError::InvalidInput("only positions are available"))
    }

    fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
        Err(RiskError::InvalidInput("only positions are available"))
    }

    fn position_lots(&self, account: AccountId, _: InstrumentId) -> Result<i64, RiskError> {
        let mut found = self.0.iter().filter(|p| p.account_id == account.0);
        match (found.next(), found.next()) {
            (Some(p), None) => Ok(p.position_lots),
            (Some(_), Some(_)) => Err(RiskError::InvalidInput("repeated account in positions")),
            (None, _) => Err(RiskError::InvalidInput(
                "positions must cover every account with resting orders",
            )),
        }
    }

    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Err(RiskError::InvalidInput("only positions are available"))
    }

    fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> {
        Err(RiskError::InvalidInput("only positions are available"))
    }
}

/// Activates (`active = 1`) or clears (`active = 0`) one reduce-only cause of a market.
///
/// Other causes and the kill switch are not touched. `RISK_REDUCE_ONLY_CAUSE_RULES_EXPIRED` is
/// derived from the expiry and returns `RISK_STATUS_INVALID_INPUT`.
///
/// # Safety
/// `gate` must be a valid non-null handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_hierarchical_gate_set_reduce_only_cause(
    gate: *mut risk_hierarchical_gate_t,
    instrument_id: u64,
    cause: risk_reduce_only_cause_t,
    active: u8,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        set_cause(&mut g.inner, instrument_id, cause, active)
    })
}

/// Sets when the rules of a market expire (`has_expiry = 1`), or removes the expiry
/// (`has_expiry = 0`).
///
/// From `expires_at_ns` on the market is in reduce-only, without any other call.
///
/// # Safety
/// `gate` must be a valid non-null handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_hierarchical_gate_set_market_rules_expiry(
    gate: *mut risk_hierarchical_gate_t,
    instrument_id: u64,
    has_expiry: u8,
    expires_at_ns: u64,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        let expiry = decode_bool(has_expiry)?.then_some(TimestampNs(expires_at_ns));
        g.inner
            .set_market_rules_expiry(InstrumentId(instrument_id), expiry);
        Ok(())
    })
}

/// Writes the OR of every `RISK_REDUCE_ONLY_CAUSE_*` active on a market at `now_ns`.
///
/// # Safety
/// `gate` and `out_causes` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_hierarchical_gate_reduce_only_causes(
    gate: *const risk_hierarchical_gate_t,
    instrument_id: u64,
    now_ns: u64,
    out_causes: *mut risk_reduce_only_cause_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle.
    let g = unsafe { &*gate };
    guard_ref(g.poisoned, || {
        // SAFETY: Caller guarantees `out_causes` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_causes)? };
        *out_ref = u32::from(
            g.inner
                .reduce_only_causes(InstrumentId(instrument_id), TimestampNs(now_ns))
                .bits(),
        );
        Ok(())
    })
}

/// Activates (`active = 1`) or clears (`active = 0`) one reduce-only cause of a market.
///
/// Other causes and the kill switch are not touched. `RISK_REDUCE_ONLY_CAUSE_RULES_EXPIRED` is
/// derived from the expiry and returns `RISK_STATUS_INVALID_INPUT`.
///
/// # Safety
/// `gate` must be a valid non-null handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_set_reduce_only_cause(
    gate: *mut risk_admission_gate_t,
    instrument_id: u64,
    cause: risk_reduce_only_cause_t,
    active: u8,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        set_cause(g.inner.hierarchy_mut(), instrument_id, cause, active)
    })
}

/// Sets when the rules of a market expire (`has_expiry = 1`), or removes the expiry
/// (`has_expiry = 0`).
///
/// From `expires_at_ns` on the market is in reduce-only, without any other call.
///
/// # Safety
/// `gate` must be a valid non-null handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_set_market_rules_expiry(
    gate: *mut risk_admission_gate_t,
    instrument_id: u64,
    has_expiry: u8,
    expires_at_ns: u64,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle and synchronization.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        let expiry = decode_bool(has_expiry)?.then_some(TimestampNs(expires_at_ns));
        g.inner
            .hierarchy_mut()
            .set_market_rules_expiry(InstrumentId(instrument_id), expiry);
        Ok(())
    })
}

/// Writes the OR of every `RISK_REDUCE_ONLY_CAUSE_*` active on a market at `now_ns`.
///
/// # Safety
/// `gate` and `out_causes` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_reduce_only_causes(
    gate: *const risk_admission_gate_t,
    instrument_id: u64,
    now_ns: u64,
    out_causes: *mut risk_reduce_only_cause_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle.
    let g = unsafe { &*gate };
    guard_ref(g.poisoned, || {
        // SAFETY: Caller guarantees `out_causes` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_causes)? };
        *out_ref = u32::from(
            g.inner
                .hierarchy()
                .reduce_only_causes(InstrumentId(instrument_id), TimestampNs(now_ns))
                .bits(),
        );
        Ok(())
    })
}

/// Writes the resting orders of a market that add exposure, in every account, so that the host can
/// cancel them.
///
/// - `positions` must have one entry for each account with resting orders in the market. A missing
///   or repeated account returns `RISK_STATUS_INVALID_INPUT`.
/// - `out_total` receives how many orders there are. When it is larger than `out_capacity`, only
///   the first `out_capacity` orders are written.
/// - `(NULL, 0)` is allowed for both arrays, for example to ask only for the total.
/// - On error `out_total` is `0` and `out_orders` may have been written in part.
///
/// # Safety
/// `gate` and `out_total` must be valid, aligned, non-null pointers. `positions` must be readable
/// for `positions_len` elements and `out_orders` writable for `out_capacity` elements. The arrays
/// must not overlap.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_exposure_adding_orders(
    gate: *const risk_admission_gate_t,
    instrument_id: u64,
    positions: *const risk_account_position_t,
    positions_len: usize,
    out_orders: *mut risk_exposure_adding_order_t,
    out_capacity: usize,
    out_total: *mut usize,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees valid handle.
    let g = unsafe { &*gate };
    guard_ref(g.poisoned, || {
        // SAFETY: Caller guarantees `out_total` is writable when non-null.
        let total_ref = unsafe { validate_out_ptr(out_total)? };
        *total_ref = 0;
        // SAFETY: Caller guarantees `positions` is valid for `positions_len` elements.
        let view = AccountPositions(unsafe { decode_slice(positions, positions_len)? });
        if out_capacity > 0 {
            if out_orders.is_null() {
                return Err(RISK_STATUS_NULL_POINTER);
            }
            if !(out_orders as usize)
                .is_multiple_of(core::mem::align_of::<risk_exposure_adding_order_t>())
            {
                return Err(RISK_STATUS_INVALID_ALIGNMENT);
            }
        }
        let mut total = 0_usize;
        g.inner
            .visit_exposure_adding_orders(InstrumentId(instrument_id), &view, |order| {
                if total < out_capacity {
                    let item = risk_exposure_adding_order_t {
                        order_id: order.order_id.0,
                        account_id: order.account.0,
                        remaining_lots: order.remaining_lots,
                        side: match order.side {
                            Side::Buy => RISK_SIDE_BUY,
                            Side::Sell => RISK_SIDE_SELL,
                        },
                        pending_cancel: u8::from(order.pending_cancel),
                        _pad: [0; 3],
                    };
                    // SAFETY: `out_orders` is non-null, aligned and writable for `out_capacity`
                    // elements, and `total < out_capacity`. `write` does not read old memory.
                    unsafe { out_orders.add(total).write(item) };
                }
                total += 1;
            })
            .map_err(|e| record_risk_error(&e))?;
        *total_ref = total;
        Ok(())
    })
}
