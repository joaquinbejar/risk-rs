//! C11 FFI bindings for [`DenseScenarioCache`].

#![allow(non_camel_case_types)]

use risk_core::prelude::*;

use crate::error::{
    RISK_STATUS_INVALID_ALIGNMENT, RISK_STATUS_INVALID_CONFIG, RISK_STATUS_NULL_POINTER,
    record_risk_error, risk_status_t, set_last_error_msg,
};
use crate::guard::{
    check_struct_size, decode_slice, destroy_boxed, guard_call, guard_mut, guard_ref,
    validate_out_ptr,
};
use crate::types::{decode_fee_treatment, risk_dense_scenario_config_t, risk_i128_t};

const MAX_SCENARIOS: usize = 10_000_000;

/// Opaque handle wrapping a [`DenseScenarioCache`] with pre-allocated `i128` conversion scratch buffers.
pub struct risk_dense_scenario_cache_t {
    pub(crate) inner: DenseScenarioCache,
    pub(crate) scratch_old: Vec<i128>,
    pub(crate) scratch_new: Vec<i128>,
    pub(crate) scratch_orders: Vec<i128>,
    pub(crate) scratch_d_adm: Vec<i128>,
    pub(crate) poisoned: bool,
}

/// Decodes `risk_i128_t` slice into `out` reusing its capacity.
///
/// # Safety
/// Same safety preconditions as [`decode_slice`].
unsafe fn decode_i128_slice_into(
    ptr: *const risk_i128_t,
    len: usize,
    out: &mut Vec<i128>,
) -> Result<(), risk_status_t> {
    out.clear();
    // SAFETY: Caller guarantees `ptr` is valid for `len` elements when `len > 0`.
    let raw = unsafe { decode_slice(ptr, len)? };
    out.reserve(raw.len());
    for v in raw {
        out.push(v.to_i128());
    }
    Ok(())
}

/// Decodes an optional `risk_i128_t` slice: `(NULL, 0)` yields `Ok(None)`.
///
/// # Safety
/// Same safety preconditions as [`decode_slice`].
unsafe fn decode_opt_i128_slice_into(
    ptr: *const risk_i128_t,
    len: usize,
    out: &mut Vec<i128>,
) -> Result<Option<&[i128]>, risk_status_t> {
    if ptr.is_null() && len == 0 {
        return Ok(None);
    }
    // SAFETY: Caller guarantees `ptr` is valid for `len` elements when `len > 0`.
    unsafe { decode_i128_slice_into(ptr, len, out)? };
    Ok(Some(out.as_slice()))
}

/// Creates a new [`risk_dense_scenario_cache_t`] from `cfg`.
///
/// Pre-allocates the flat stride-`S` scenario slab and reusable FFI conversion scratch buffers.
///
/// # Safety
/// `cfg` and `out_cache` must be valid, aligned, non-null pointers; `cfg->grid_moves_bps`
/// must be valid for `cfg->grid_moves_len` reads when `grid_moves_len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_dense_scenario_cache_create(
    cfg: *const risk_dense_scenario_config_t,
    out_cache: *mut *mut risk_dense_scenario_cache_t,
) -> risk_status_t {
    guard_call(|| {
        if cfg.is_null() {
            return Err(RISK_STATUS_NULL_POINTER);
        }
        if !(cfg as usize).is_multiple_of(core::mem::align_of::<risk_dense_scenario_config_t>()) {
            return Err(RISK_STATUS_INVALID_ALIGNMENT);
        }
        // SAFETY: Caller guarantees `out_cache` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_cache)? };
        // SAFETY: `cfg` is non-null, aligned, and valid for reads.
        let raw_cfg = unsafe { &*cfg };
        check_struct_size::<risk_dense_scenario_config_t>(raw_cfg.struct_size)?;
        let fee_treatment = decode_fee_treatment(raw_cfg.fee_treatment)?;
        if raw_cfg.num_scenarios > MAX_SCENARIOS {
            return Err(set_last_error_msg(
                RISK_STATUS_INVALID_CONFIG,
                "num_scenarios exceeds maximum bounds",
            ));
        }
        // SAFETY: Caller guarantees `grid_moves_bps` is valid for `grid_moves_len` reads.
        let grid_slice = unsafe { decode_slice(raw_cfg.grid_moves_bps, raw_cfg.grid_moves_len)? };
        let core_cfg = DenseScenarioConfig {
            cash_dp: raw_cfg.cash_dp,
            product_scale_k: raw_cfg.product_scale_k,
            num_scenarios: raw_cfg.num_scenarios,
            short_option_floor_bps: raw_cfg.short_option_floor_bps,
            linear_floor_bps: raw_cfg.linear_floor_bps,
            fee_treatment,
            grid_moves_bps: grid_slice.to_vec(),
        };
        let s = core_cfg.num_scenarios;
        let inner = DenseScenarioCache::new(core_cfg).map_err(|e| record_risk_error(&e))?;
        *out_ref = Box::into_raw(Box::new(risk_dense_scenario_cache_t {
            inner,
            scratch_old: Vec::with_capacity(s),
            scratch_new: Vec::with_capacity(s),
            scratch_orders: Vec::with_capacity(s),
            scratch_d_adm: Vec::with_capacity(16),
            poisoned: false,
        }));
        Ok(())
    })
}

/// Destroys a [`risk_dense_scenario_cache_t`] handle. Passing `NULL` is a safe no-op.
///
/// # Safety
/// `cache` must be `NULL` or a pointer returned by [`risk_dense_scenario_cache_create`] not yet destroyed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_dense_scenario_cache_destroy(
    cache: *mut risk_dense_scenario_cache_t,
) {
    // SAFETY: Caller passes ownership from `risk_dense_scenario_cache_create` or NULL.
    unsafe { destroy_boxed(cache) };
}

/// Resets the scenario slab and cached `d_adm` / floor totals to zero.
///
/// # Safety
/// `cache` must be a valid non-null handle from [`risk_dense_scenario_cache_create`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_dense_scenario_cache_reset(
    cache: *mut risk_dense_scenario_cache_t,
) -> risk_status_t {
    if cache.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `cache` is non-null; caller guarantees valid handle and external synchronization.
    let c = unsafe { &mut *cache };
    guard_mut(&mut c.poisoned, || {
        c.inner.reset();
        Ok(())
    })
}

/// Returns the configured number of scenarios `S`.
///
/// # Safety
/// `cache` and `out_num_scenarios` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_dense_scenario_cache_num_scenarios(
    cache: *const risk_dense_scenario_cache_t,
    out_num_scenarios: *mut usize,
) -> risk_status_t {
    if cache.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `cache` is non-null; caller guarantees valid handle.
    let c = unsafe { &*cache };
    guard_ref(c.poisoned, || {
        // SAFETY: Caller guarantees `out_num_scenarios` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_num_scenarios)? };
        *out_ref = c.inner.num_scenarios();
        Ok(())
    })
}

/// Applies an incremental leg delta `(old_leg, new_leg)` in `O(S)`.
///
/// `(NULL, 0)` represents `None` (no old or no new leg). Present slices must have length `S`.
///
/// # Safety
/// `cache` must be a valid non-null handle; present slices must be valid and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_dense_scenario_cache_apply_leg_delta(
    cache: *mut risk_dense_scenario_cache_t,
    old_leg: *const risk_i128_t,
    old_leg_len: usize,
    new_leg: *const risk_i128_t,
    new_leg_len: usize,
) -> risk_status_t {
    if cache.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `cache` is non-null; caller guarantees valid handle and external synchronization.
    let c = unsafe { &mut *cache };
    guard_mut(&mut c.poisoned, || {
        // SAFETY: Caller guarantees `old_leg` is valid for `old_leg_len` reads when non-empty.
        let old_opt =
            unsafe { decode_opt_i128_slice_into(old_leg, old_leg_len, &mut c.scratch_old)? };
        // SAFETY: Caller guarantees `new_leg` is valid for `new_leg_len` reads when non-empty.
        let new_opt =
            unsafe { decode_opt_i128_slice_into(new_leg, new_leg_len, &mut c.scratch_new)? };
        c.inner
            .apply_leg_delta(old_opt, new_opt)
            .map_err(|e| record_risk_error(&e))
    })
}

/// Incrementally applies an order delta `(old_order, new_order)` to `portfolio_r_s` and `d_adm` in `O(S)`.
///
/// `(NULL, 0)` represents `None`. Present slices must have length `S`.
///
/// # Safety
/// `cache` must be a valid non-null handle; present slices must be valid and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_dense_scenario_cache_apply_order_delta(
    cache: *mut risk_dense_scenario_cache_t,
    old_order_losses: *const risk_i128_t,
    old_order_losses_len: usize,
    old_d_adm: risk_i128_t,
    new_order_losses: *const risk_i128_t,
    new_order_losses_len: usize,
    new_d_adm: risk_i128_t,
) -> risk_status_t {
    if cache.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `cache` is non-null; caller guarantees valid handle and external synchronization.
    let c = unsafe { &mut *cache };
    guard_mut(&mut c.poisoned, || {
        // SAFETY: Caller guarantees `old_order_losses` is valid for `old_order_losses_len` reads.
        let old_opt = unsafe {
            decode_opt_i128_slice_into(old_order_losses, old_order_losses_len, &mut c.scratch_old)?
        };
        // SAFETY: Caller guarantees `new_order_losses` is valid for `new_order_losses_len` reads.
        let new_opt = unsafe {
            decode_opt_i128_slice_into(new_order_losses, new_order_losses_len, &mut c.scratch_new)?
        };
        c.inner
            .apply_order_delta(old_opt, old_d_adm.to_i128(), new_opt, new_d_adm.to_i128())
            .map_err(|e| record_risk_error(&e))
    })
}

/// Sets cached `short_option_floor` and `linear_floor` totals.
///
/// # Safety
/// `cache` must be a valid non-null handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_dense_scenario_cache_set_floors(
    cache: *mut risk_dense_scenario_cache_t,
    short_option_floor: risk_i128_t,
    linear_floor: risk_i128_t,
) -> risk_status_t {
    if cache.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `cache` is non-null; caller guarantees valid handle and external synchronization.
    let c = unsafe { &mut *cache };
    guard_mut(&mut c.poisoned, || {
        c.inner
            .set_floors(short_option_floor.to_i128(), linear_floor.to_i128());
        Ok(())
    })
}

/// Adjusts cached `short_option_floor` and `linear_floor` by signed deltas.
///
/// # Safety
/// `cache` must be a valid non-null handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_dense_scenario_cache_add_floor_deltas(
    cache: *mut risk_dense_scenario_cache_t,
    short_delta: risk_i128_t,
    linear_delta: risk_i128_t,
) -> risk_status_t {
    if cache.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `cache` is non-null; caller guarantees valid handle and external synchronization.
    let c = unsafe { &mut *cache };
    guard_mut(&mut c.poisoned, || {
        c.inner
            .add_floor_deltas(short_delta.to_i128(), linear_delta.to_i128())
            .map_err(|e| record_risk_error(&e))
    })
}

/// Returns the current portfolio `B(P, O)` from cached `portfolio_r_s`, `d_adm`, and floors in `O(S)`.
///
/// # Safety
/// `cache` and `out_b` must be valid, aligned, non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_dense_scenario_cache_current_b(
    cache: *const risk_dense_scenario_cache_t,
    out_b: *mut risk_i128_t,
) -> risk_status_t {
    if cache.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `cache` is non-null; caller guarantees valid handle.
    let c = unsafe { &*cache };
    guard_ref(c.poisoned, || {
        // SAFETY: Caller guarantees `out_b` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_b)? };
        let b = c.inner.current_b().map_err(|e| record_risk_error(&e))?;
        *out_ref = risk_i128_t::from_i128(b);
        Ok(())
    })
}

/// Evaluates projected `B(P, O U {cand})` in `O(S)` without mutating cached state.
///
/// # Safety
/// `cache` and `out_b` must be valid, aligned, non-null pointers; `cand_order_losses` must be
/// valid for `cand_order_losses_len` reads when `cand_order_losses_len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_dense_scenario_cache_evaluate_candidate_delta(
    cache: *mut risk_dense_scenario_cache_t,
    cand_order_losses: *const risk_i128_t,
    cand_order_losses_len: usize,
    cand_d_adm: risk_i128_t,
    cand_short_floor_delta: risk_i128_t,
    cand_linear_floor_delta: risk_i128_t,
    out_b: *mut risk_i128_t,
) -> risk_status_t {
    if cache.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `cache` is non-null; caller guarantees valid handle and external synchronization.
    let c = unsafe { &mut *cache };
    guard_mut(&mut c.poisoned, || {
        // SAFETY: Caller guarantees `out_b` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_b)? };
        // SAFETY: Caller guarantees `cand_order_losses` is valid for `cand_order_losses_len` reads.
        unsafe {
            decode_i128_slice_into(cand_order_losses, cand_order_losses_len, &mut c.scratch_new)?
        };
        let b = c
            .inner
            .evaluate_candidate_delta(
                &c.scratch_new,
                cand_d_adm.to_i128(),
                cand_short_floor_delta.to_i128(),
                cand_linear_floor_delta.to_i128(),
            )
            .map_err(|e| record_risk_error(&e))?;
        *out_ref = risk_i128_t::from_i128(b);
        Ok(())
    })
}

/// Atomically evaluates portfolio `B(P, O)` over flat stride-`S` leg and order scenario vectors.
///
/// `(NULL, 0)` is allowed for any empty input array. On any error, cached state remains unchanged.
///
/// # Safety
/// `cache` and `out_b` must be valid, aligned, non-null pointers; non-empty input slices must
/// be valid and aligned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_dense_scenario_cache_evaluate_portfolio_b(
    cache: *mut risk_dense_scenario_cache_t,
    leg_losses_by_scenario: *const risk_i128_t,
    leg_losses_len: usize,
    order_losses_by_scenario: *const risk_i128_t,
    order_losses_len: usize,
    order_d_adm_terms: *const risk_i128_t,
    order_d_adm_len: usize,
    short_option_floor: risk_i128_t,
    linear_floor: risk_i128_t,
    out_b: *mut risk_i128_t,
) -> risk_status_t {
    if cache.is_null() {
        return guard_call(|| Err(RISK_STATUS_NULL_POINTER));
    }
    // SAFETY: `cache` is non-null; caller guarantees valid handle and external synchronization.
    let c = unsafe { &mut *cache };
    guard_mut(&mut c.poisoned, || {
        // SAFETY: Caller guarantees `out_b` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_b)? };
        // SAFETY: Caller guarantees input slices are valid for their declared lengths.
        unsafe {
            decode_i128_slice_into(leg_losses_by_scenario, leg_losses_len, &mut c.scratch_new)?;
            decode_i128_slice_into(
                order_losses_by_scenario,
                order_losses_len,
                &mut c.scratch_orders,
            )?;
            decode_i128_slice_into(order_d_adm_terms, order_d_adm_len, &mut c.scratch_d_adm)?;
        }
        let b = c
            .inner
            .evaluate_portfolio_b(
                &c.scratch_new,
                &c.scratch_orders,
                &c.scratch_d_adm,
                short_option_floor.to_i128(),
                linear_floor.to_i128(),
            )
            .map_err(|e| record_risk_error(&e))?;
        *out_ref = risk_i128_t::from_i128(b);
        Ok(())
    })
}

/// Evaluates the XM3-13b portfolio risk-reducing condition `order_cost_term + b_after <= b_before`.
///
/// Writes `1` to `*out_reducing` if reducing, `0` otherwise.
///
/// # Safety
/// `out_reducing` must be a valid, aligned, writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn risk_dense_scenario_check_xm3_13b_reducing(
    order_cost_term: risk_i128_t,
    b_before: risk_i128_t,
    b_after: risk_i128_t,
    out_reducing: *mut u8,
) -> risk_status_t {
    guard_call(|| {
        // SAFETY: Caller guarantees `out_reducing` is writable when non-null.
        let out_ref = unsafe { validate_out_ptr(out_reducing)? };
        let red = DenseScenarioCache::check_xm3_13b_reducing(
            order_cost_term.to_i128(),
            b_before.to_i128(),
            b_after.to_i128(),
        );
        *out_ref = u8::from(red);
        Ok(())
    })
}
