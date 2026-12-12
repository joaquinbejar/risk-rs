use super::config::{
    AdmissionGateConfig, DEFAULT_RULE_CACHE_SETS, PendingHold, RULE_CACHE_WAYS, RuleCacheTag,
};
use super::gate::AdmissionGate;
use crate::SellFeeBound;
use crate::incremental::LinearTierTable;
use crate::limits::{ScopeAggregateThresholds, ScopeLimits};
use crate::types::{
    AccountId, InstrumentId, InstrumentKind, RejectReason, RiskContext, ScopeKey, Side, StrategyId,
    UnderlyingId, VenueId,
};

#[test]
fn rule_cache_tag_size_and_compact_footprint() {
    assert!(core::mem::size_of::<RuleCacheTag>() <= 64);

    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let mut gate = AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone())
        .unwrap()
        .0;
    assert_eq!(
        gate.rule_cache_tags.len(),
        DEFAULT_RULE_CACHE_SETS * RULE_CACHE_WAYS
    );
    assert_eq!(gate.rule_cache_lru.len(), DEFAULT_RULE_CACHE_SETS);
    assert!(gate.rule_cache_bodies.is_empty());
    assert_eq!(gate.rule_cache_bodies_len, 0);
    assert_eq!(gate.rule_cache_generation, 1);
    assert_eq!(
        gate.rule_cache_tags.capacity() * core::mem::size_of::<RuleCacheTag>()
            + gate.rule_cache_lru.capacity(),
        DEFAULT_RULE_CACHE_SETS * RULE_CACHE_WAYS * core::mem::size_of::<RuleCacheTag>()
            + DEFAULT_RULE_CACHE_SETS
    );

    // Configured capacities scale set count up to 4_096 sets (16_384 ways).
    let sized_gate = AdmissionGate::with_capacities(
        AdmissionGateConfig::default(),
        tiers,
        16_384,
        16_384,
        16_384,
        16_384,
    )
    .unwrap()
    .0;
    assert_eq!(sized_gate.rule_cache_lru.len(), 4_096);
    assert_eq!(sized_gate.rule_cache_tags.len(), 4_096 * RULE_CACHE_WAYS);

    gate.reserve_rule_cache_capacity(131_072);
    assert_eq!(gate.rule_cache_tags.len(), 131_072);
    assert_eq!(gate.rule_cache_lru.len(), 32_768);
    let probe_bytes = gate.rule_cache_tags.capacity() * core::mem::size_of::<RuleCacheTag>()
        + gate.rule_cache_lru.capacity();
    assert!(
        probe_bytes <= 131_072 * 64 + 32_768,
        "131k-slot rule cache probe footprint exceeded ~8 MiB: {probe_bytes} bytes"
    );
    assert!(gate.rule_cache_bodies.is_empty());

    let cloned = gate.clone();
    assert_eq!(cloned.rule_cache_tags.len(), gate.rule_cache_tags.len());
    assert_eq!(cloned.rule_cache_lru.len(), gate.rule_cache_lru.len());
    assert_eq!(cloned.rule_cache_mask, gate.rule_cache_mask);
    assert!(cloned.rule_cache_bodies.capacity() >= gate.rule_cache_bodies.capacity());
    assert!(cloned.rule_cache_free_bodies.capacity() >= gate.rule_cache_free_bodies.capacity());
    assert_eq!(cloned.rule_cache_bodies_len, 0);
    assert_eq!(cloned.rule_cache_generation, 1);
}

#[test]
fn rule_cache_direct_body_reuse_pre_reserve_and_epoch_reset() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let mut gate = AdmissionGate::new(AdmissionGateConfig::default(), tiers)
        .unwrap()
        .0;
    gate.reserve_rule_cache_with_bodies(8_192, 4_096);
    assert_eq!(gate.rule_cache_tags.len(), 8_192);
    assert!(gate.rule_cache_bodies.capacity() >= 4_096);
    let bodies_ptr_before = gate.rule_cache_bodies.as_ptr();
    let bodies_cap_before = gate.rule_cache_bodies.capacity();

    // NOOP contexts store RULE_BODY_NOOP and allocate 0 bodies.
    for s in 1..=500_u64 {
        let c = RiskContext {
            venue: VenueId(1),
            account: AccountId(1),
            strategy: StrategyId(s),
            underlying: UnderlyingId(1),
            instrument: InstrumentId(1),
        };
        assert!(gate.get_or_compile_rule(&c).is_none());
    }
    assert_eq!(gate.rule_cache_bodies_len, 0);

    // First-touch contexts with distinct limits cause 0 body reallocations after reserve_rule_cache_with_bodies.
    for s in 1..=3_000_u64 {
        gate.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Strategy(StrategyId(s)),
                ScopeLimits {
                    aggregates: ScopeAggregateThresholds {
                        max_open_orders: Some(10),
                        ..ScopeAggregateThresholds::default()
                    },
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
    }
    for s in 1..=3_000_u64 {
        let c = RiskContext {
            venue: VenueId(1),
            account: AccountId(1),
            strategy: StrategyId(s),
            underlying: UnderlyingId(1),
            instrument: InstrumentId(1),
        };
        assert!(gate.get_or_compile_rule(&c).is_some());
    }
    let gen_before = gate.rule_cache_generation;
    assert_eq!(gate.rule_cache_bodies.as_ptr(), bodies_ptr_before);
    assert_eq!(gate.rule_cache_bodies.capacity(), bodies_cap_before);
    assert!(gate.rule_cache_bodies_len <= 3_000);

    // Epoch change bumps rule_cache_generation and resets rule_cache_bodies_len in O(1) while retaining capacity.
    gate.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Global,
            ScopeLimits {
                max_order_qty: Some(100),
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    let c1 = RiskContext {
        venue: VenueId(1),
        account: AccountId(1),
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument: InstrumentId(1),
    };
    assert_eq!(gate.get_or_compile_rule(&c1), Some(0));
    assert_eq!(gate.rule_cache_generation, gen_before + 1);
    assert_eq!(gate.rule_cache_bodies_len, 1);
    assert_eq!(gate.rule_cache_bodies.as_ptr(), bodies_ptr_before);
    assert_eq!(gate.rule_cache_bodies.capacity(), bodies_cap_before);

    // Force heavy evictions (10,000 contexts in 8,192 slots) and alternating NOOP/non-NOOP:
    // body pool never grows beyond tag count.
    gate.hierarchy_mut()
        .set_scope_limits(ScopeKey::Global, ScopeLimits::default())
        .unwrap();
    for s in 1..=10_000_u64 {
        let c = RiskContext {
            venue: VenueId(1),
            account: AccountId(if s % 5 == 0 { 999 } else { 1 }),
            strategy: StrategyId(s),
            underlying: UnderlyingId(1),
            instrument: InstrumentId(1),
        };
        let res = gate.get_or_compile_rule(&c);
        if s <= 3_000 {
            assert!(res.is_some());
        } else {
            assert!(res.is_none());
        }
    }
    assert!(
        gate.rule_cache_bodies_len <= gate.rule_cache_tags.len(),
        "body pool grew beyond tag count: {} vs {}",
        gate.rule_cache_bodies_len,
        gate.rule_cache_tags.len()
    );
}

#[test]
fn mint_token_wraps_generation_without_zero_and_encodes_slot() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let mut gate = AdmissionGate::new(AdmissionGateConfig::default(), tiers)
        .unwrap()
        .0;

    let (t1, ng1) = gate.mint_token(42).unwrap();
    assert_ne!(t1, 0);
    assert_eq!(t1 & 0x00FF_FFFF, 42);
    assert_eq!(t1 & 0xFFFF_FFFF_FF00_0000, 1_u64 << 24);
    assert_eq!(ng1, 2);

    // Slot >= 2^24 is rejected with ArithmeticOverflow.
    assert_eq!(
        gate.mint_token(1 << 24).unwrap_err(),
        RejectReason::ArithmeticOverflow
    );

    // Reserve and rollback once so slot 0 exists in `pending_holds`, then drive 40-bit wrap.
    gate.pending_holds.push(PendingHold {
        token: 0,
        next_gen: 0x0000_00FF_FFFF_FFFF,
        account: AccountId(1),
        acct_slot: 0,
        instrument: InstrumentId(1),
        line_slot: 0,
        kind: InstrumentKind::LinearFutureOrPerp,
        side: Side::Buy,
        qty_lots: 1,
        limit_price_ticks: 100,
        mark_price_ticks: 100,
        index_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
        order_notional: 100,
        scope_chain: RiskContext {
            venue: VenueId(1),
            account: AccountId(1),
            strategy: StrategyId(1),
            underlying: UnderlyingId(1),
            instrument: InstrumentId(1),
        }
        .scope_chain(),
        frag_loss_quanta: 0,
        raw_loss_quanta: 0,
        d_lot: 0,
        per_lot_fee_slack: 0,
        sell_fee_bound: SellFeeBound::NonIncreasing,
        res_excluded: false,
        res_quanta: 0,
        buyback_reserved_cash: 0,
        replaces_order: None,
        delta_open_orders: 0,
        reserved_cash: 0,
        reserved_base: 0,
        delta_reserved_cash: 0,
        delta_reserved_base: 0,
        delta_spot_res_cash: 0,
        delta_buyback_cash: 0,
        delta_buys: 0,
        delta_sells: 0,
        delta_frag_loss: 0,
        delta_raw_loss_pos: 0,
        delta_cash_buy: 0,
        delta_cash_sell: 0,
        mark_seq: 0,
        applied_scope_notional: 0,
        inst_lots_slots: [usize::MAX; 6],
        in_pending_scope_ledger: false,
        active: false,
        prev_in_line: None,
        next_in_line: None,
        prev_resize_for_live: None,
        next_resize_for_live: None,
        linked_live_slot: None,
    });

    let (t_max, ng_after_max) = gate.mint_token(0).unwrap();
    assert_eq!(
        t_max & 0xFFFF_FFFF_FF00_0000,
        0x0000_00FF_FFFF_FFFF_u64 << 24
    );
    assert_eq!(t_max & 0x00FF_FFFF, 0);
    assert_eq!(ng_after_max, 1_u64 << 40);

    let (t_wrap, ng_after_wrap) = gate.mint_token(0).unwrap();
    assert_ne!(t_wrap, 0);
    assert_eq!(t_wrap & 0x00FF_FFFF, 0);
    assert!(ng_after_wrap > ng_after_max);

    // Even when gen40 == 0 on slot 0, raw_token == 0 is skipped regardless of gate_id.
    gate.pending_holds[0].next_gen = 1_u64 << 40;
    let (t_nonzero, ng_nonzero) = gate.mint_token(0).unwrap();
    assert_eq!(t_nonzero, 1_u64 << 24);
    assert_eq!(ng_nonzero, (1_u64 << 40) + 2);
}
