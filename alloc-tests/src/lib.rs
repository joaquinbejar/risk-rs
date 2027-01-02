//! Zero-heap-allocation guard suite (**I10**) using a counting `GlobalAlloc`.

#[cfg(test)]
mod tests {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use risk_rs::{
        AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
        BucketedSlidingWindow, FeeTreatment, FillSubsetSemantics, HierarchicalGate,
        IncrementalAccountCache, InstrumentId, InstrumentKind, LinearTierTable, NewOrderInput,
        OpenOrderLimit, OrderCheckInput, OrderId, OrderLimits, OrderShape, PositionEntry,
        PreTradeGate, RestingOrderExposure, RingSlidingWindow, RiskContext, RiskError,
        ScaledTokenBucket, ScopeAggregateThresholds, ScopeExposureView, ScopeKey, ScopeLimits,
        ScopeOrderLedger, Side, StrategyId, TimestampNs, UnderlyingId, VenueId, ZeroFeeModel,
    };

    struct CountingAllocator;

    static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);

    unsafe impl GlobalAlloc for CountingAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            unsafe { System.alloc(layout) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            unsafe { System.realloc(ptr, layout, new_size) }
        }
    }

    #[global_allocator]
    static GLOBAL: CountingAllocator = CountingAllocator;

    struct StaticHost {
        pos: [PositionEntry; 1],
    }

    impl AccountExposureView for StaticHost {
        fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
            Ok(1_000_000)
        }
        fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
            Ok(1_000_000)
        }
        fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
            Ok(1_000_000)
        }
        fn position_lots(&self, _: AccountId, _: InstrumentId) -> Result<i64, RiskError> {
            Ok(10)
        }
        fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
            Ok(1_000)
        }
        fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> {
            Ok(&self.pos)
        }
    }

    impl ScopeExposureView for StaticHost {
        fn scope_position_lots(&self, _: ScopeKey, _: InstrumentId) -> Result<i64, RiskError> {
            Ok(10)
        }
        fn scope_gross_notional(&self, _: ScopeKey) -> Result<i128, RiskError> {
            Ok(1_000)
        }
        fn scope_net_notional(&self, _: ScopeKey) -> Result<i128, RiskError> {
            Ok(1_000)
        }
        fn scope_equity_quanta(&self, _: ScopeKey) -> Result<Option<i128>, RiskError> {
            Ok(Some(1_000_000))
        }
    }

    #[test]
    fn fast_paths_perform_zero_heap_allocations() {
        let mut pre_gate = PreTradeGate::new();
        pre_gate.set_limits(
            1,
            OrderLimits {
                max_order_qty: Some(100),
                max_position_abs: Some(500),
                max_open_orders: Some(32),
            },
        );
        let pre_in = OrderCheckInput {
            instrument_id: 1,
            side: Side::Buy,
            qty: 10,
            current_position: 20,
            open_orders: 1,
            resting_reducing: 0,
        };

        let mut h_gate = HierarchicalGate::new();
        h_gate
            .set_scope_limits(
                ScopeKey::Account(AccountId(1)),
                ScopeLimits {
                    max_order_qty: Some(100),
                    aggregates: ScopeAggregateThresholds {
                        max_open_orders: Some(32),
                        ..ScopeAggregateThresholds::default()
                    },
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
        let ctx = RiskContext {
            venue: VenueId(1),
            account: AccountId(1),
            strategy: StrategyId(1),
            underlying: UnderlyingId(1),
            instrument: InstrumentId(1),
        };
        let ord = NewOrderInput {
            instrument_id: InstrumentId(1),
            kind: InstrumentKind::LinearFutureOrPerp,
            side: Side::Buy,
            qty_lots: 5,
            limit_price_ticks: 100,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            mark_price_ticks: 100,
            index_price_ticks: 100,
            tick_size: 1,
            is_cancel: false,
            reduce_only: false,
            trigger: false,
        };
        let host = StaticHost {
            pos: [PositionEntry {
                instrument_id: InstrumentId(1),
                kind: InstrumentKind::LinearFutureOrPerp,
                position_lots: 10,
                basis_quanta: 1_000,
                mark_price_ticks: 100,
                index_price_ticks: 100,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                tick_size: 1,
            }],
        };
        let mut ledger = ScopeOrderLedger::new();
        for s in ctx.scope_chain() {
            ledger.register_scope(s);
        }

        let mut ring = RingSlidingWindow::new(16, 1_000_000, true).unwrap();
        let mut bucket = BucketedSlidingWindow::new(1_000, 60_000_000, 64, true).unwrap();
        let mut token = ScaledTokenBucket::new(100, 50, TimestampNs(0), true).unwrap();

        let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
        let mut cache = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache.rebuild(&host.pos, &[], 0);

        let (mut adm, _cap) =
            AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
        adm.pre_register(AccountId(1), &ctx.scope_chain());

        // Scoped AdmissionGate with dense + sparse pre-registered scopes and active pending holds.
        let (mut adm_scoped, _cap_s) =
            AdmissionGate::new(AdmissionGateConfig::default(), tiers).unwrap();
        let dense_ctx = ctx;
        let sparse_ctx = RiskContext {
            venue: VenueId(5_000),
            account: AccountId(5_000),
            strategy: StrategyId(5_000),
            underlying: UnderlyingId(5_000),
            instrument: InstrumentId(5_000),
        };
        let sparse_ord = NewOrderInput {
            instrument_id: InstrumentId(5_000),
            ..ord
        };
        for &(c, a) in &[(dense_ctx, AccountId(1)), (sparse_ctx, AccountId(5_000))] {
            let scope_lim = ScopeLimits {
                max_order_qty: Some(1_000),
                aggregates: ScopeAggregateThresholds {
                    max_open_orders: Some(1_000),
                    max_position_abs: Some(10_000),
                    max_gross_notional: Some(1_000_000_000),
                    max_net_notional: Some(1_000_000_000),
                    max_leverage_bps: Some(100_000),
                    open_order_limit: Some(OpenOrderLimit {
                        limit: 1_000,
                        protective_threshold: Some(500),
                        reserved_slots: 10,
                    }),
                },
                ..ScopeLimits::default()
            };
            for s in c.scope_chain() {
                adm_scoped
                    .hierarchy_mut()
                    .set_scope_limits(s, scope_lim)
                    .unwrap();
            }
            adm_scoped.pre_register(a, &c.scope_chain());
        }
        // Keep an active pending hold on dense_ctx before measuring so check_pending_scope_aggregates runs.
        let active_bg_hold = adm_scoped
            .reserve(
                &dense_ctx,
                &ord,
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();

        // Issue #53: 64 pre-registered sparse instruments (id >= 1_000_000), rolling window of 64 orders,
        // and AdmissionGateConfig::with_capacities + reserve_order_capacity.
        let (mut adm_sparse_64, _) = AdmissionGate::new(
            AdmissionGateConfig::with_capacities(256),
            LinearTierTable::flat(1_000, 500, 1).unwrap(),
        )
        .unwrap();
        adm_sparse_64.reserve_order_capacity(64);
        let sparse_acct = AccountId(1_000_001);
        adm_sparse_64.register_scope(ScopeKey::Venue(VenueId(1)));
        for s_id in 1..=128_u64 {
            adm_sparse_64.register_scope(ScopeKey::Strategy(StrategyId(s_id)));
        }
        adm_sparse_64.register_scope(ScopeKey::Underlying(UnderlyingId(1)));
        let sparse_insts: Vec<InstrumentId> =
            (0..64_u64).map(|i| InstrumentId(1_000_000 + i)).collect();
        adm_sparse_64.pre_register_instruments(sparse_acct, &sparse_insts);
        let sparse_positions: Vec<PositionEntry> = sparse_insts
            .iter()
            .map(|&inst| PositionEntry {
                instrument_id: inst,
                kind: InstrumentKind::LinearFutureOrPerp,
                position_lots: 2,
                basis_quanta: 200,
                mark_price_ticks: 100,
                index_price_ticks: 100,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                tick_size: 1,
            })
            .collect();
        struct Sparse64Host {
            pos: Vec<PositionEntry>,
        }
        impl AccountExposureView for Sparse64Host {
            fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
                Ok(10_000_000)
            }
            fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
                Ok(10_000_000)
            }
            fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
                Ok(10_000_000)
            }
            fn position_lots(&self, _: AccountId, _: InstrumentId) -> Result<i64, RiskError> {
                Ok(2)
            }
            fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
                Ok(200)
            }
            fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> {
                Ok(&self.pos)
            }
        }
        impl ScopeExposureView for Sparse64Host {
            fn scope_position_lots(&self, _: ScopeKey, _: InstrumentId) -> Result<i64, RiskError> {
                Ok(2)
            }
            fn scope_gross_notional(&self, _: ScopeKey) -> Result<i128, RiskError> {
                Ok(12_800)
            }
            fn scope_net_notional(&self, _: ScopeKey) -> Result<i128, RiskError> {
                Ok(12_800)
            }
            fn scope_equity_quanta(&self, _: ScopeKey) -> Result<Option<i128>, RiskError> {
                Ok(Some(10_000_000))
            }
        }
        let sparse_host = Sparse64Host {
            pos: sparse_positions,
        };

        // Issue #148: mixed-mark position-less IncrementalAccountCache with reserve_resting_capacity
        // performs 0 heap allocations across rebuild, mixed-mark apply_order across multiple lines,
        // remove_order triggering pairing-heap materialization, and on_fill.
        let mut cache_posless = IncrementalAccountCache::new(
            AccountId(77),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            LinearTierTable::flat(1_000, 500, 1).unwrap(),
        )
        .unwrap();
        cache_posless.reserve_resting_capacity(2_048);
        let mut initial_posless_orders: Vec<RestingOrderExposure> = Vec::with_capacity(64);
        for line_i in 0..8_u64 {
            for mark_off in 0..4_u128 {
                initial_posless_orders.push(RestingOrderExposure {
                    instrument_id: InstrumentId(100 + line_i),
                    kind: InstrumentKind::Spot,
                    side: Side::Sell,
                    qty_lots: 2,
                    limit_price_ticks: 90,
                    mark_price_ticks: 100 + mark_off,
                    index_price_ticks: 100 + mark_off,
                    lot_size: 1,
                    contract_num: 1,
                    contract_den: 1,
                    tick_size: 1,
                    frag_loss_quanta: 0,
                    raw_loss_quanta: 0,
                    res_excluded: false,
                    res_quanta: 0,
                });
            }
        }
        cache_posless.rebuild(&[], &initial_posless_orders, 1);

        // Issue #139 (R12-01) & #148 (N12-02): uniform distinct-limit book + high-quote 2-node
        // promote/collapse cycle (posless and positioned) after reserve_resting_capacity /
        // reserve_resting_capacity_with_mark_pairs.
        let mut cache_r12_posless = IncrementalAccountCache::new(
            AccountId(78),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            LinearTierTable::flat(1_000, 500, 1).unwrap(),
        )
        .unwrap();
        cache_r12_posless.reserve_resting_capacity(1_280);
        let mut cache_r12_positioned = IncrementalAccountCache::new(
            AccountId(79),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            LinearTierTable::flat(1_000, 500, 1).unwrap(),
        )
        .unwrap();
        cache_r12_positioned.reserve_resting_capacity_with_mark_pairs(1_280, 16);
        let uniform_1k: Vec<RestingOrderExposure> = (0..1_000_usize)
            .map(|i| RestingOrderExposure {
                instrument_id: InstrumentId(1),
                kind: InstrumentKind::LinearFutureOrPerp,
                side: Side::Buy,
                qty_lots: 1,
                limit_price_ticks: 1 + (i as u128),
                mark_price_ticks: 100,
                index_price_ticks: 100,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                tick_size: 1,
                frag_loss_quanta: 0,
                raw_loss_quanta: 0,
                res_excluded: false,
                res_quanta: 0,
            })
            .collect();
        let quote_hi_r12 = RestingOrderExposure {
            limit_price_ticks: 60,
            mark_price_ticks: 101,
            index_price_ticks: 101,
            ..uniform_1k[0]
        };
        cache_r12_posless.rebuild(&[], &uniform_1k, 1);
        cache_r12_positioned.rebuild(&host.pos, &uniform_1k, 1);

        // Issue #148 (N13-01): 600 uniform position-less lines x 5 buys at mark 100, then
        // apply_order one Buy at mark 101 per line -> 1,200 live MarkPairNodes across all lines.
        let mut cache_n13_multiline = IncrementalAccountCache::new(
            AccountId(80),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            LinearTierTable::flat(1_000, 500, 1).unwrap(),
        )
        .unwrap();
        cache_n13_multiline.reserve_resting_capacity_with_mark_pairs(4_096, 1_200);
        let mut n13_initial: Vec<RestingOrderExposure> = Vec::with_capacity(3_000);
        for line_i in 0..600_u64 {
            for k in 0..5_u128 {
                n13_initial.push(RestingOrderExposure {
                    instrument_id: InstrumentId(1_000 + line_i),
                    kind: InstrumentKind::LinearFutureOrPerp,
                    side: Side::Buy,
                    qty_lots: 1,
                    limit_price_ticks: 90 + k,
                    mark_price_ticks: 100,
                    index_price_ticks: 100,
                    lot_size: 1,
                    contract_num: 1,
                    contract_den: 1,
                    tick_size: 1,
                    frag_loss_quanta: 0,
                    raw_loss_quanta: 0,
                    res_excluded: false,
                    res_quanta: 0,
                });
            }
        }
        cache_n13_multiline.rebuild(&[], &n13_initial, 1);
        let n13_offmark: Vec<RestingOrderExposure> = (0..600_u64)
            .map(|line_i| RestingOrderExposure {
                instrument_id: InstrumentId(1_000 + line_i),
                kind: InstrumentKind::LinearFutureOrPerp,
                side: Side::Buy,
                qty_lots: 1,
                limit_price_ticks: 99,
                mark_price_ticks: 101,
                index_price_ticks: 101,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                tick_size: 1,
                frag_loss_quanta: 0,
                raw_loss_quanta: 0,
                res_excluded: false,
                res_quanta: 0,
            })
            .collect();

        // Issue #158 (N14-01) & #159 (N14-02): P2/P3 positioned 2-node promotion/collapse +
        // bottom-up materialize under reservation (ascending, descending, scrambled).
        let mut cache_n14_p3 = IncrementalAccountCache::new(
            AccountId(81),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            LinearTierTable::flat(1_000, 500, 1).unwrap(),
        )
        .unwrap();
        cache_n14_p3.reserve_resting_capacity_with_mark_pairs(1_280, 16);
        let mut init_p3 = uniform_1k.clone();
        init_p3.push(quote_hi_r12);
        cache_n14_p3.rebuild(&[], &init_p3, 1);
        let quote_sell_r12 = RestingOrderExposure {
            side: Side::Sell,
            limit_price_ticks: 140,
            ..quote_hi_r12
        };

        let mut cache_n14_mat = IncrementalAccountCache::new(
            AccountId(82),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            LinearTierTable::flat(1_000, 500, 1).unwrap(),
        )
        .unwrap();
        cache_n14_mat
            .try_reserve_resting_capacity_with_mark_pairs(1_024, 1_024)
            .unwrap();
        let mat_asc: Vec<RestingOrderExposure> = (0..512_usize)
            .map(|i| RestingOrderExposure {
                instrument_id: InstrumentId(1),
                kind: InstrumentKind::LinearFutureOrPerp,
                side: Side::Buy,
                qty_lots: 1,
                limit_price_ticks: 80,
                mark_price_ticks: 100 + (i as u128),
                index_price_ticks: 100 + (i as u128),
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                tick_size: 1,
                frag_loss_quanta: 0,
                raw_loss_quanta: 0,
                res_excluded: false,
                res_quanta: 0,
            })
            .collect();
        let mat_desc: Vec<RestingOrderExposure> = mat_asc.iter().copied().rev().collect();
        let mut mat_scrambled: Vec<RestingOrderExposure> = (0..512_usize)
            .map(|i| {
                let k_idx = ((i.wrapping_mul(2_654_435_761)) ^ (i >> 3)) % 511;
                mat_asc[k_idx]
            })
            .collect();
        mat_scrambled.push(mat_asc[511]);

        // Issue #166 (N15-P01): 0 allocations for on_mark_with_losses after distinct quotes on a
        // positioned line across Tier 1 (bulk memset), Tier 2 (dense sequential arena reset), and
        // Tier 3 (multi-line preorder unlink).
        let mk_m2_ord = |inst: u64, mark: u128| RestingOrderExposure {
            instrument_id: InstrumentId(inst),
            kind: InstrumentKind::LinearFutureOrPerp,
            side: Side::Buy,
            qty_lots: 1,
            limit_price_ticks: 90,
            mark_price_ticks: mark,
            index_price_ticks: mark,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
            frag_loss_quanta: 0,
            raw_loss_quanta: 0,
            res_excluded: false,
            res_quanta: 0,
        };
        let pos_m2_2 = PositionEntry {
            instrument_id: InstrumentId(2),
            ..host.pos[0]
        };
        let mut cache_m2_bulk = IncrementalAccountCache::new(
            AccountId(83),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            LinearTierTable::flat(1_000, 500, 1).unwrap(),
        )
        .unwrap();
        cache_m2_bulk.reserve_resting_capacity_with_mark_pairs(256, 256);
        let m2_base_1 = [mk_m2_ord(1, 100)];
        cache_m2_bulk.rebuild(&host.pos, &m2_base_1, 1);

        let mut cache_m2_seq = IncrementalAccountCache::new(
            AccountId(84),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            LinearTierTable::flat(1_000, 500, 1).unwrap(),
        )
        .unwrap();
        cache_m2_seq.reserve_resting_capacity_with_mark_pairs(256, 2_048);
        cache_m2_seq.rebuild(&host.pos, &m2_base_1, 1);

        let mut cache_m2_multiline = IncrementalAccountCache::new(
            AccountId(85),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            LinearTierTable::flat(1_000, 500, 1).unwrap(),
        )
        .unwrap();
        cache_m2_multiline.reserve_resting_capacity_with_mark_pairs(512, 512);
        let m2_base_2 = [mk_m2_ord(1, 100), mk_m2_ord(2, 200)];
        cache_m2_multiline.rebuild(&[host.pos[0], pos_m2_2], &m2_base_2, 1);
        let m2_quotes_1: Vec<RestingOrderExposure> =
            (101..165_u128).map(|m| mk_m2_ord(1, m)).collect();
        let m2_quotes_2: Vec<RestingOrderExposure> =
            (201..233_u128).map(|m| mk_m2_ord(2, m)).collect();
        let m2_quotes_1b: Vec<RestingOrderExposure> =
            (165..229_u128).map(|m| mk_m2_ord(1, m)).collect();

        // Issue #166 (R16-P02): 0 allocations for Tier 2.5b (multi-line sequential bucket sweep)
        // and Tier 3 (sparse multi-line preorder unlink).
        let mut cache_m2_bucket_sweep = IncrementalAccountCache::new(
            AccountId(86),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            LinearTierTable::flat(1_000, 500, 1).unwrap(),
        )
        .unwrap();
        cache_m2_bucket_sweep.reserve_resting_capacity_with_mark_pairs(512, 256);
        cache_m2_bucket_sweep.rebuild(&[host.pos[0], pos_m2_2], &m2_base_2, 1);
        let m2_sweep_1: Vec<RestingOrderExposure> =
            (101..301_u128).map(|m| mk_m2_ord(1, m)).collect();
        let m2_sweep_2: Vec<RestingOrderExposure> =
            (201..221_u128).map(|m| mk_m2_ord(2, m)).collect();

        let mut cache_m2_sparse_preorder = IncrementalAccountCache::new(
            AccountId(87),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            LinearTierTable::flat(1_000, 500, 1).unwrap(),
        )
        .unwrap();
        cache_m2_sparse_preorder.reserve_resting_capacity_with_mark_pairs(512, 4_096);
        cache_m2_sparse_preorder.rebuild(&[host.pos[0], pos_m2_2], &m2_base_2, 1);
        let m2_sparse_1: Vec<RestingOrderExposure> =
            (101..111_u128).map(|m| mk_m2_ord(1, m)).collect();
        let m2_sparse_2: Vec<RestingOrderExposure> =
            (201..251_u128).map(|m| mk_m2_ord(2, m)).collect();

        let _ = BTreeMap::<u64, u64>::new();

        let start = ALLOC_COUNT.load(Ordering::SeqCst);

        assert!(pre_gate.evaluate(&pre_in).is_approved());
        assert!(
            h_gate
                .evaluate(&ctx, &ord, 10, 0, &host, &ledger, None, TimestampNs(1))
                .is_approved()
        );
        assert!(ring.check_and_record(TimestampNs(10), false));
        assert!(bucket.check_and_record(TimestampNs(10), false));
        assert!(token.try_consume(TimestampNs(10), 1, false).unwrap());
        assert!(
            cache
                .evaluate_candidate(1_000_000, &host.pos, &[], &ord, &ZeroFeeModel, None)
                .unwrap()
                .0
        );

        let hold = adm
            .reserve(
                &ctx,
                &ord,
                &host,
                &host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();
        adm.commit(hold, OrderId(1));
        adm.on_fill(OrderId(1), 5, 0, 0);
        adm.release(OrderId(1));

        // Issue #28: zero allocations for OrderId >= 1_000_000 (single order cycles).
        for k in 0..1_000_u64 {
            let oid = OrderId(1_000_000 + k);
            let h = adm
                .reserve(
                    &ctx,
                    &ord,
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(1),
                )
                .unwrap();
            adm.commit(h, oid);
            adm.on_fill(oid, 5, 0, 0);
            adm.release(oid);
        }

        // Issue #28: zero allocations with OrderId >= 2_000_000 and sliding window of 64 live orders.
        for k in 0..10_000_u64 {
            let oid = OrderId(2_000_000 + k);
            let h = adm
                .reserve(
                    &ctx,
                    &ord,
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(1),
                )
                .unwrap();
            adm.commit(h, oid);
            if k >= 64 {
                adm.release(OrderId(2_000_000 + k - 64));
            }
        }
        for k in (10_000 - 64)..10_000_u64 {
            adm.release(OrderId(2_000_000 + k));
        }

        // Issue #41: zero allocations on scoped reserve/resize/commit/on_fill/rollback/release
        // across both dense and sparse pre-registered scopes while pending holds remain active.
        for &(c, o, base_oid) in &[
            (dense_ctx, ord, 3_000_000_u64),
            (sparse_ctx, sparse_ord, 4_000_000_u64),
        ] {
            for k in 0..64_u64 {
                let h_rb = adm_scoped
                    .reserve(
                        &c,
                        &o,
                        &host,
                        &host,
                        &ZeroFeeModel,
                        None,
                        None,
                        TimestampNs(1),
                    )
                    .unwrap();
                adm_scoped.rollback(h_rb);

                let oid = OrderId(base_oid + k);
                let h = adm_scoped
                    .reserve(
                        &c,
                        &o,
                        &host,
                        &host,
                        &ZeroFeeModel,
                        None,
                        None,
                        TimestampNs(1),
                    )
                    .unwrap();
                adm_scoped.commit(h, oid);

                // Partial fill + resize while pending + in-place commit + release.
                let old_shape = OrderShape {
                    side: Side::Buy,
                    qty_lots: 5,
                    limit_price_ticks: 100,
                    reduce_only: false,
                    trigger: false,
                };
                let new_shape = OrderShape {
                    side: Side::Buy,
                    qty_lots: 8,
                    limit_price_ticks: 100,
                    reduce_only: false,
                    // The class changes, so the open order limits are checked again.
                    trigger: true,
                };
                let h_res = adm_scoped
                    .resize(
                        &c,
                        oid,
                        &old_shape,
                        &new_shape,
                        &host,
                        &host,
                        &ZeroFeeModel,
                        None,
                        None,
                        TimestampNs(2),
                    )
                    .unwrap();
                adm_scoped.on_fill(oid, 2, 0, 0);
                adm_scoped.commit(h_res, oid);
                adm_scoped.on_fill(oid, 3, 0, 0);
                adm_scoped.release(oid);
            }
        }

        // Issue #53 / #27 / #64: zero allocations across 64 pre-registered sparse instruments
        // (id >= 1_000_000) with rolling windows of 64 live orders, mark updates, partial fills,
        // positions_version (both reserve and resize), and >64 distinct RiskContext rule-cache keys.
        for k in 0..256_u64 {
            let inst = sparse_insts[(k as usize) & 63];
            let c_sp = RiskContext {
                venue: VenueId(1),
                account: sparse_acct,
                strategy: StrategyId(1 + (k & 127)),
                underlying: UnderlyingId(1),
                instrument: inst,
            };
            let o_sp = NewOrderInput {
                instrument_id: inst,
                mark_price_ticks: 100 + u128::from(k & 1),
                index_price_ticks: 100 + u128::from(k & 1),
                ..ord
            };
            let oid = OrderId(5_000_000 + k);
            let h = adm_sparse_64
                .reserve_with_positions_version(
                    &c_sp,
                    &o_sp,
                    &sparse_host,
                    &sparse_host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(10 + k),
                    1,
                )
                .unwrap();
            adm_sparse_64.commit(h, oid);
            if (k & 3) == 0 {
                let old_shape = OrderShape {
                    side: Side::Buy,
                    qty_lots: 5,
                    limit_price_ticks: 100,
                    reduce_only: false,
                    trigger: false,
                };
                let new_shape = OrderShape {
                    side: Side::Buy,
                    qty_lots: 6,
                    limit_price_ticks: 100,
                    reduce_only: false,
                    trigger: false,
                };
                let h_res = adm_sparse_64
                    .resize_with_positions_version(
                        &c_sp,
                        oid,
                        &old_shape,
                        &new_shape,
                        &sparse_host,
                        &sparse_host,
                        &ZeroFeeModel,
                        None,
                        None,
                        TimestampNs(10 + k),
                        1,
                    )
                    .unwrap();
                adm_sparse_64.commit(h_res, oid);
            }
            adm_sparse_64.on_fill(oid, 1, 0, 0);
            if k >= 64 {
                adm_sparse_64.release(OrderId(5_000_000 + k - 64));
            }
        }
        for k in (256 - 64)..256_u64 {
            adm_sparse_64.release(OrderId(5_000_000 + k));
        }

        // Issue #148: 0 allocations for mixed-mark position-less IncrementalAccountCache ops
        // (apply_order across multiple lines, remove_order triggering pairing-heap materialization,
        // on_fill with both higher and lower marks, and sparse pairing-heap rebuild).
        cache_posless.rebuild(&[], &initial_posless_orders, 2);
        for line_i in 0..8_u64 {
            for mark_off in 4..40_u128 {
                let ord_sp = RestingOrderExposure {
                    instrument_id: InstrumentId(100 + line_i),
                    kind: InstrumentKind::Spot,
                    side: Side::Sell,
                    qty_lots: 2,
                    limit_price_ticks: 90,
                    mark_price_ticks: 100 + mark_off,
                    index_price_ticks: 100 + mark_off,
                    lot_size: 1,
                    contract_num: 1,
                    contract_den: 1,
                    tick_size: 1,
                    frag_loss_quanta: 0,
                    raw_loss_quanta: 0,
                    res_excluded: false,
                    res_quanta: 0,
                };
                cache_posless.apply_order(&ord_sp).unwrap();
            }
        }
        // Remove top orders from each line to trigger pairing-heap materialization + deletions.
        for line_i in 0..8_u64 {
            for rev_off in (20..40_u128).rev() {
                let ord_sp = RestingOrderExposure {
                    instrument_id: InstrumentId(100 + line_i),
                    kind: InstrumentKind::Spot,
                    side: Side::Sell,
                    qty_lots: 2,
                    limit_price_ticks: 90,
                    mark_price_ticks: 100 + rev_off,
                    index_price_ticks: 100 + rev_off,
                    lot_size: 1,
                    contract_num: 1,
                    contract_den: 1,
                    tick_size: 1,
                    frag_loss_quanta: 0,
                    raw_loss_quanta: 0,
                    res_excluded: false,
                    res_quanta: 0,
                };
                cache_posless.remove_order(&ord_sp).unwrap();
            }
            // Spot on_fill moving higher (to 180) and lower (to 105) in materialized heap mode.
            let old_top = RestingOrderExposure {
                instrument_id: InstrumentId(100 + line_i),
                kind: InstrumentKind::Spot,
                side: Side::Sell,
                qty_lots: 2,
                limit_price_ticks: 90,
                mark_price_ticks: 119,
                index_price_ticks: 119,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                tick_size: 1,
                frag_loss_quanta: 0,
                raw_loss_quanta: 0,
                res_excluded: false,
                res_quanta: 0,
            };
            let rem_hi = RestingOrderExposure {
                qty_lots: 1,
                mark_price_ticks: 180,
                index_price_ticks: 180,
                ..old_top
            };
            cache_posless.on_fill(&old_top, Some(&rem_hi), 1).unwrap();
            let old_mid = RestingOrderExposure {
                mark_price_ticks: 118,
                index_price_ticks: 118,
                ..old_top
            };
            let rem_lo = RestingOrderExposure {
                qty_lots: 1,
                mark_price_ticks: 105,
                index_price_ticks: 105,
                ..old_top
            };
            cache_posless.on_fill(&old_mid, Some(&rem_lo), 1).unwrap();
        }
        cache_posless.rebuild(&[], &initial_posless_orders, 3);

        // Issue #139 (R12-01): 0 heap allocations on uniform-book + high-quote 2-node
        // promote/collapse cycle (posless and positioned + Flow C sync).
        for _ in 0..32_u32 {
            cache_r12_posless.apply_order(&quote_hi_r12).unwrap();
            cache_r12_posless.remove_order(&quote_hi_r12).unwrap();

            cache_r12_positioned.apply_order(&quote_hi_r12).unwrap();
            cache_r12_positioned.remove_order(&quote_hi_r12).unwrap();

            cache_r12_positioned
                .on_mark_with_losses(InstrumentId(1), 100, 100, 0, 0)
                .unwrap();
            cache_r12_positioned.apply_order(&quote_hi_r12).unwrap();
            cache_r12_positioned.remove_order(&quote_hi_r12).unwrap();
        }

        // Issue #148 (N13-01): 600 uniform lines x 5 buys at mark 100 + 1 off-mark Buy at mark 101
        // per line = 1,200 live MarkPairNodes across all lines -> 0 heap allocations.
        for ord in &n13_offmark {
            cache_n13_multiline.apply_order(ord).unwrap();
        }
        for ord in &n13_offmark {
            cache_n13_multiline.remove_order(ord).unwrap();
        }

        // Issue #158 (N14-01): 0 allocations for P2 (apply quote -> remove_position -> cancel quote ->
        // on_position_entry) and P3 (fill open -> apply sell quote -> fill close -> apply buy quote).
        for _ in 0..16_u32 {
            cache_r12_positioned.apply_order(&quote_hi_r12).unwrap();
            cache_r12_positioned
                .remove_position(InstrumentId(1))
                .unwrap();
            cache_r12_positioned.remove_order(&quote_hi_r12).unwrap();
            cache_r12_positioned
                .on_position_entry(&host.pos[0])
                .unwrap();

            cache_n14_p3.on_fill(&quote_hi_r12, None, 1).unwrap();
            cache_n14_p3.apply_order(&quote_sell_r12).unwrap();
            cache_n14_p3.on_fill(&quote_sell_r12, None, 1).unwrap();
            cache_n14_p3.apply_order(&quote_hi_r12).unwrap();
        }

        // Issue #159 (N14-02): 0 allocations for bottom-up materialize_line_mark_heap across
        // ascending, descending, and scrambled distinct marks under reservation.
        cache_n14_mat.rebuild(&[], &mat_asc, 1);
        cache_n14_mat.remove_order(&mat_asc[511]).unwrap();
        cache_n14_mat.rebuild(&[], &mat_desc, 2);
        cache_n14_mat.remove_order(&mat_desc[0]).unwrap();
        cache_n14_mat.rebuild(&[], &mat_scrambled, 3);
        cache_n14_mat.remove_order(&mat_asc[511]).unwrap();

        // Issue #166 (N15-P01): 0 allocations for on_mark_with_losses freeing AVL trees on
        // positioned lines (Tier 1 bulk memset, Tier 2 dense sequential reset, Tier 3 multi-line).
        for ord in &m2_quotes_1 {
            cache_m2_bulk.apply_order(ord).unwrap();
        }
        cache_m2_bulk
            .on_mark_with_losses(InstrumentId(1), 100, 100, 0, 0)
            .unwrap();
        for ord in &m2_quotes_1b {
            cache_m2_bulk.apply_order(ord).unwrap();
        }
        cache_m2_bulk
            .on_mark_with_losses(InstrumentId(1), 100, 100, 0, 0)
            .unwrap();

        for ord in &m2_quotes_1[..32] {
            cache_m2_seq.apply_order(ord).unwrap();
        }
        cache_m2_seq
            .on_mark_with_losses(InstrumentId(1), 100, 100, 0, 0)
            .unwrap();

        for ord in &m2_quotes_1 {
            cache_m2_multiline.apply_order(ord).unwrap();
        }
        for ord in &m2_quotes_2 {
            cache_m2_multiline.apply_order(ord).unwrap();
        }
        cache_m2_multiline
            .on_mark_with_losses(InstrumentId(1), 100, 100, 0, 0)
            .unwrap();
        cache_m2_multiline.remove_order(&m2_quotes_2[10]).unwrap();
        cache_m2_multiline.apply_order(&m2_quotes_1b[0]).unwrap();
        cache_m2_multiline.apply_order(&m2_quotes_1b[1]).unwrap();
        cache_m2_multiline
            .on_mark_with_losses(InstrumentId(2), 200, 200, 0, 0)
            .unwrap();

        for ord in &m2_sweep_1 {
            cache_m2_bucket_sweep.apply_order(ord).unwrap();
        }
        for ord in &m2_sweep_2 {
            cache_m2_bucket_sweep.apply_order(ord).unwrap();
        }
        for ord in &m2_sweep_1[35..] {
            cache_m2_bucket_sweep.remove_order(ord).unwrap();
        }
        cache_m2_bucket_sweep
            .on_mark_with_losses(InstrumentId(1), 100, 100, 0, 0)
            .unwrap();

        for ord in &m2_sparse_1 {
            cache_m2_sparse_preorder.apply_order(ord).unwrap();
        }
        for ord in &m2_sparse_2 {
            cache_m2_sparse_preorder.apply_order(ord).unwrap();
        }
        cache_m2_sparse_preorder
            .on_mark_with_losses(InstrumentId(1), 100, 100, 0, 0)
            .unwrap();

        let end = ALLOC_COUNT.load(Ordering::SeqCst);
        adm_scoped.rollback(active_bg_hold);
        assert_eq!(end, start, "expected 0 heap allocations on fast paths");
    }
}
