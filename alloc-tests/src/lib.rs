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
        OrderCheckInput, OrderId, OrderLimits, PositionEntry, PreTradeGate, RingSlidingWindow,
        RiskContext, RiskError, ScaledTokenBucket, ScopeAggregateThresholds, ScopeExposureView,
        ScopeKey, ScopeLimits, ScopeOrderLedger, Side, StrategyId, TimestampNs, UnderlyingId,
        VenueId, ZeroFeeModel,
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

        let (mut adm, _cap) = AdmissionGate::new(AdmissionGateConfig::default(), tiers).unwrap();
        adm.pre_register(AccountId(1), &ctx.scope_chain());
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
            .reserve(&ctx, &ord, &host, &host, &ZeroFeeModel, None, None, TimestampNs(1))
            .unwrap();
        adm.commit(hold, OrderId(1));
        adm.on_fill(OrderId(1), 5, 0, 0);
        adm.release(OrderId(1));

        // Issue #28: zero allocations for OrderId >= 1_000_000 (single order cycles).
        for k in 0..1_000_u64 {
            let oid = OrderId(1_000_000 + k);
            let h = adm
                .reserve(&ctx, &ord, &host, &host, &ZeroFeeModel, None, None, TimestampNs(1))
                .unwrap();
            adm.commit(h, oid);
            adm.on_fill(oid, 5, 0, 0);
            adm.release(oid);
        }

        // Issue #28: zero allocations with OrderId >= 2_000_000 and sliding window of 64 live orders.
        for k in 0..10_000_u64 {
            let oid = OrderId(2_000_000 + k);
            let h = adm
                .reserve(&ctx, &ord, &host, &host, &ZeroFeeModel, None, None, TimestampNs(1))
                .unwrap();
            adm.commit(h, oid);
            if k >= 64 {
                adm.release(OrderId(2_000_000 + k - 64));
            }
        }
        for k in (10_000 - 64)..10_000_u64 {
            adm.release(OrderId(2_000_000 + k));
        }

        let end = ALLOC_COUNT.load(Ordering::SeqCst);
        assert_eq!(end, start, "expected 0 heap allocations on fast paths");
    }
}
