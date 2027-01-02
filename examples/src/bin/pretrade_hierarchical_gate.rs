//! Example 1: 6-level hierarchical pre-trade gate, compiled rules, price bands, and OTR.

use risk_examples::{DemoHost, demo_context, perp_order};
use risk_rs::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 1. Single-level PreTradeGate check
    let mut pre = PreTradeGate::new();
    pre.set_limits(
        1,
        OrderLimits {
            max_order_qty: Some(50),
            max_position_abs: Some(100),
            max_open_orders: Some(8),
        },
    );
    let ok = pre.evaluate(&OrderCheckInput {
        instrument_id: 1,
        side: Side::Buy,
        qty: 20,
        current_position: 30,
        open_orders: 1,
        resting_reducing: 0,
    });
    assert_eq!(ok, RiskVerdict::Approved);

    // 2. 6-level HierarchicalGate: Global -> Venue -> Account -> Strategy -> Underlying -> Instrument
    let mut gate = HierarchicalGate::new();
    gate.set_scope_limits(
        ScopeKey::Global,
        ScopeLimits {
            max_order_qty: Some(40),
            price_band_bps: Some(500),
            max_md_age_ns: Some(2_000_000_000),
            ..ScopeLimits::default()
        },
    )?;
    gate.set_scope_limits(
        ScopeKey::Account(AccountId(1)),
        ScopeLimits {
            max_order_qty: Some(100), // Parent Global (40) still dominates!
            aggregates: ScopeAggregateThresholds {
                max_open_orders: Some(4),
                max_gross_notional: Some(1_000_000),
                max_leverage_bps: Some(50_000),
                ..ScopeAggregateThresholds::default()
            },
            otr: Some(OtrConfig {
                free_allowance: 5,
                max_ratio: 10,
                exempt_reduce_only: true,
            }),
            ..ScopeLimits::default()
        },
    )?;

    let ctx = demo_context(1, 1);
    let mut ledger = ScopeOrderLedger::new();
    ledger.register_scope_chain(&ctx.scope_chain(), ctx.instrument);

    let host = DemoHost::new(500_000, vec![]);
    let compiled = gate.compile_rule(&ctx);
    let quote = ReferenceQuote {
        index_ticks: 1_000,
        mark_ticks: Some(1_000),
        best_bid_ticks: Some(999),
        best_ask_ticks: Some(1_001),
        timestamp: TimestampNs(9_500_000_000),
        ..ReferenceQuote::default()
    };
    let now = TimestampNs(10_000_000_000);

    let valid_order = perp_order(1, Side::Buy, 25, 1_020, 1_000);
    assert_eq!(
        gate.evaluate_compiled(
            &compiled,
            &ctx,
            &valid_order,
            0,
            0,
            &host,
            &ledger,
            Some(&quote),
            now,
            false,
        ),
        RiskVerdict::Approved
    );

    // Global max_order_qty=40 cannot be relaxed by Account max_order_qty=100
    let oversized_order = perp_order(1, Side::Buy, 45, 1_000, 1_000);
    assert_eq!(
        gate.evaluate_compiled(
            &compiled,
            &ctx,
            &oversized_order,
            0,
            0,
            &host,
            &ledger,
            Some(&quote),
            now,
            false,
        ),
        RiskVerdict::Rejected(RejectReason::OrderQtyExceeded)
    );

    // Fat-finger price band check (600 bps > 500 bps)
    let fat_finger = perp_order(1, Side::Buy, 10, 1_060, 1_000);
    assert_eq!(
        gate.evaluate_compiled(
            &compiled,
            &ctx,
            &fat_finger,
            0,
            0,
            &host,
            &ledger,
            Some(&quote),
            now,
            false,
        ),
        RiskVerdict::Rejected(RejectReason::PriceBandExceeded)
    );

    println!("pretrade_hierarchical_gate: ok");
    Ok(())
}
