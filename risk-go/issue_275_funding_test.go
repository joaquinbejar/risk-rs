package risk

import "testing"

func TestIssue275Funding(t *testing.T) {
	const hour = uint64(3_600_000_000_000)
	tiers := []LinearTier{{FloorNotional: U128FromUint64(0), ImBps: 1000, MmBps: 500}}
	gate, _, err := NewAdmissionGate(testGateConfig(4, false, false, 0), tiers)
	if err != nil {
		t.Fatal(err)
	}
	defer gate.Close()
	scratch, err := NewAdmissionScratch(0, 0)
	if err != nil {
		t.Fatal(err)
	}
	defer scratch.Close()
	ok := func(want bool) func(bool, error) {
		return func(got bool, err error) {
			t.Helper()
			if err != nil || got != want {
				t.Fatalf("expected %v, got %v err=%v", want, got, err)
			}
		}
	}
	var positions []PositionEntry
	check := func(side Side, collateral int64, now uint64, want RejectReason) {
		t.Helper()
		amount := I128FromInt64(collateral)
		snap := AccountSnapshot{CashQuanta: amount, CollateralQuanta: amount, Positions: positions}
		res, err := gate.Reserve(testContext(1, 1), testPerpOrder(1, side, 10, 1000, 1000), snap, nil,
			FeeModelConfig{Kind: FeeZero}, nil, now, scratch)
		if err != nil {
			t.Fatal(err)
		}
		if res.Approved != (want == 0) || res.Reason != want {
			t.Fatalf("expected %v, got %+v", want, res)
		}
		if res.Approved {
			if err := gate.Rollback(res.HoldToken); err != nil {
				t.Fatal(err)
			}
		}
	}

	now := 10 * hour
	data := FundingData{
		Rate: FundingRate{Num: 2, Den: 200}, TimestampNs: now, NextPaymentNs: 11 * hour,
		IndexPrice: TimedPrice{PriceTicks: U128FromUint64(2000), TimestampNs: now},
	}
	cfg := FundingConfig{
		ReservePayments: 3, PaymentIntervalNs: hour, MaxRateAgeNs: 100, MaxIndexAgeNs: 100,
		MaxPaid: &FundingPaidLimit{Mode: FundingPaidGross, MaxQuanta: U128FromUint64(300)},
	}
	if _, err := gate.UpdateFunding(1, data); err == nil {
		t.Fatal("data without a configuration must fail")
	}
	bad := cfg
	bad.PaymentIntervalNs = 0
	if err := gate.SetFunding(1, bad, data); err == nil {
		t.Fatal("a reserve without an interval must fail")
	}
	check(SideBuy, 1000, now, 0)
	if err := gate.SetFunding(1, cfg, data); err != nil {
		t.Fatal(err)
	}
	if err := gate.ReserveFundingPositions(4); err != nil {
		t.Fatal(err)
	}

	// Ten per cent of the mark and three payments of one per cent of the index.
	check(SideBuy, 1600, now, 0)
	check(SideBuy, 1599, now, RejectInsufficientCollateral)
	check(SideSell, 1000, now, 0)
	check(SideSell, 1000, now+101, RejectStaleFundingRate)
	check(SideSell, 1000, now-1, RejectLookAheadFundingRate)

	payment := FundingPayment{ID: 5, TimestampNs: 11 * hour, PositionLots: 10, AmountQuanta: I128FromInt64(200)}
	ok(true)(gate.RecordFundingPayment(1, 1, payment))
	ok(false)(gate.RecordFundingPayment(1, 1, payment))
	want := FundingPaid{PaidQuanta: U128FromUint64(200), LastPaymentID: 5, HasLastPayment: true}
	if paid, err := gate.FundingPaid(1, 1); err != nil || paid != want {
		t.Fatalf("unexpected funding %+v err=%v", paid, err)
	}
	terms, err := gate.FundingTerms(1, 1)
	if err != nil || terms != (FundingTerms{FundingRate{1, 100}, 2, U128FromUint64(2000)}) {
		t.Fatalf("unexpected terms %+v err=%v", terms, err)
	}
	check(SideBuy, 1400, now, 0)
	check(SideBuy, 1399, now, RejectInsufficientCollateral)
	payment.ID, payment.TimestampNs, payment.AmountQuanta = 6, 12*hour, I128FromInt64(100)
	ok(true)(gate.RecordFundingPayment(1, 1, payment))
	one := U128FromUint64(1)
	positions = []PositionEntry{{
		InstrumentID: 1, Kind: InstrumentLinearFutureOrPerp, PositionLots: 10,
		MarkPriceTicks: U128FromUint64(1000), IndexPriceTicks: U128FromUint64(1000),
		LotSize: one, ContractNum: one, ContractDen: one, TickSize: one,
	}}
	check(SideBuy, 10_000, now, RejectFundingPaidExceeded)
	check(SideSell, 0, now, 0)
	ok(true)(gate.RestartFundingCounters(1, 1))
	ok(false)(gate.RestartFundingCounters(2, 1))
	check(SideBuy, 10_000, now, 0)

	cfg = FundingConfig{MaxRate: &FundingRate{Num: 1, Den: 100}, MaxRateAgeNs: 100}
	if err := gate.SetFunding(1, cfg, data); err != nil {
		t.Fatal(err)
	}
	check(SideBuy, 10_000, now, RejectFundingRateExceeded)
	check(SideSell, 10_000, now, 0)
	older := data
	older.TimestampNs--
	ok(false)(gate.UpdateFunding(1, older))
	data.Rate = FundingRate{Num: 1, Den: 101}
	ok(true)(gate.UpdateFunding(1, data))
	check(SideBuy, 10_000, now, 0)
	if _, err := gate.FundingTerms(1, 1); err == nil {
		t.Fatal("an instrument without a reserve has no terms")
	}
	ok(true)(gate.ClearFunding(1))
	ok(false)(gate.ClearFunding(1))
}
