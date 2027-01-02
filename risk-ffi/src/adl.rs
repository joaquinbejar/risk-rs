//! C11 FFI bindings for the auto-deleveraging (ADL) exposure indicator and its alert.
//!
//! The result is an indicator and not a probability: the place in the queue of the venue also
//! depends on other accounts. An alert asks for nothing; the host decides what to do.

#![allow(non_camel_case_types)]

use risk_core::prelude::*;

use crate::admission::decode_position;
use crate::error::{
    RISK_STATUS_INVALID_ENUM, RISK_STATUS_INVALID_INPUT, RISK_STATUS_NULL_POINTER,
    record_risk_error, risk_status_t,
};
use crate::guard::{
    check_struct_size, decode_slice, destroy_boxed, guard_call, guard_mut, guard_ref,
    validate_out_ptr,
};
use crate::types::{
    RISK_SIDE_BUY, RISK_SIDE_SELL, decode_side, risk_i128_t, risk_position_entry_t, risk_side_t,
    risk_u128_t,
};

/// Formula of the indicator (`RISK_ADL_FORMULA_*`).
pub type risk_adl_formula_t = u32;
/// `(mark_price / entry_price) * (notional / account_value)`, for long positions only: the index
/// that a venue publishes. A short gives `RISK_ADL_NOT_DEFINED`.
pub const RISK_ADL_FORMULA_MARK_TO_ENTRY: risk_adl_formula_t = 0;
/// `(unrealized_profit / entry_notional) * (notional / account_value)`, for both sides. It is not
/// official and no venue has confirmed it.
pub const RISK_ADL_FORMULA_PROFIT_TO_ENTRY: risk_adl_formula_t = 1;

/// Kind of result of the indicator (`RISK_ADL_*`).
pub type risk_adl_indicator_kind_t = u32;
/// There is no position.
pub const RISK_ADL_FLAT: risk_adl_indicator_kind_t = 0;
/// The basis is zero, so there is no entry price.
pub const RISK_ADL_ZERO_ENTRY_PRICE: risk_adl_indicator_kind_t = 1;
/// The chosen formula does not cover the side of the position.
pub const RISK_ADL_NOT_DEFINED: risk_adl_indicator_kind_t = 2;
/// The position has no profit at the mark price.
pub const RISK_ADL_NOT_IN_PROFIT: risk_adl_indicator_kind_t = 3;
/// The account value is zero or negative.
pub const RISK_ADL_NON_POSITIVE_ACCOUNT_VALUE: risk_adl_indicator_kind_t = 4;
/// There is an exact index.
pub const RISK_ADL_INDEX: risk_adl_indicator_kind_t = 5;

/// Opaque handle wrapping an [`AdlMonitor`].
pub struct risk_adl_monitor_t {
    pub(crate) inner: AdlMonitor,
    pub(crate) poisoned: bool,
}

/// Thresholds of an alert: raised when `index >= raise`, re-armed when `index <= clear`.
///
/// Both are fractions with a positive denominator, and `clear` must be below `raise`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_adl_thresholds_t {
    /// Numerator of the threshold that raises the alert.
    pub raise_num: u64,
    /// Denominator of the threshold that raises the alert.
    pub raise_den: u64,
    /// Numerator of the threshold that re-arms the alert.
    pub clear_num: u64,
    /// Denominator of the threshold that re-arms the alert.
    pub clear_den: u64,
}

/// Parameters of a `risk_adl_monitor_t`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_adl_monitor_config_t {
    /// Caller-populated `sizeof(risk_adl_monitor_config_t)`.
    pub struct_size: u32,
    /// Formula of the indicator (`RISK_ADL_FORMULA_*`).
    pub formula: risk_adl_formula_t,
    /// Thresholds of every position without its own.
    pub thresholds: risk_adl_thresholds_t,
    /// Largest number of alerts raised at the same time (`>= 1`). The number of open positions is
    /// always enough.
    pub max_raised: u32,
    /// Explicit zero padding.
    pub _pad: u32,
}

/// One position next to the equity that backs it.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_adl_exposure_t {
    /// Caller-populated `sizeof(risk_adl_exposure_t)`.
    pub struct_size: u32,
    /// Explicit zero padding.
    pub _pad: u32,
    /// Account of the position.
    pub account_id: u64,
    /// Collateral pool of the instrument (`0` is the default pool).
    pub pool_id: u64,
    /// The position, with zero lots once it is closed. `basis_quanta` must be the entry notional
    /// without fees, funding, or realized profit.
    pub position: risk_position_entry_t,
    /// Equity of the pool in cross margin, or of the position when it is isolated.
    pub account_value_quanta: risk_i128_t,
}

/// Fixed-layout result of the indicator.
///
/// With `RISK_ADL_INDEX` the exact index is
/// `(price_num / price_den) * (leverage_num / leverage_den)`, each factor in lowest terms. With
/// any other kind the four fields are zero.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_adl_indicator_t {
    /// Kind of result (`RISK_ADL_*`).
    pub kind: risk_adl_indicator_kind_t,
    /// Explicit zero padding.
    pub _pad: u32,
    /// Numerator of the price factor.
    pub price_num: risk_u128_t,
    /// Denominator of the price factor.
    pub price_den: risk_u128_t,
    /// Numerator of the notional over the account value.
    pub leverage_num: risk_u128_t,
    /// Denominator of the notional over the account value.
    pub leverage_den: risk_u128_t,
}

/// Result of one observation.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_adl_update_t {
    /// Caller-populated `sizeof(risk_adl_update_t)`.
    pub struct_size: u32,
    /// `1` if the alert of the position is raised after the observation.
    pub raised: u8,
    /// `1` only in the observation that raises the alert: the host must report it now.
    pub alert: u8,
    /// Explicit zero padding.
    pub _pad: [u8; 2],
    /// Indicator of the position.
    pub indicator: risk_adl_indicator_t,
}

/// Fixed-layout element: a position whose alert is raised.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_adl_raised_position_t {
    /// Account of the position.
    pub account_id: u64,
    /// Collateral pool of the instrument.
    pub pool_id: u64,
    /// Instrument of the position.
    pub instrument_id: u64,
    /// `RISK_SIDE_BUY` for a long and `RISK_SIDE_SELL` for a short.
    pub side: risk_side_t,
    /// Explicit zero padding.
    pub _pad: u32,
}

const fn decode_formula(formula: risk_adl_formula_t) -> Result<AdlFormula, risk_status_t> {
    match formula {
        RISK_ADL_FORMULA_MARK_TO_ENTRY => Ok(AdlFormula::MarkToEntry),
        RISK_ADL_FORMULA_PROFIT_TO_ENTRY => Ok(AdlFormula::ProfitToEntry),
        _ => Err(RISK_STATUS_INVALID_ENUM),
    }
}

fn decode_thresholds(t: &risk_adl_thresholds_t) -> Result<AdlThresholds, risk_status_t> {
    AdlThreshold::new(t.raise_num, t.raise_den)
        .and_then(|raise| AdlThresholds::new(raise, AdlThreshold::new(t.clear_num, t.clear_den)?))
        .map_err(|e| record_risk_error(&e))
}

fn encode_indicator(indicator: AdlIndicator) -> risk_adl_indicator_t {
    let kind = match indicator {
        AdlIndicator::Flat => RISK_ADL_FLAT,
        AdlIndicator::ZeroEntryPrice => RISK_ADL_ZERO_ENTRY_PRICE,
        AdlIndicator::NotDefined => RISK_ADL_NOT_DEFINED,
        AdlIndicator::NotInProfit => RISK_ADL_NOT_IN_PROFIT,
        AdlIndicator::NonPositiveAccountValue => RISK_ADL_NON_POSITIVE_ACCOUNT_VALUE,
        AdlIndicator::Index(index) => {
            let (price_num, price_den) = index.price_factor();
            let (leverage_num, leverage_den) = index.leverage_factor();
            return risk_adl_indicator_t {
                kind: RISK_ADL_INDEX,
                _pad: 0,
                price_num: risk_u128_t::from_u128(price_num),
                price_den: risk_u128_t::from_u128(price_den),
                leverage_num: risk_u128_t::from_u128(leverage_num),
                leverage_den: risk_u128_t::from_u128(leverage_den),
            };
        }
    };
    risk_adl_indicator_t {
        kind,
        ..Default::default()
    }
}

/// Computes the indicator of one position without any state.
///
/// `position->basis_quanta` and `account_value_quanta` follow `risk_adl_exposure_t`.
///
/// # Safety
/// `position` and `out_indicator` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_adl_indicator(
    formula: risk_adl_formula_t,
    position: *const risk_position_entry_t,
    account_value_quanta: risk_i128_t,
    out_indicator: *mut risk_adl_indicator_t,
) -> risk_status_t {
    guard_call(|| {
        // SAFETY: Caller guarantees `out_indicator` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_indicator)? };
        // SAFETY: Caller guarantees `position` is readable; null and misaligned are rejected.
        let [p] = (unsafe { decode_slice(position, 1)? }) else {
            return Err(RISK_STATUS_NULL_POINTER);
        };
        let indicator = adl_indicator(
            decode_formula(formula)?,
            &decode_position(p)?,
            account_value_quanta.to_i128(),
        )
        .map_err(|e| record_risk_error(&e))?;
        *out_ref = encode_indicator(indicator);
        Ok(())
    })
}

/// Creates a new [`risk_adl_monitor_t`].
///
/// # Safety
/// `config` must be valid and readable; `out_monitor` must be a valid, aligned, writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_adl_monitor_create(
    config: *const risk_adl_monitor_config_t,
    out_monitor: *mut *mut risk_adl_monitor_t,
) -> risk_status_t {
    guard_call(|| {
        // SAFETY: Caller guarantees `out_monitor` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_monitor)? };
        // SAFETY: Caller guarantees `config` is readable; null and misaligned are rejected.
        let [c] = (unsafe { decode_slice(config, 1)? }) else {
            return Err(RISK_STATUS_NULL_POINTER);
        };
        check_struct_size::<risk_adl_monitor_config_t>(c.struct_size)?;
        let config = AdlMonitorConfig {
            formula: decode_formula(c.formula)?,
            thresholds: decode_thresholds(&c.thresholds)?,
        };
        let inner = AdlMonitor::new(config, c.max_raised).map_err(|e| record_risk_error(&e))?;
        *out_ref = Box::into_raw(Box::new(risk_adl_monitor_t {
            inner,
            poisoned: false,
        }));
        Ok(())
    })
}

/// Destroys a [`risk_adl_monitor_t`] handle. Passing `NULL` is a safe no-op.
///
/// # Safety
/// `monitor` must be `NULL` or a pointer returned by [`risk_adl_monitor_create`] not yet
/// destroyed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_adl_monitor_destroy(monitor: *mut risk_adl_monitor_t) {
    // SAFETY: Caller passes ownership from `risk_adl_monitor_create` or NULL.
    unsafe { destroy_boxed(monitor) };
}

/// Evaluates a position and updates its alert.
///
/// `thresholds` may be `NULL` to use those of the configuration; the monitor does not store the
/// ones passed here. Nothing changes when the call fails. Report each close with a zero position
/// or with [`risk_adl_monitor_reset`].
///
/// # Safety
/// `monitor` and `exposure` must be valid, aligned, non-null pointers, `thresholds` must be
/// `NULL` or valid, and `out_update` must be writable with `struct_size` set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_adl_monitor_observe(
    monitor: *mut risk_adl_monitor_t,
    exposure: *const risk_adl_exposure_t,
    thresholds: *const risk_adl_thresholds_t,
    out_update: *mut risk_adl_update_t,
) -> risk_status_t {
    if monitor.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `monitor` is non-null; caller guarantees valid handle and synchronization.
    let m = unsafe { &mut *monitor };
    guard_mut(&mut m.poisoned, || {
        // Checked before the state changes: otherwise the alert would be lost.
        // SAFETY: Caller guarantees `out_update` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_update)? };
        check_struct_size::<risk_adl_update_t>(out_ref.struct_size)?;
        // SAFETY: Caller guarantees `exposure` is readable; null and misaligned are rejected.
        let [e] = (unsafe { decode_slice(exposure, 1)? }) else {
            return Err(RISK_STATUS_NULL_POINTER);
        };
        check_struct_size::<risk_adl_exposure_t>(e.struct_size)?;
        // SAFETY: `thresholds` is null (zero elements) or readable by the caller contract.
        let own = unsafe { decode_slice(thresholds, usize::from(!thresholds.is_null()))? };
        let thresholds = match own {
            [t] => decode_thresholds(t)?,
            _ => m.inner.config().thresholds,
        };
        let update = m
            .inner
            .observe_with(
                &AdlExposure {
                    account: AccountId(e.account_id),
                    pool: PoolId(e.pool_id),
                    position: decode_position(&e.position)?,
                    account_value_quanta: e.account_value_quanta.to_i128(),
                },
                thresholds,
            )
            .map_err(|e| record_risk_error(&e))?;
        *out_ref = risk_adl_update_t {
            struct_size: out_ref.struct_size,
            raised: u8::from(update.raised),
            alert: u8::from(update.alert.is_some()),
            _pad: [0; 2],
            indicator: encode_indicator(update.indicator),
        };
        Ok(())
    })
}

/// Writes `1` if the alert of a position is raised, else `0`.
///
/// # Safety
/// `monitor` and `out_raised` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_adl_monitor_is_raised(
    monitor: *const risk_adl_monitor_t,
    account_id: u64,
    pool_id: u64,
    instrument_id: u64,
    out_raised: *mut u8,
) -> risk_status_t {
    if monitor.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `monitor` is non-null; caller guarantees valid handle.
    let m = unsafe { &*monitor };
    guard_ref(m.poisoned, || {
        // SAFETY: Caller guarantees `out_raised` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_raised)? };
        *out_ref = u8::from(m.inner.is_raised(
            AccountId(account_id),
            PoolId(pool_id),
            InstrumentId(instrument_id),
        ));
        Ok(())
    })
}

/// Discards the state of a position; writes `1` if its alert was raised, else `0`.
///
/// # Safety
/// `monitor` and `out_was_raised` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_adl_monitor_reset(
    monitor: *mut risk_adl_monitor_t,
    account_id: u64,
    pool_id: u64,
    instrument_id: u64,
    out_was_raised: *mut u8,
) -> risk_status_t {
    if monitor.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `monitor` is non-null; caller guarantees valid handle and synchronization.
    let m = unsafe { &mut *monitor };
    guard_mut(&mut m.poisoned, || {
        // SAFETY: Caller guarantees `out_was_raised` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_was_raised)? };
        *out_ref = u8::from(m.inner.reset(
            AccountId(account_id),
            PoolId(pool_id),
            InstrumentId(instrument_id),
        ));
        Ok(())
    })
}

/// Writes the number of raised alerts.
///
/// # Safety
/// `monitor` and `out_len` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_adl_monitor_raised_len(
    monitor: *const risk_adl_monitor_t,
    out_len: *mut usize,
) -> risk_status_t {
    if monitor.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `monitor` is non-null; caller guarantees valid handle.
    let m = unsafe { &*monitor };
    guard_ref(m.poisoned, || {
        // SAFETY: Caller guarantees `out_len` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_len)? };
        *out_ref = m.inner.raised().len();
        Ok(())
    })
}

/// Writes the raised alert number `index`, in order of account, pool, and instrument.
///
/// Save every one and pass it to [`risk_adl_monitor_restore`] to rebuild the monitor. Returns
/// `RISK_STATUS_INVALID_INPUT` when `index` is not below [`risk_adl_monitor_raised_len`].
///
/// # Safety
/// `monitor` and `out_position` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_adl_monitor_raised_at(
    monitor: *const risk_adl_monitor_t,
    index: usize,
    out_position: *mut risk_adl_raised_position_t,
) -> risk_status_t {
    if monitor.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `monitor` is non-null; caller guarantees valid handle.
    let m = unsafe { &*monitor };
    guard_ref(m.poisoned, || {
        // SAFETY: Caller guarantees `out_position` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_position)? };
        let p = m
            .inner
            .raised()
            .get(index)
            .ok_or(RISK_STATUS_INVALID_INPUT)?;
        *out_ref = risk_adl_raised_position_t {
            account_id: p.account.0,
            pool_id: p.pool.0,
            instrument_id: p.instrument.0,
            side: match p.side {
                Side::Buy => RISK_SIDE_BUY,
                Side::Sell => RISK_SIDE_SELL,
            },
            _pad: 0,
        };
        Ok(())
    })
}

/// Marks an alert as raised without reporting it. Use it only to restore saved state.
///
/// # Safety
/// `monitor` and `position` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_adl_monitor_restore(
    monitor: *mut risk_adl_monitor_t,
    position: *const risk_adl_raised_position_t,
) -> risk_status_t {
    if monitor.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `monitor` is non-null; caller guarantees valid handle and synchronization.
    let m = unsafe { &mut *monitor };
    guard_mut(&mut m.poisoned, || {
        // SAFETY: Caller guarantees `position` is readable; null and misaligned are rejected.
        let [p] = (unsafe { decode_slice(position, 1)? }) else {
            return Err(RISK_STATUS_NULL_POINTER);
        };
        m.inner
            .restore(AdlRaisedPosition {
                account: AccountId(p.account_id),
                pool: PoolId(p.pool_id),
                instrument: InstrumentId(p.instrument_id),
                side: decode_side(p.side)?,
            })
            .map_err(|e| record_risk_error(&e))
    })
}
