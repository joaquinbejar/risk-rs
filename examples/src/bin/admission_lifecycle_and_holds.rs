//! Example 2: Transactional AdmissionGate hold lifecycle (reserve, resize, commit,
//! rollback_token, rollback_replay_token, pending cancel, fills, and privileged closeout).

use risk_examples::{DemoHost, demo_context, perp_order, perp_position};
use risk_rs::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let tiers = LinearTierTable::flat(1_000, 500, 1)?; // 10% IM, 5% MM
    let cfg = AdmissionGateConfig::with_capacities(64).with_logical_gate_id(42);
    let (mut gate, cap_opt) = AdmissionGate::new(cfg, tiers)?;
    let cap = cap_opt.expect("privileged cap minted");

    let ctx = demo_context(7, 1);
    gate.pre_register(ctx.account, &ctx.scope_chain());
    let host = DemoHost::new(50_000, vec![perp_position(1, 0, 1_000)]);

    // 1. Reserve and recover via durable ReplayToken
    let o1 = perp_order(1, Side::Buy, 10, 1_000, 1_000);
    let hold1 = gate
        .reserve(
            &ctx,
            &o1,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(100),
        )
        .map_err(|r| format!("reserve failed: {r:?}"))?;
    let replay_tok = hold1.replay_token();
    core::mem::forget(hold1); // Simulate crash before commit
    assert!(gate.rollback_replay_token(replay_tok));
    assert_eq!(gate.account_reserved(ctx.account), (0, 0));

    // 2. Reserve -> commit -> resize -> partial fill -> PendingCancel -> release
    let hold2 = gate
        .reserve_with_positions_version(
            &ctx,
            &o1,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(200),
            1,
        )
        .map_err(|r| format!("reserve failed: {r:?}"))?;
    let oid = OrderId(9001);
    gate.try_commit(hold2, oid)
        .map_err(|r| format!("try_commit failed: {r:?}"))?;

    let old_shape = OrderShape {
        side: Side::Buy,
        qty_lots: 10,
        limit_price_ticks: 1_000,
        reduce_only: false,
        trigger: false,
    };
    let new_shape = OrderShape {
        side: Side::Buy,
        qty_lots: 15,
        limit_price_ticks: 1_000,
        reduce_only: false,
        trigger: false,
    };
    let hold_resize = gate
        .resize_with_positions_version(
            &ctx,
            oid,
            &old_shape,
            &new_shape,
            &host,
            &host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(300),
            1,
        )
        .map_err(|r| format!("resize failed: {r:?}"))?;
    gate.commit(hold_resize, oid);

    gate.on_fill(oid, 5, -5_000, 0);
    gate.mark_pending_cancel(oid)?;
    assert_eq!(
        gate.scope_orders()
            .open_orders(ScopeKey::Account(ctx.account)),
        1
    );
    gate.release(oid);
    assert_eq!(gate.account_reserved(ctx.account), (0, 0));
    assert_eq!(
        gate.scope_orders()
            .open_orders(ScopeKey::Account(ctx.account)),
        0
    );

    // 3. Privileged closeout bypass with PrivilegedCap
    let short_host = DemoHost::new(10_000, vec![perp_position(1, -20, 1_000)]);
    let close_ord = perp_order(1, Side::Buy, 20, 1_000, 1_000);
    let priv_hold = gate
        .evaluate_privileged(
            &cap,
            PrivilegedOrigin::LiquidationCloseout,
            &ctx,
            &close_ord,
            &short_host,
            &ZeroFeeModel,
        )
        .map_err(|r| format!("privileged failed: {r:?}"))?;
    gate.rollback(priv_hold);

    println!("admission_lifecycle_and_holds: ok");
    Ok(())
}
