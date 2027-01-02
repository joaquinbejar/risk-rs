package risk

import "testing"

func TestReferencePriceLimits(t *testing.T) {
	codes := []RejectReason{
		RejectOraclePriceMissing,
		RejectMarkPriceMissing,
		RejectLookAheadOraclePrice,
		RejectLookAheadMarkPrice,
		RejectStaleOraclePrice,
		RejectStaleMarkPrice,
		RejectMarkOracleBandExceeded,
		RejectOracleBandExceeded,
		RejectMarkBandExceeded,
	}
	for i, r := range codes {
		if int(r) != 38+i {
			t.Fatalf("reason %d: expected code %d, got %d", i, 38+i, r)
		}
		if s := r.String(); s == "" || s == "UNKNOWN" {
			t.Fatalf("invalid string for RejectReason(%d): %q", r, s)
		}
	}

	hg, err := NewHierarchicalGate()
	if err != nil {
		t.Fatalf("NewHierarchicalGate: %v", err)
	}
	defer hg.Close()
	scope := ScopeKey{Kind: ScopeGlobal}
	limits := ScopeLimits{ReferencePrices: ReferencePriceLimits{
		OracleBand:           PriceBand{HasAdverseBps: true, AdverseBps: 500, HasPassiveBps: true, PassiveBps: 1_000},
		MarkBand:             PriceBand{HasAdverseBps: true, AdverseBps: 300},
		HasMarkOracleBandBps: true,
		MarkOracleBandBps:    400,
		HasMaxOracleAgeNs:    true,
		MaxOracleAgeNs:       100,
		HasMaxMarkAgeNs:      true,
		MaxMarkAgeNs:         10,
	}}
	if err := hg.SetLimits(scope, limits); err != nil {
		t.Fatalf("SetLimits: %v", err)
	}

	price := func(p, ts uint64) TimedPrice {
		return TimedPrice{PriceTicks: U128FromUint64(p), TimestampNs: ts}
	}
	quote := func(oracle, mark TimedPrice) *ReferenceQuote {
		return &ReferenceQuote{
			IndexTicks: U128FromUint64(1_000), TimestampNs: 1_000,
			HasOraclePrice: true, OraclePrice: oracle,
			HasMarkPrice: true, MarkPrice: mark,
		}
	}
	noOracle := quote(price(1_000, 1_000), price(1_000, 1_000))
	noOracle.HasOraclePrice = false
	noMark := quote(price(1_000, 1_000), price(1_000, 1_000))
	noMark.HasMarkPrice = false

	cases := []struct {
		name  string
		limit uint64
		quote *ReferenceQuote
		want  RejectReason
	}{
		{"approved", 1_030, quote(price(1_000, 900), price(1_000, 990)), RejectNone},
		{"missing oracle", 1_000, noOracle, RejectOraclePriceMissing},
		{"missing mark", 1_000, noMark, RejectMarkPriceMissing},
		{"future oracle", 1_000, quote(price(1_000, 1_001), price(1_000, 1_000)), RejectLookAheadOraclePrice},
		{"future mark", 1_000, quote(price(1_000, 1_000), price(1_000, 1_001)), RejectLookAheadMarkPrice},
		{"stale oracle", 1_000, quote(price(1_000, 899), price(1_000, 1_000)), RejectStaleOraclePrice},
		{"stale mark", 1_000, quote(price(1_000, 1_000), price(1_000, 989)), RejectStaleMarkPrice},
		{"mark far from oracle", 1_000, quote(price(1_000, 1_000), price(1_041, 1_000)), RejectMarkOracleBandExceeded},
		{"order far from oracle", 899, quote(price(1_000, 1_000), price(1_000, 1_000)), RejectOracleBandExceeded},
		{"order far from mark", 1_031, quote(price(1_000, 1_000), price(1_000, 1_000)), RejectMarkBandExceeded},
	}
	for _, tc := range cases {
		order := testPerpOrder(1, SideBuy, 1, tc.limit, 1_000)
		v, err := hg.Evaluate(testContext(1, 1), order, I128FromInt64(0), 0, nil, tc.quote, 1_000)
		if err != nil {
			t.Fatalf("%s: %v", tc.name, err)
		}
		if v.Approved != (tc.want == RejectNone) || v.Reason != tc.want {
			t.Fatalf("%s: expected %v, got %+v", tc.name, tc.want, v)
		}
	}

	limits.ReferencePrices.MarkBand.AdverseBps = 10_000
	if err := hg.SetLimits(scope, limits); err == nil {
		t.Fatal("a band of 10,000 bps must be rejected")
	}
}
