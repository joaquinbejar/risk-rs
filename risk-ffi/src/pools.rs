//! Collateral pools of [`risk_admission_gate_t`].

#![allow(non_camel_case_types)]

use risk_core::{
    AccountExposureView, AccountId, AssetId, CollateralPool, InstrumentId, LinearTierTable, PoolId,
    PoolValuation, PositionEntry, RiskError,
};

use crate::admission::{decode_rational_tier_table, decode_tier_table, risk_admission_gate_t};
use crate::error::{RISK_STATUS_NULL_POINTER, record_risk_error, risk_status_t};
use crate::guard::{
    check_struct_size, decode_slice, guard_call, guard_mut, guard_ref, validate_out_ptr,
};
use crate::types::{
    risk_account_position_t, risk_collateral_pool_t, risk_i128_t, risk_linear_tier_t,
    risk_rational_tier_t, risk_u128_t,
};

const MISSING: RiskError =
    RiskError::InvalidInput("position of an account known to the gate is missing");

/// Positions of one instrument by account. An account that the host did not list is an error.
struct PositionsByAccount<'a>(&'a [risk_account_position_t]);

impl AccountExposureView for PositionsByAccount<'_> {
    fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Err(MISSING)
    }
    fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Err(MISSING)
    }
    fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
        Err(MISSING)
    }
    fn position_lots(&self, account: AccountId, _: InstrumentId) -> Result<i64, RiskError> {
        let mut lots = None;
        for p in self.0.iter().filter(|p| p.account_id == account.0) {
            // Two rows of one account never hide a position.
            if lots.is_none() || p.position_lots != 0 {
                lots = Some(p.position_lots);
            }
        }
        lots.ok_or(MISSING)
    }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Err(MISSING)
    }
    fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> {
        Err(MISSING)
    }
}

/// Registers a collateral pool with its own margin tiers.
///
/// From the first registration on, every instrument needs
/// `risk_admission_gate_assign_instrument_pool`; an order on one without a pool is rejected with
/// `RISK_REJECT_INSTRUMENT_POOL_UNASSIGNED`.
///
/// # Safety
/// `gate` and `pool` must be valid, non-null pointers; `tiers` must be valid for `tiers_len` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_register_pool(
    gate: *mut risk_admission_gate_t,
    pool: *const risk_collateral_pool_t,
    tiers: *const risk_linear_tier_t,
    tiers_len: usize,
) -> risk_status_t {
    // SAFETY: The caller contract of this function covers every pointer used here.
    unsafe {
        register_pool(gate, pool, |cash_quantum| {
            decode_tier_table(decode_slice(tiers, tiers_len)?, cash_quantum)
        })
    }
}

/// Registers a collateral pool like [`risk_admission_gate_register_pool`], from tiers with exact
/// fractional rates such as `1/15` and `1/30`.
///
/// Returns `RISK_STATUS_INVALID_CONFIG` if a rate is outside `(0, 1]`, if a tier invariant fails,
/// or if the common denominator of the rates exceeds `10^12`.
///
/// # Safety
/// Same contract as [`risk_admission_gate_register_pool`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_register_pool_rational(
    gate: *mut risk_admission_gate_t,
    pool: *const risk_collateral_pool_t,
    tiers: *const risk_rational_tier_t,
    tiers_len: usize,
) -> risk_status_t {
    // SAFETY: The caller contract of this function covers every pointer used here.
    unsafe {
        register_pool(gate, pool, |cash_quantum| {
            decode_rational_tier_table(decode_slice(tiers, tiers_len)?, cash_quantum)
        })
    }
}

/// Shared registration: validates the pool, then builds its tier table.
///
/// # Safety
/// `gate` and `pool` must each be null or valid for their access.
unsafe fn register_pool(
    gate: *mut risk_admission_gate_t,
    pool: *const risk_collateral_pool_t,
    build_table: impl FnOnce(u128) -> Result<LinearTierTable, risk_status_t>,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees a valid, exclusive handle.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        if pool.is_null() {
            return Err(RISK_STATUS_NULL_POINTER);
        }
        // SAFETY: `pool` is non-null and valid for reads.
        let raw = unsafe { &*pool };
        check_struct_size::<risk_collateral_pool_t>(raw.struct_size)?;
        let pool = CollateralPool {
            id: PoolId(raw.pool_id),
            asset: AssetId(raw.asset_id),
            cash_quantum: raw.cash_quantum.to_u128(),
        };
        let table = build_table(pool.cash_quantum)?;
        g.inner
            .register_collateral_pool(pool, table)
            .map_err(|e| record_risk_error(&e))
    })
}

/// Sets the collateral asset of the default pool (`0` until this call), the unit of monetary scope
/// limits. Fails while the gate has state.
///
/// # Safety
/// `gate` must be a valid, aligned, non-null pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_set_default_pool_asset(
    gate: *mut risk_admission_gate_t,
    asset_id: u64,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees a valid, exclusive handle.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        g.inner
            .set_default_pool_asset(AssetId(asset_id))
            .map_err(|e| record_risk_error(&e))
    })
}

/// Assigns `instrument_id` to `pool_id` for every account. Repeating the call is a no-op; a different
/// pool needs `risk_admission_gate_change_instrument_pool`.
///
/// # Safety
/// `gate` must be a valid, aligned, non-null pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_assign_instrument_pool(
    gate: *mut risk_admission_gate_t,
    instrument_id: u64,
    pool_id: u64,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees a valid, exclusive handle.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        g.inner
            .assign_instrument_pool(InstrumentId(instrument_id), PoolId(pool_id))
            .map_err(|e| record_risk_error(&e))
    })
}

/// Moves `instrument_id` to another pool. Fails while it has a position, a live order, a cancel not
/// yet confirmed, a hold or a replacement in progress.
///
/// `positions` lists the position of every account on the instrument, zeros included: an account
/// known to the gate and missing from the list is an error. The list has no isolated balances, so
/// an instrument in an isolated margin mode must return to cross margin first.
///
/// # Safety
/// `gate` must be a valid, non-null pointer; `positions` must be valid for `positions_len` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_change_instrument_pool(
    gate: *mut risk_admission_gate_t,
    instrument_id: u64,
    pool_id: u64,
    positions: *const risk_account_position_t,
    positions_len: usize,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees a valid, exclusive handle.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        // SAFETY: Caller guarantees `positions` is valid for `positions_len` reads.
        let rows = unsafe { decode_slice(positions, positions_len)? };
        let accounts: Vec<AccountId> = rows.iter().map(|p| AccountId(p.account_id)).collect();
        g.inner
            .change_instrument_pool(
                InstrumentId(instrument_id),
                PoolId(pool_id),
                &accounts,
                &PositionsByAccount(rows),
            )
            .map_err(|e| record_risk_error(&e))
    })
}

/// Sets the value of one cash unit of `pool_id` in cash units of the default pool, as
/// `numerator / denominator` (both `>= 1`). The host owns its freshness.
///
/// # Safety
/// `gate` must be a valid, aligned, non-null pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_set_pool_valuation(
    gate: *mut risk_admission_gate_t,
    pool_id: u64,
    numerator: risk_u128_t,
    denominator: risk_u128_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees a valid, exclusive handle.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        let valuation = PoolValuation {
            numerator: numerator.to_u128(),
            denominator: denominator.to_u128(),
        };
        g.inner
            .set_pool_valuation(PoolId(pool_id), Some(valuation))
            .map_err(|e| record_risk_error(&e))
    })
}

/// Removes the valuation of `pool_id`: its orders are rejected again wherever a monetary limit applies.
///
/// # Safety
/// `gate` must be a valid, aligned, non-null pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_clear_pool_valuation(
    gate: *mut risk_admission_gate_t,
    pool_id: u64,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees a valid, exclusive handle.
    let g = unsafe { &mut *gate };
    guard_mut(&mut g.poisoned, || {
        g.inner
            .set_pool_valuation(PoolId(pool_id), None)
            .map_err(|e| record_risk_error(&e))
    })
}

/// Writes the pool that backs orders on `instrument_id`. `*out_assigned` is `0` when the instrument
/// needs an assignment, and then `*out_pool_id` is `0` too.
///
/// # Safety
/// `gate`, `out_assigned` and `out_pool_id` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_instrument_pool(
    gate: *const risk_admission_gate_t,
    instrument_id: u64,
    out_assigned: *mut u8,
    out_pool_id: *mut u64,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees a valid handle.
    let g = unsafe { &*gate };
    guard_ref(g.poisoned, || {
        // SAFETY: Caller guarantees `out_assigned` is writable when non-null.
        let assigned = unsafe { validate_out_ptr(out_assigned)? };
        // SAFETY: Caller guarantees `out_pool_id` is writable when non-null.
        let pool_id = unsafe { validate_out_ptr(out_pool_id)? };
        let pool = g.inner.instrument_pool(InstrumentId(instrument_id));
        *assigned = u8::from(pool.is_some());
        *pool_id = pool.map_or(0, |p| p.0);
        Ok(())
    })
}

/// Returns total currently reserved `(cash_quanta, base_quanta)` of `account_id` in `pool_id`, zero if
/// either is unknown. `risk_admission_gate_account_reserved` covers the default pool.
///
/// # Safety
/// `gate`, `out_cash` and `out_base` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_admission_gate_pool_reserved(
    gate: *const risk_admission_gate_t,
    account_id: u64,
    pool_id: u64,
    out_cash: *mut risk_i128_t,
    out_base: *mut risk_u128_t,
) -> risk_status_t {
    if gate.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `gate` is non-null; caller guarantees a valid handle.
    let g = unsafe { &*gate };
    guard_ref(g.poisoned, || {
        // SAFETY: Caller guarantees `out_cash` is writable when non-null.
        let out_cash_ref = unsafe { validate_out_ptr(out_cash)? };
        // SAFETY: Caller guarantees `out_base` is writable when non-null.
        let out_base_ref = unsafe { validate_out_ptr(out_base)? };
        let (cash, base) = g
            .inner
            .pool_reserved(AccountId(account_id), PoolId(pool_id));
        *out_cash_ref = risk_i128_t::from_i128(cash);
        *out_base_ref = risk_u128_t::from_u128(base);
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use core::mem::size_of;
    use std::collections::BTreeMap;

    use risk_core::{
        AdmissionEngine, AdmissionGate, AdmissionGateConfig, InstrumentKind, MarginRate,
        NewOrderInput, RationalMarginTier, RejectReason, RiskContext, Side, StrategyId,
        TimestampNs, UnderlyingId, VenueId, ZeroFeeModel,
    };

    use super::*;
    use crate::admission::{SnapshotAccountView, risk_admission_gate_destroy};
    use crate::error::{RISK_STATUS_INVALID_CONFIG, RISK_STATUS_OK};
    use crate::types::SnapshotScopeView;

    const ALT: PoolId = PoolId(7);

    fn exact_tier() -> risk_rational_tier_t {
        risk_rational_tier_t {
            floor_notional: risk_u128_t::from_u128(0),
            im_num: 1,
            im_den: 15,
            mm_num: 1,
            mm_den: 30,
        }
    }

    fn reserve(gate: &mut AdmissionGate, funds: i128) -> Result<(), RejectReason> {
        let ctx = RiskContext {
            venue: VenueId(1),
            account: AccountId(1),
            strategy: StrategyId(1),
            underlying: UnderlyingId(1),
            instrument: InstrumentId(1),
        };
        let order = NewOrderInput {
            instrument_id: InstrumentId(1),
            kind: InstrumentKind::LinearFutureOrPerp,
            side: Side::Buy,
            qty_lots: 1_000,
            limit_price_ticks: 1_000,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            mark_price_ticks: 1_000,
            index_price_ticks: 1_000,
            tick_size: 1,
            is_cancel: false,
            reduce_only: false,
            trigger: false,
        };
        let view = SnapshotAccountView {
            cash_quanta: funds,
            collateral_quanta: funds,
            base_quanta: 0,
            positions: &[],
            pool: ALT,
            isolated: &[],
            prices: None,
        };
        let scopes = SnapshotScopeView { entries: &[] };
        gate.reserve(
            &ctx,
            &order,
            &view,
            &scopes,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .map(|hold| gate.rollback(hold))
    }

    /// The C, C++ and Go suites check the same figure, `66_667`, through the public functions.
    #[test]
    fn a_rational_pool_has_the_margin_of_the_rust_table() {
        let table = LinearTierTable::from_rational(
            vec![RationalMarginTier {
                floor_notional: 0,
                initial_rate: MarginRate::new(1, 15).unwrap(),
                maintenance_rate: MarginRate::new(1, 30).unwrap(),
            }],
            1,
        )
        .unwrap();
        let decoded = decode_rational_tier_table(&[exact_tier()], 1).unwrap();
        for lots in [1, 7, 1_000, 123_457] {
            assert_eq!(
                decoded.margin_for_lots(lots, 1_000, 1, 1, 1).unwrap(),
                table.margin_for_lots(lots, 1_000, 1, 1, 1).unwrap()
            );
        }
        // Basis points would give 66_700 and 33_300 or 33_400.
        assert_eq!(
            table.margin_for_lots(1_000, 1_000, 1, 1, 1).unwrap(),
            (66_667, 33_334)
        );

        let new_gate = || {
            AdmissionGate::new(
                AdmissionGateConfig::default(),
                LinearTierTable::flat(1_000, 500, 1).unwrap(),
            )
            .unwrap()
            .0
        };
        let mut native = new_gate();
        native
            .register_collateral_pool(
                CollateralPool {
                    id: ALT,
                    asset: AssetId(9),
                    cash_quantum: 1,
                },
                table,
            )
            .unwrap();
        let handle = Box::into_raw(Box::new(risk_admission_gate_t {
            inner: new_gate(),
            logical_gate_id: None,
            hold_slots: Vec::new(),
            max_pending_holds: 0,
            active_holds: 0,
            scope_shadow: BTreeMap::new(),
            scratch_positions: Vec::new(),
            scratch_isolated: Vec::new(),
            scratch_scopes: Vec::new(),
            scratch_reconcile: Vec::new(),
            poisoned: false,
        }));
        let pool = risk_collateral_pool_t {
            struct_size: size_of::<risk_collateral_pool_t>() as u32,
            pool_id: ALT.0,
            asset_id: 9,
            cash_quantum: risk_u128_t::from_u128(1),
            ..Default::default()
        };
        let mut above_initial = exact_tier();
        above_initial.mm_den = 10;
        for (tier, expected) in [
            (above_initial, RISK_STATUS_INVALID_CONFIG),
            (exact_tier(), RISK_STATUS_OK),
            (exact_tier(), RISK_STATUS_INVALID_CONFIG),
        ] {
            assert_eq!(
                // SAFETY: Every pointer is valid for the call.
                unsafe { risk_admission_gate_register_pool_rational(handle, &pool, &tier, 1) },
                expected
            );
        }
        // SAFETY: `handle` is valid and not shared.
        let foreign = unsafe { &mut (*handle).inner };
        for gate in [&mut native, foreign] {
            gate.assign_instrument_pool(InstrumentId(1), ALT).unwrap();
            assert_eq!(
                reserve(gate, 66_666),
                Err(RejectReason::InsufficientCollateral)
            );
            assert_eq!(reserve(gate, 66_667), Ok(()));
        }
        // SAFETY: `handle` came from `Box::into_raw` and is destroyed once.
        unsafe { risk_admission_gate_destroy(handle) };
    }
}
