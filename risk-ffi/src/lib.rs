//! Stable C11 ABI (`0.2`) bindings for `risk-core`.
//!
//! # Unwind Requirement
//!
//! `risk-ffi` MUST be built with `panic = "unwind"` so every `extern "C"` boundary can catch
//! unexpected Rust panics via `std::panic::catch_unwind`, poison the affected handle, and return
//! `RISK_STATUS_INTERNAL_PANIC` instead of unwinding across C frames.
//!
//! # Scope of ABI `0.2`
//!
//! ABI `0.2` exposes the deterministic integer core (`risk-core`) exclusively. `risk-portfolio`
//! (`Decimal`) and `risk-analytics` (`f64`) are intentionally excluded until ABI `0.2`.

#![deny(missing_docs)]

pub mod admission;
pub mod error;
pub mod funding;
pub mod guard;
pub mod hierarchical;
pub mod isolated;
pub mod leverage;
pub mod limits;
pub mod liquidation;
pub mod market;
pub mod monitor;
pub mod monitor_session;
pub mod open_interest;
pub mod pools;
pub mod pre_trade;
pub mod rate_limit;
pub mod scenario;
pub mod types;

// Kept apart so that the generated header lists the shared types first.
pub mod action_quota;
pub mod adl;

pub use action_quota::*;
pub use adl::*;
pub use admission::*;
pub use error::*;
pub use funding::*;
pub use hierarchical::*;
pub use isolated::*;
pub use leverage::*;
pub use limits::*;
pub use liquidation::*;
pub use market::*;
pub use monitor::*;
pub use monitor_session::*;
pub use open_interest::*;
pub use pools::*;
pub use pre_trade::*;
pub use rate_limit::*;
pub use scenario::*;
pub use types::*;

use core::ffi::c_char;

/// Returns the C ABI version descriptor (`0.2.0`, `feature_flags = 0`).
#[must_use]
#[unsafe(no_mangle)]
pub extern "C" fn risk_abi_version() -> risk_abi_version_t {
    risk_abi_version_t {
        major: RISK_ABI_MAJOR,
        minor: RISK_ABI_MINOR,
        patch: RISK_ABI_PATCH,
        feature_flags: 0,
    }
}

/// Returns a static NUL-terminated UTF-8 string containing the `risk-ffi` crate version.
#[must_use]
#[unsafe(no_mangle)]
pub extern "C" fn risk_crate_version() -> *const c_char {
    const VERSION_CSTR: &[u8] = concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes();
    VERSION_CSTR.as_ptr().cast()
}

#[cfg(test)]
mod tests {
    use core::mem::{align_of, offset_of, size_of};

    use super::*;

    #[test]
    fn test_abi_version_and_crate_version() {
        let v = risk_abi_version();
        assert_eq!(v.major, 0);
        assert_eq!(v.minor, 2);
        assert_eq!(v.patch, 0);
        assert_eq!(v.feature_flags, 0);

        // SAFETY: `risk_crate_version` returns a static NUL-terminated C string.
        let cstr = unsafe { core::ffi::CStr::from_ptr(risk_crate_version()) };
        assert_eq!(cstr.to_str().unwrap(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn test_abi_layout_canaries() {
        assert_eq!(size_of::<risk_u128_t>(), 16);
        assert_eq!(align_of::<risk_u128_t>(), 8);
        assert_eq!(offset_of!(risk_u128_t, lo), 0);
        assert_eq!(offset_of!(risk_u128_t, hi), 8);

        assert_eq!(size_of::<risk_i128_t>(), 16);
        assert_eq!(align_of::<risk_i128_t>(), 8);
        assert_eq!(offset_of!(risk_i128_t, lo), 0);
        assert_eq!(offset_of!(risk_i128_t, hi), 8);

        assert_eq!(size_of::<risk_hold_token_t>(), 16);
        assert_eq!(align_of::<risk_hold_token_t>(), 8);
        assert_eq!(offset_of!(risk_hold_token_t, gate_id), 0);
        assert_eq!(offset_of!(risk_hold_token_t, raw_token), 8);

        assert_eq!(size_of::<risk_replay_token_t>(), 24);
        assert_eq!(align_of::<risk_replay_token_t>(), 8);
        assert_eq!(offset_of!(risk_replay_token_t, has_logical_gate_id), 0);
        assert_eq!(offset_of!(risk_replay_token_t, logical_gate_id), 8);
        assert_eq!(offset_of!(risk_replay_token_t, raw_token), 16);

        assert_eq!(size_of::<risk_action_t>(), 32);
        assert_eq!(align_of::<risk_action_t>(), 8);

        assert_eq!(size_of::<risk_monitor_actions_t>(), 104);
        assert_eq!(align_of::<risk_monitor_actions_t>(), 8);
        assert_eq!(offset_of!(risk_monitor_actions_t, struct_size), 0);
        assert_eq!(offset_of!(risk_monitor_actions_t, len), 4);
        assert_eq!(offset_of!(risk_monitor_actions_t, actions), 8);

        assert_eq!(size_of::<risk_error_detail_t>(), 304);
        assert_eq!(align_of::<risk_error_detail_t>(), 8);
    }

    #[test]
    fn test_128bit_roundtrip_edge_cases() {
        let u_cases = [
            0_u128,
            1,
            u64::MAX as u128,
            (u64::MAX as u128) + 1,
            u128::MAX,
        ];
        for v in u_cases {
            let c = risk_u128_t::from_u128(v);
            assert_eq!(c.to_u128(), v);
        }

        let i_cases = [
            0_i128,
            1,
            -1,
            i128::from(i64::MIN),
            i128::from(i64::MAX),
            1_i128 << 64,
            -(1_i128 << 64),
            (1_i128 << 64) - 1,
            -(1_i128 << 64) - 1,
            i128::MIN,
            i128::MAX,
        ];
        for v in i_cases {
            let c = risk_i128_t::from_i128(v);
            assert_eq!(c.to_i128(), v);
        }
    }

    #[test]
    fn test_panic_poison_and_safe_destroy_on_pre_trade_and_admission_gate() {
        let mut pre: *mut risk_pre_trade_gate_t = core::ptr::null_mut();
        assert_eq!(
            // SAFETY: `pre` is a valid stack pointer for the output handle.
            unsafe { risk_pre_trade_gate_create(&mut pre) },
            RISK_STATUS_OK
        );
        assert!(!pre.is_null());

        // SAFETY: `pre` is non-null and uniquely owned in this test.
        let status = unsafe {
            guard::guard_mut(&mut (*pre).poisoned, || {
                panic!("injected test panic in pre_trade_gate");
            })
        };
        assert_eq!(status, RISK_STATUS_INTERNAL_PANIC);
        assert_eq!(
            // SAFETY: `pre` is a valid handle returned by `risk_pre_trade_gate_create`.
            unsafe { risk_pre_trade_gate_set_global_mode(pre, RISK_KILL_SWITCH_HALTED) },
            RISK_STATUS_POISONED
        );
        // SAFETY: `pre` is destroyed once at the end of its lifetime.
        unsafe { risk_pre_trade_gate_destroy(pre) };

        // AdmissionGate with active hold: panic -> POISONED -> destroy must NOT double-Drop or panic!
        let mut gate_cfg = risk_admission_gate_config_t {
            struct_size: size_of::<risk_admission_gate_config_t>() as u32,
            fill_subset_semantics: RISK_FILL_SUBSET_WORST_CASE,
            fee_treatment: RISK_FEE_TREATMENT_RESTING_FEES_INCLUDED,
            option_buyback_policy: RISK_OPTION_BUYBACK_COLLATERAL_DELTA,
            strict_cash_default_policy: RISK_STRICT_CASH_ALLOW_PRIVILEGED_ONLY,
            enable_privileged_cap: 0,
            has_logical_gate_id: 0,
            _pad: [0; 2],
            logical_gate_id: 0,
            cash_quantum: risk_u128_t::from_u128(1),
            accounts_capacity: 16,
            lines_capacity: 16,
            orders_capacity: 16,
            pending_holds_capacity: 4,
        };
        let tier = risk_linear_tier_t {
            floor_notional: risk_u128_t::from_u128(0),
            im_bps: 1_000,
            mm_bps: 500,
        };
        let mut gate: *mut risk_admission_gate_t = core::ptr::null_mut();
        assert_eq!(
            // SAFETY: All pointers are valid stack locals; `enable_privileged_cap == 0` permits NULL cap.
            unsafe {
                risk_admission_gate_create(&gate_cfg, &tier, 1, &mut gate, core::ptr::null_mut())
            },
            RISK_STATUS_OK
        );

        let ctx = risk_context_t {
            struct_size: size_of::<risk_context_t>() as u32,
            _pad: 0,
            venue_id: 1,
            account_id: 1,
            strategy_id: 1,
            underlying_id: 1,
            instrument_id: 1,
        };
        let order = risk_new_order_input_t {
            struct_size: size_of::<risk_new_order_input_t>() as u32,
            kind: RISK_INSTRUMENT_LINEAR_FUTURE_OR_PERP,
            side: RISK_SIDE_BUY,
            is_cancel: 0,
            reduce_only: 0,
            trigger: 0,
            _pad: 0,
            instrument_id: 1,
            qty_lots: 10,
            limit_price_ticks: risk_u128_t::from_u128(100),
            lot_size: risk_u128_t::from_u128(1),
            contract_num: risk_u128_t::from_u128(1),
            contract_den: risk_u128_t::from_u128(1),
            mark_price_ticks: risk_u128_t::from_u128(100),
            index_price_ticks: risk_u128_t::from_u128(100),
            tick_size: risk_u128_t::from_u128(1),
        };
        let snap = risk_account_snapshot_t {
            struct_size: size_of::<risk_account_snapshot_t>() as u32,
            has_positions_version: 0,
            _pad: [0; 3],
            positions_version: 0,
            cash_quanta: risk_i128_t::from_i128(10_000),
            collateral_quanta: risk_i128_t::from_i128(10_000),
            base_quanta: risk_i128_t::from_i128(0),
            positions: core::ptr::null(),
            positions_len: 0,
            pool_id: 0,
            isolated: core::ptr::null(),
            isolated_len: 0,
            liquidation_price: None,
            liquidation_user_data: core::ptr::null_mut(),
        };
        let fee = risk_fee_model_config_t {
            struct_size: size_of::<risk_fee_model_config_t>() as u32,
            kind: RISK_FEE_ZERO,
            ..Default::default()
        };
        let mut hold_res = risk_hold_result_t {
            struct_size: size_of::<risk_hold_result_t>() as u32,
            ..Default::default()
        };
        assert_eq!(
            // SAFETY: All input/output pointers are valid stack locals; empty scope slice `(NULL, 0)` is allowed.
            unsafe {
                risk_admission_gate_reserve(
                    gate,
                    &ctx,
                    &order,
                    &snap,
                    core::ptr::null(),
                    0,
                    &fee,
                    core::ptr::null(),
                    1,
                    &mut hold_res,
                )
            },
            RISK_STATUS_OK
        );
        assert_eq!(hold_res.approved, 1);

        // Poison the gate while an active AdmissionHold sits in hold_slots.
        // SAFETY: `gate` is non-null and uniquely owned in this test.
        let status = unsafe {
            guard::guard_mut(&mut (*gate).poisoned, || {
                panic!("injected test panic in admission_gate");
            })
        };
        assert_eq!(status, RISK_STATUS_INTERNAL_PANIC);
        assert_eq!(
            // SAFETY: `gate` is a valid poisoned handle.
            unsafe {
                risk_admission_gate_update_mark(
                    gate,
                    1,
                    risk_u128_t::from_u128(100),
                    risk_u128_t::from_u128(100),
                )
            },
            RISK_STATUS_POISONED
        );
        let mut detail = risk_error_detail_t::default();
        // SAFETY: `detail` is a valid stack local with initialized `struct_size`.
        let detail_rc = unsafe { risk_last_error_detail(&mut detail) };
        assert_eq!(detail_rc, RISK_STATUS_OK);
        assert_eq!(detail.status, RISK_STATUS_POISONED);

        // Must free cleanly without triggering AdmissionHold's debug Drop panic.
        // SAFETY: `gate` is destroyed once at the end of its lifetime.
        unsafe { risk_admission_gate_destroy(gate) };

        // Also test invalid struct_size on creation.
        gate_cfg.struct_size = 4;
        assert_eq!(
            // SAFETY: All pointers are valid stack locals.
            unsafe {
                risk_admission_gate_create(&gate_cfg, &tier, 1, &mut gate, core::ptr::null_mut())
            },
            RISK_STATUS_INVALID_STRUCT_SIZE
        );
    }

    #[test]
    fn test_consecutive_failures_do_not_leak_stale_tls_error_detail() {
        let mut gate: *mut risk_admission_gate_t = core::ptr::null_mut();
        let bad_cfg = risk_admission_gate_config_t {
            struct_size: size_of::<risk_admission_gate_config_t>() as u32,
            fill_subset_semantics: RISK_FILL_SUBSET_WORST_CASE,
            fee_treatment: RISK_FEE_TREATMENT_RESTING_FEES_INCLUDED,
            option_buyback_policy: RISK_OPTION_BUYBACK_COLLATERAL_DELTA,
            strict_cash_default_policy: RISK_STRICT_CASH_ALLOW_PRIVILEGED_ONLY,
            enable_privileged_cap: 0,
            has_logical_gate_id: 0,
            _pad: [0; 2],
            logical_gate_id: 0,
            cash_quantum: risk_u128_t::from_u128(1),
            accounts_capacity: usize::MAX,
            lines_capacity: 16,
            orders_capacity: 16,
            pending_holds_capacity: 4,
        };
        let tier = risk_linear_tier_t {
            floor_notional: risk_u128_t::from_u128(0),
            im_bps: 1_000,
            mm_bps: 500,
        };
        assert_eq!(
            // SAFETY: All pointers are valid stack locals.
            unsafe {
                risk_admission_gate_create(&bad_cfg, &tier, 1, &mut gate, core::ptr::null_mut())
            },
            RISK_STATUS_INVALID_CONFIG
        );
        let mut d1 = risk_error_detail_t::default();
        // SAFETY: `d1` is a valid stack local with initialized `struct_size`.
        assert_eq!(unsafe { risk_last_error_detail(&mut d1) }, RISK_STATUS_OK);
        assert_eq!(d1.status, RISK_STATUS_INVALID_CONFIG);
        // SAFETY: `d1.message` is NUL-terminated by `risk_last_error_detail`.
        let msg1 = unsafe { core::ffi::CStr::from_ptr(d1.message.as_ptr()) }
            .to_str()
            .unwrap()
            .to_owned();
        assert!(msg1.contains("capacity exceeds"), "unexpected msg1: {msg1}");

        // Second failure with the SAME status code via guard_call without explicit detail
        // must clear the prior message and report the generic default message instead.
        let rc2 = guard::guard_call(|| Err(RISK_STATUS_INVALID_CONFIG));
        assert_eq!(rc2, RISK_STATUS_INVALID_CONFIG);
        let mut d2 = risk_error_detail_t::default();
        // SAFETY: `d2` is a valid stack local with initialized `struct_size`.
        assert_eq!(unsafe { risk_last_error_detail(&mut d2) }, RISK_STATUS_OK);
        assert_eq!(d2.status, RISK_STATUS_INVALID_CONFIG);
        // SAFETY: `d2.message` is NUL-terminated by `risk_last_error_detail`.
        let msg2 = unsafe { core::ffi::CStr::from_ptr(d2.message.as_ptr()) }
            .to_str()
            .unwrap()
            .to_owned();
        assert_ne!(msg1, msg2, "stale TLS message leaked across calls");
        assert_eq!(msg2, "risk-ffi operation failed");
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "invokes cbindgen subprocess blocked by Miri isolation; covered by make ffi-header-check"
    )]
    fn test_cbindgen_header_has_zero_drift() {
        let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let header_path = manifest_dir.join("include/risk.h");
        let config_path = manifest_dir.join("cbindgen.toml");
        if !header_path.exists() {
            panic!("missing checked-in header at {}", header_path.display());
        }
        let tmp =
            std::env::temp_dir().join(format!("risk_ffi_header_drift_{}.h", std::process::id()));
        let output = std::process::Command::new("cbindgen")
            .arg("--config")
            .arg(&config_path)
            .arg("--crate")
            .arg("risk-ffi")
            .arg("--output")
            .arg(&tmp)
            .current_dir(manifest_dir.parent().expect("workspace root"))
            .output();
        match output {
            Ok(out) => {
                assert!(
                    out.status.success(),
                    "cbindgen failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
                let generated = std::fs::read_to_string(&tmp).expect("read generated header");
                let _ = std::fs::remove_file(&tmp);
                let checked_in =
                    std::fs::read_to_string(&header_path).expect("read checked-in header");
                assert_eq!(
                    checked_in, generated,
                    "risk-ffi/include/risk.h is out of sync with cbindgen output; run `make ffi-header`"
                );
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Skip only if cbindgen binary is not installed in a minimal downstream build environment.
            }
            Err(e) => panic!("failed to invoke cbindgen: {e}"),
        }
    }
}
