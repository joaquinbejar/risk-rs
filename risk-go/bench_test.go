package risk

import "testing"

func BenchmarkPreTradeGateEvaluate(b *testing.B) {
	gate, err := NewPreTradeGate()
	if err != nil {
		b.Fatalf("NewPreTradeGate: %v", err)
	}
	defer gate.Close()

	if err := gate.SetLimits(1, OrderLimits{
		HasMaxOrderQty:    true,
		MaxOrderQty:       100,
		HasMaxPositionAbs: true,
		MaxPositionAbs:    I128FromInt64(10_000),
		HasMaxOpenOrders:  true,
		MaxOpenOrders:     16,
	}); err != nil {
		b.Fatalf("SetLimits: %v", err)
	}
	inp := OrderCheckInput{
		Side:            SideBuy,
		InstrumentID:    1,
		Qty:             10,
		CurrentPosition: I128FromInt64(100),
		OpenOrders:      2,
	}

	b.ReportAllocs()
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		v, err := gate.Evaluate(inp)
		if err != nil || !v.Approved {
			b.Fatalf("Evaluate: %+v, %v", v, err)
		}
	}
}

func BenchmarkHierarchicalGateEvaluate(b *testing.B) {
	hg, err := NewHierarchicalGate()
	if err != nil {
		b.Fatalf("NewHierarchicalGate: %v", err)
	}
	defer hg.Close()

	acctScope := ScopeKey{Kind: ScopeAccount, ID: 7}
	if err := hg.SetLimits(acctScope, ScopeLimits{
		KillSwitch:     KillSwitchActive,
		HasMaxOrderQty: true,
		MaxOrderQty:    100,
		Aggregates: ScopeAggregateThresholds{
			HasMaxGrossNotional: true,
			MaxGrossNotional:    U128FromUint64(1_000_000),
		},
	}); err != nil {
		b.Fatalf("SetLimits: %v", err)
	}
	ctx := testContext(7, 1)
	ord := testPerpOrder(1, SideBuy, 10, 1000, 1000)
	exps := []ScopeExposure{{Scope: acctScope, GrossNotional: I128FromInt64(50_000)}}

	b.ReportAllocs()
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		v, err := hg.Evaluate(ctx, ord, I128FromInt64(0), 0, exps, nil, 1000)
		if err != nil || !v.Approved {
			b.Fatalf("Evaluate: %+v, %v", v, err)
		}
	}
}

func BenchmarkRingWindowCheck(b *testing.B) {
	rw, err := NewRingWindow(64, 1_000_000, false)
	if err != nil {
		b.Fatalf("NewRingWindow: %v", err)
	}
	defer rw.Close()

	b.ReportAllocs()
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		ok, err := rw.Check(uint64(i+1)*100_000, false)
		if err != nil || !ok {
			b.Fatalf("Check: %v, %v", ok, err)
		}
	}
}

func BenchmarkTokenBucketTryConsume(b *testing.B) {
	tb, err := NewTokenBucket(100, 1000, 0, false)
	if err != nil {
		b.Fatalf("NewTokenBucket: %v", err)
	}
	defer tb.Close()

	b.ReportAllocs()
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		ok, err := tb.TryConsume(uint64(i+1)*1_000_000, 1, false)
		if err != nil || !ok {
			b.Fatalf("TryConsume: %v, %v", ok, err)
		}
	}
}

func BenchmarkAdmissionLifecycleReserveCommitRelease(b *testing.B) {
	tiers := []LinearTier{{FloorNotional: U128FromUint64(0), ImBps: 1000, MmBps: 500}}
	gate, _, err := NewAdmissionGate(testGateConfig(16, false, false, 0), tiers)
	if err != nil {
		b.Fatalf("NewAdmissionGate: %v", err)
	}
	defer gate.Close()

	scratch, err := NewAdmissionScratch(4, 4)
	if err != nil {
		b.Fatalf("NewAdmissionScratch: %v", err)
	}
	defer scratch.Close()

	ctx := testContext(7, 1)
	if err := gate.PreRegister(ctx); err != nil {
		b.Fatalf("PreRegister: %v", err)
	}
	ord := testPerpOrder(1, SideBuy, 10, 1000, 1000)
	snap := AccountSnapshot{
		CashQuanta:       I128FromInt64(1_000_000),
		CollateralQuanta: I128FromInt64(1_000_000),
	}
	feeZero := FeeModelConfig{Kind: FeeZero}

	b.ReportAllocs()
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		res, err := gate.Reserve(ctx, ord, snap, nil, feeZero, nil, uint64(i+1), scratch)
		if err != nil || !res.Approved {
			b.Fatalf("Reserve: %+v, %v", res, err)
		}
		oid := uint64(i + 1)
		out, err := gate.Commit(res.HoldToken, oid)
		if err != nil || out != CommitCommitted {
			b.Fatalf("Commit: %v, %v", out, err)
		}
		if err := gate.Release(oid); err != nil {
			b.Fatalf("Release: %v", err)
		}
	}
}

func BenchmarkRiskMonitorOnReject(b *testing.B) {
	mon, err := NewRiskMonitor(MonitorConfig{
		LossTripMode:             KillSwitchReduceOnly,
		Scope:                    ScopeKey{Kind: ScopeGlobal},
		HasRejectBurstLimit:      true,
		RejectBurstLimit:         1_000_000,
		RejectBurstWindowNs:      1000,
		PreallocRejectWindowRuns: 16,
	}, I128FromInt64(100_000), 0)
	if err != nil {
		b.Fatalf("NewRiskMonitor: %v", err)
	}
	defer mon.Close()

	b.ReportAllocs()
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		_, _, err := mon.OnReject(uint64(i+1) * 10_000)
		if err != nil {
			b.Fatalf("OnReject: %v", err)
		}
	}
}

func BenchmarkDenseScenarioEvaluateCandidateDelta(b *testing.B) {
	sc, err := NewDenseScenarioCache(DenseScenarioConfig{
		CashDp:              2,
		ProductScaleK:       4,
		ShortOptionFloorBps: 500,
		LinearFloorBps:      200,
		FeeTreatment:        FeeTreatmentAdr0014,
		NumScenarios:        9,
		GridMovesBps:        []int32{-1500, -1000, -500, 0, 500, 1000, 1500},
	})
	if err != nil {
		b.Fatalf("NewDenseScenarioCache: %v", err)
	}
	defer sc.Close()

	cand := make([]I128, 9)
	for i := range cand {
		cand[i] = I128FromInt64(int64(i * 100))
	}

	b.ReportAllocs()
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		_, err := sc.EvaluateCandidateDelta(cand, I128FromInt64(500), I128FromInt64(100), I128FromInt64(50))
		if err != nil {
			b.Fatalf("EvaluateCandidateDelta: %v", err)
		}
	}
}
