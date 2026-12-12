//! Example 3: IncrementalAccountCache fast O(1) evaluation & DenseScenarioCache O(S) delta updates.

use risk_examples::{perp_order, perp_position};
use risk_rs::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 1. IncrementalAccountCache with tiered linear IM/MM
    let tiers = LinearTierTable::new(
        vec![
            LinearMarginTier {
                floor_notional: 0,
                im_bps: 1_000,
                mm_bps: 500,
            },
            LinearMarginTier {
                floor_notional: 50_000,
                im_bps: 2_000,
                mm_bps: 1_000,
            },
        ],
        1,
    )?;

    let mut cache = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        tiers,
    )?;
    cache.reserve_resting_capacity_with_mark_pairs(128, 32);

    let positions = vec![perp_position(1, 30, 1_000)];
    let fee = ProportionalFeeModel {
        max_rate_bps: 10,
        flat_per_fill_quanta: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    };
    let (fl, rl, res, _, _) = compute_order_risk_terms(
        InstrumentId(1),
        InstrumentKind::LinearFutureOrPerp,
        Side::Buy,
        10,
        1_000,
        1_000,
        1_000,
        1,
        1,
        1,
        1,
        FeeTreatment::RestingFeesIncluded,
        &fee,
    )
    .map_err(|r| format!("compute_order_risk_terms failed: {r:?}"))?;

    let resting = vec![RestingOrderExposure {
        instrument_id: InstrumentId(1),
        kind: InstrumentKind::LinearFutureOrPerp,
        side: Side::Buy,
        qty_lots: 10,
        limit_price_ticks: 1_000,
        mark_price_ticks: 1_000,
        index_price_ticks: 1_000,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
        frag_loss_quanta: fl,
        raw_loss_quanta: rl,
        res_excluded: false,
        res_quanta: res,
    }];
    cache.rebuild(&positions, &resting, 1);

    let cand = perp_order(1, Side::Buy, 10, 1_000, 1_000);
    let (ok, avail, req) = cache
        .evaluate_candidate(100_000, &positions, &resting, &cand, &fee, None)
        .map_err(|r| format!("evaluate_candidate failed: {r:?}"))?;
    assert!(ok);
    assert!(avail >= req);

    // 2. DenseScenarioCache O(S) incremental scenario evaluation
    let scen_cfg = DenseScenarioConfig {
        cash_dp: 2,
        product_scale_k: 4,
        num_scenarios: 3,
        short_option_floor_bps: 500,
        linear_floor_bps: 200,
        fee_treatment: FeeTreatment::Adr0014,
        grid_moves_bps: vec![-1_000, 0, 1_000],
    };
    let mut scen = DenseScenarioCache::new(scen_cfg)?;
    scen.apply_leg_delta(None, Some(&[-5_000, 0, 5_000]))?;
    let b_cand = scen.evaluate_candidate_delta(&[1_000, 500, 200], 500, 100, 50)?;
    assert!(b_cand > 0);

    println!("incremental_cache_and_scenarios: ok (req={req}, scenario_b={b_cand})");
    Ok(())
}
