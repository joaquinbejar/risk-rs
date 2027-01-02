//! Exact rational margin rates in `LinearTierTable` (#268).

use proptest::prelude::*;
use risk_rs::{
    Leverage, LinearMarginTier, LinearTierTable, MAX_COMMON_RATE_DENOMINATOR, MarginRate,
    RationalMarginTier, RiskError,
};

/// Floor of the second tier, in cash quanta.
const FLOOR: u128 = 100_000_000_000_000;

fn rate(num: u64, den: u64) -> MarginRate {
    MarginRate::new(num, den).unwrap()
}

/// `25x` up to the floor and `15x` above it, with maintenance at half of the initial rate.
fn leverage_tiers() -> Vec<RationalMarginTier> {
    [(0, 25), (FLOOR, 15)]
        .into_iter()
        .map(|(floor, lev)| {
            RationalMarginTier::from_max_leverage(
                floor,
                Leverage::from_integer(lev).unwrap(),
                rate(1, 2),
            )
            .unwrap()
        })
        .collect()
}

fn margins(table: &LinearTierTable, notional: u128) -> (i128, i128) {
    table.margin_for_lots(1, notional, 1, 1, 1).unwrap()
}

// ---------------------------------------------------------------------------
// Wide reference arithmetic (little-endian 64-bit limbs)
// ---------------------------------------------------------------------------

type Wide = [u64; 12];

fn wide(v: u128) -> Wide {
    let mut out = [0; 12];
    out[0] = v as u64;
    out[1] = (v >> 64) as u64;
    out
}

fn wide_add(a: Wide, b: Wide) -> Wide {
    let mut out = [0; 12];
    let mut carry = 0_u128;
    for i in 0..12 {
        let sum = u128::from(a[i]) + u128::from(b[i]) + carry;
        out[i] = sum as u64;
        carry = sum >> 64;
    }
    assert_eq!(carry, 0);
    out
}

fn wide_mul(a: Wide, b: u128) -> Wide {
    let mut out = [0; 12];
    for (shift, limb) in [(0, b as u64), (1, (b >> 64) as u64)] {
        let mut part = [0; 12];
        let mut carry = 0_u128;
        for i in 0..12 - shift {
            let cur = u128::from(a[i]) * u128::from(limb) + carry;
            part[i + shift] = cur as u64;
            carry = cur >> 64;
        }
        assert_eq!(carry, 0);
        out = wide_add(out, part);
    }
    out
}

fn wide_le(a: &Wide, b: &Wide) -> bool {
    a.iter().rev().le(b.iter().rev())
}

fn lcm(a: u128, b: u128) -> u128 {
    let (mut x, mut y) = (a, b);
    while y != 0 {
        (x, y) = (y, x % y);
    }
    a / x * b
}

/// Checks that `quanta` is the exact requirement rounded up once to `cash_quantum`.
fn assert_rounded_up_once(
    tiers: &[(u128, u64, u64)],
    raw_num: u128,
    contract_den: u128,
    cash_quantum: u128,
    quanta: i128,
) {
    let den = tiers.iter().fold(1, |acc, t| lcm(acc, u128::from(t.2)));
    let mut num = wide(0);
    for (idx, &(floor, n, d)) in tiers.iter().enumerate() {
        let floor = floor * contract_den;
        if raw_num <= floor {
            break;
        }
        let top = tiers
            .get(idx + 1)
            .map_or(raw_num, |next| raw_num.min(next.0 * contract_den));
        let weight = u128::from(n) * (den / u128::from(d));
        num = wide_add(num, wide_mul(wide(top - floor), weight));
    }
    let quanta = quanta.unsigned_abs();
    assert_eq!(quanta % cash_quantum, 0);
    let scale = |q: u128| wide_mul(wide_mul(wide(q), contract_den), den);
    assert!(wide_le(&num, &scale(quanta)), "requirement is too low");
    if quanta > 0 {
        assert!(
            !wide_le(&num, &scale(quanta - cash_quantum)),
            "requirement is rounded up more than once"
        );
    }
}

// ---------------------------------------------------------------------------
// Fractions
// ---------------------------------------------------------------------------

#[test]
fn fractions_are_normalized_and_validated() {
    assert_eq!(rate(4, 60), rate(1, 15));
    assert_eq!((rate(4, 60).num(), rate(4, 60).den()), (1, 15));
    for (num, den) in [(0, 1), (1, 0), (0, 0), (2, 1)] {
        assert!(matches!(
            MarginRate::new(num, den),
            Err(RiskError::InvalidConfig(_))
        ));
    }
    assert_eq!(rate(1, 1).as_bps(), Some(10_000));
    assert_eq!(MarginRate::from_bps(667).unwrap().as_bps(), Some(667));
    assert_eq!(rate(1, 15).as_bps(), None);

    // A cross product beyond 64 bits still orders exactly.
    let near_one = rate(u64::MAX - 2, u64::MAX - 1);
    assert!(near_one < rate(u64::MAX - 1, u64::MAX));

    let two_and_a_half = Leverage::new(5, 2).unwrap();
    assert_eq!(two_and_a_half.initial_rate(), rate(2, 5));
    assert!(two_and_a_half < Leverage::from_integer(3).unwrap());
    assert!(Leverage::from_integer(0).is_err());
    assert!(Leverage::new(1, 2).is_err());
    assert!(Leverage::new(1, 0).is_err());
}

// ---------------------------------------------------------------------------
// Exact tiers
// ---------------------------------------------------------------------------

#[test]
fn one_fifteenth_and_one_thirtieth_are_exact_around_the_tier_boundary() {
    let tiers = leverage_tiers();
    assert_eq!(tiers[1].initial_rate, rate(1, 15));
    assert_eq!(tiers[1].maintenance_rate, rate(1, 30));
    let table = LinearTierTable::from_rational(tiers, 1).unwrap();

    let (im, mm) = (4_000_000_000_000, 2_000_000_000_000);
    assert_eq!(margins(&table, FLOOR), (im, mm));
    // One quantum below and above: the partial quantum rounds up once.
    assert_eq!(margins(&table, FLOOR - 1), (im, mm));
    assert_eq!(margins(&table, FLOOR + 1), (im + 1, mm + 1));
    // Exact multiples above the boundary have no rounding at all.
    assert_eq!(margins(&table, FLOOR + 15), (im + 1, mm + 1));
    assert_eq!(margins(&table, FLOOR + 30), (im + 2, mm + 1));
    assert_eq!(margins(&table, FLOOR + 31), (im + 3, mm + 2));
    assert_eq!(
        margins(&table, FLOOR + 3_000_000_000_000),
        (im + 200_000_000_000, mm + 100_000_000_000)
    );

    // Same boundary on a coarser cash grid.
    let coarse = LinearTierTable::from_rational(leverage_tiers(), 1_000).unwrap();
    assert_eq!(margins(&coarse, FLOOR - 1_000), (im, mm));
    assert_eq!(margins(&coarse, FLOOR), (im, mm));
    assert_eq!(margins(&coarse, FLOOR + 1_000), (im + 1_000, mm + 1_000));
}

#[test]
fn a_basis_point_table_cannot_reproduce_the_exact_requirement() {
    let exact = LinearTierTable::from_rational(
        vec![RationalMarginTier {
            floor_notional: 0,
            initial_rate: rate(1, 15),
            maintenance_rate: rate(1, 30),
        }],
        1,
    )
    .unwrap();
    let notional = 30_000_000_000;
    let (im, mm) = margins(&exact, notional);
    assert_eq!((im, mm), (2_000_000_000, 1_000_000_000));
    let low = margins(&LinearTierTable::flat(666, 333, 1).unwrap(), notional);
    let high = margins(&LinearTierTable::flat(667, 334, 1).unwrap(), notional);
    assert!(low.0 < im && im < high.0);
    assert!(low.1 < mm && mm < high.1);
}

#[test]
fn matches_the_published_maintenance_deduction_formula() {
    let table = LinearTierTable::from_rational(leverage_tiers(), 1).unwrap();
    // notional * 1/30 - deduction, with deduction = FLOOR * (1/30 - 1/50) = FLOOR * 2/150.
    for notional in [
        FLOOR,
        FLOOR + 1,
        FLOOR + 29,
        FLOOR + 30,
        2 * FLOOR + 7,
        57 * FLOOR + 11,
    ] {
        let expected = (notional * 5 - FLOOR * 2).div_ceil(150);
        assert_eq!(margins(&table, notional).1, expected as i128);
    }
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

#[test]
fn rational_tables_keep_every_table_invariant() {
    let tier = |floor_notional, im: (u64, u64), mm: (u64, u64)| RationalMarginTier {
        floor_notional,
        initial_rate: rate(im.0, im.1),
        maintenance_rate: rate(mm.0, mm.1),
    };
    let bad = [
        vec![],
        vec![tier(1, (1, 15), (1, 30))],
        vec![tier(0, (1, 30), (1, 15))],
        vec![tier(0, (1, 15), (1, 30)), tier(0, (1, 10), (1, 20))],
        vec![tier(0, (1, 15), (1, 30)), tier(9, (1, 16), (1, 30))],
        vec![tier(0, (1, 15), (1, 30)), tier(9, (1, 15), (1, 31))],
    ];
    for tiers in bad {
        assert!(matches!(
            LinearTierTable::from_rational(tiers, 1),
            Err(RiskError::InvalidConfig(_))
        ));
    }
    let good = vec![tier(0, (1, 15), (1, 30))];
    assert!(LinearTierTable::from_rational(good.clone(), 0).is_err());
    assert!(LinearTierTable::from_rational(good, 1).is_ok());
}

#[test]
fn coprime_denominators_at_and_beyond_the_bound() {
    let table = |im_den: u64, mm_den: u64| {
        LinearTierTable::from_rational(
            vec![RationalMarginTier {
                floor_notional: 0,
                initial_rate: rate(1, im_den),
                maintenance_rate: rate(1, mm_den),
            }],
            1,
        )
    };
    // 999_999 and 1_000_000 are coprime: their product is just below the bound.
    let below = table(999_999, 1_000_000).unwrap();
    assert_eq!(below.rate_denominator(), 999_999_000_000);
    assert_eq!(margins(&below, 999_999_000_000), (1_000_000, 999_999));
    // Exactly at the bound: 2^12 and 5^12.
    let at = table(4_096, 244_140_625).unwrap();
    assert_eq!(
        at.rate_denominator(),
        u128::from(MAX_COMMON_RATE_DENOMINATOR)
    );
    assert_eq!(margins(&at, 1_000_000_000_000), (244_140_625, 4_096));
    // Beyond it: 1_000_000 and 1_000_001 are coprime.
    assert!(matches!(
        table(1_000_000, 1_000_001),
        Err(RiskError::InvalidConfig(_))
    ));
    assert!(table(u64::MAX - 1, u64::MAX).is_err());
    assert!(table(1, MAX_COMMON_RATE_DENOMINATOR + 1).is_err());
}

#[test]
fn overflow_fails_closed_with_exact_rates() {
    let table = LinearTierTable::from_rational(leverage_tiers(), 1).unwrap();
    assert!(matches!(
        table.margin_for_lots(2, u128::MAX, 1, 1, 1),
        Err(RiskError::ArithmeticOverflow)
    ));
    assert!(matches!(
        table.margin_for_lots(1, 1 << 100, 1, 1, u128::MAX / 2),
        Err(RiskError::ArithmeticOverflow) | Ok((1, 1))
    ));
}

// ---------------------------------------------------------------------------
// Basis-point compatibility
// ---------------------------------------------------------------------------

#[test]
fn basis_point_tables_keep_their_view_and_denominator() {
    let tiers = vec![
        LinearMarginTier {
            floor_notional: 0,
            im_bps: 400,
            mm_bps: 200,
        },
        LinearMarginTier {
            floor_notional: 1_000,
            im_bps: 667,
            mm_bps: 334,
        },
    ];
    let table = LinearTierTable::new(tiers.clone(), 1).unwrap();
    assert_eq!(table.tiers(), tiers);
    assert_eq!(table.rate_denominator(), 10_000);
    let rational = tiers
        .iter()
        .map(|t| RationalMarginTier::try_from(*t).unwrap())
        .collect();
    assert_eq!(LinearTierTable::from_rational(rational, 1).unwrap(), table);

    let exact = LinearTierTable::from_rational(leverage_tiers(), 1).unwrap();
    assert!(exact.tiers().is_empty());
    assert_eq!(exact.rational_tiers(), leverage_tiers());
    assert_eq!(exact.rate_denominator(), 150);
}

/// Requirement of 0.7.0: one sum over the tiers in basis points, rounded up once.
fn bps_requirement(tiers: &[LinearMarginTier], notional: u128) -> (i128, i128) {
    let (mut im, mut mm) = (0_u128, 0_u128);
    for (idx, t) in tiers.iter().enumerate() {
        let top = tiers
            .get(idx + 1)
            .map_or(notional, |n| notional.min(n.floor_notional));
        let slice = top.saturating_sub(t.floor_notional);
        im += slice * u128::from(t.im_bps);
        mm += slice * u128::from(t.mm_bps);
    }
    (im.div_ceil(10_000) as i128, mm.div_ceil(10_000) as i128)
}

proptest! {
    #[test]
    fn prop_basis_point_tables_match_the_previous_rule(
        mut ims in prop::collection::vec(1_u32..=10_000, 1..5),
        mm_pct in 1_u32..=100,
        step in 1_u128..1_000_000_000,
        notional in 1_u128..10_000_000_000,
    ) {
        ims.sort_unstable();
        let tiers: Vec<_> = ims.iter().enumerate().map(|(i, &im_bps)| LinearMarginTier {
            floor_notional: step * i as u128,
            im_bps,
            mm_bps: (im_bps * mm_pct / 100).max(1),
        }).collect();
        let table = LinearTierTable::new(tiers.clone(), 1).unwrap();
        prop_assert_eq!(margins(&table, notional), bps_requirement(&tiers, notional));
    }

    #[test]
    fn prop_rational_margin_matches_wide_arithmetic(
        raw_rates in prop::collection::vec((1_u64..200, 1_u64..200, 1_u64..40, 1_u64..40), 1..5),
        floor_step in 1_u128..1_000_000_000_000,
        mark_bits in 0_u32..126,
        mark_seed in any::<u128>(),
        lots in 1_i128..1_000,
        contract_den in prop_oneof![
            Just(1_u128), 1_u128..1_000, Just(1_000_000_000_000_000_000_u128)
        ],
        cash_quantum in prop_oneof![Just(1_u128), 1_u128..10_000],
    ) {
        let mut ims: Vec<_> = raw_rates.iter().map(|r| rate(r.0.min(r.1), r.1)).collect();
        ims.sort_unstable();
        // One fraction for every tier keeps the maintenance rates non-decreasing.
        let (a, b) = (raw_rates[0].2, raw_rates[0].3);
        let fraction = rate(a.min(b), b);
        let tiers: Vec<_> = ims.iter().enumerate().map(|(i, &initial_rate)| RationalMarginTier {
            floor_notional: floor_step * i as u128,
            initial_rate,
            maintenance_rate: initial_rate.checked_mul(fraction).unwrap(),
        }).collect();
        let den = tiers.iter().fold(1_u128, |acc, t| lcm(
            lcm(acc, u128::from(t.initial_rate.den())),
            u128::from(t.maintenance_rate.den()),
        ));
        let Ok(table) = LinearTierTable::from_rational(tiers.clone(), cash_quantum) else {
            prop_assert!(den > u128::from(MAX_COMMON_RATE_DENOMINATOR));
            return Ok(());
        };
        prop_assert!(den <= u128::from(MAX_COMMON_RATE_DENOMINATOR));

        let mark = (mark_seed >> (127 - mark_bits)).max(1);
        let raw_num = lots.unsigned_abs().checked_mul(mark);
        match table.margin_for_lots(lots, mark, 1, 1, contract_den) {
            Ok((im, mm)) => {
                let raw_num = raw_num.unwrap();
                let split = |pick: fn(&RationalMarginTier) -> MarginRate| -> Vec<_> {
                    tiers.iter()
                        .map(|t| (t.floor_notional, pick(t).num(), pick(t).den()))
                        .collect()
                };
                assert_rounded_up_once(
                    &split(|t| t.initial_rate), raw_num, contract_den, cash_quantum, im,
                );
                assert_rounded_up_once(
                    &split(|t| t.maintenance_rate), raw_num, contract_den, cash_quantum, mm,
                );
                prop_assert_eq!(table.im_for_lots(lots, mark, 1, 1, contract_den).unwrap(), im);
            }
            Err(e) => {
                prop_assert!(matches!(e, RiskError::ArithmeticOverflow));
                // Only a notional that does not fit 127 bits may overflow in this domain.
                prop_assert!(raw_num.is_none_or(|n| n >= 1 << 126));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Persistence
// ---------------------------------------------------------------------------

#[cfg(feature = "serde")]
mod persistence {
    use super::*;

    #[test]
    fn exact_and_basis_point_tables_round_trip() {
        for table in [
            LinearTierTable::flat(1_000, 500, 5).unwrap(),
            LinearTierTable::from_rational(leverage_tiers(), 5).unwrap(),
        ] {
            let json = serde_json::to_string(&table).unwrap();
            assert_eq!(
                serde_json::from_str::<LinearTierTable>(&json).unwrap(),
                table
            );
        }
    }

    #[test]
    fn tables_saved_by_0_7_0_are_still_read() {
        let old = r#"{"tiers":[{"floor_notional":0,"im_bps":1000,"mm_bps":500}],"cash_quantum":5}"#;
        assert_eq!(
            serde_json::from_str::<LinearTierTable>(old).unwrap(),
            LinearTierTable::flat(1_000, 500, 5).unwrap()
        );
    }

    #[test]
    fn a_basis_point_reader_cannot_misread_an_exact_table() {
        let exact = LinearTierTable::from_rational(leverage_tiers(), 1).unwrap();
        let json = serde_json::to_value(&exact).unwrap();
        assert!(json["tiers"].is_null());
    }

    #[test]
    fn invalid_persisted_values_are_rejected() {
        assert!(serde_json::from_str::<MarginRate>(r#"{"num":1,"den":0}"#).is_err());
        assert!(serde_json::from_str::<Leverage>(r#"{"num":1,"den":2}"#).is_err());
        for bad in [
            r#"{"tiers":[],"cash_quantum":1}"#,
            r#"{"tiers":null,"cash_quantum":1}"#,
            r#"{"tiers":[{"floor_notional":0,"im_bps":500,"mm_bps":1000}],"cash_quantum":1}"#,
        ] {
            assert!(serde_json::from_str::<LinearTierTable>(bad).is_err());
        }
        let rate: MarginRate = serde_json::from_str(r#"{"num":2,"den":30}"#).unwrap();
        assert_eq!(rate, super::rate(1, 15));
    }
}
