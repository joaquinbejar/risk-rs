//! Example 7: minimum distance to liquidation as an admission limit, with prices from
//! `liquidation-rs` and maintenance margin tiers, for cross and isolated positions.

use liquidation_rs::{
    LiquidationPriceResult, MaintenanceMarginTier, TieredLinearPositionParams,
    linear_liquidation_price_tiered_cross_ceteris_paribus,
};
use risk_examples::{DemoHost, demo_context, perp_order, perp_position};
use risk_rs::prelude::*;

const RATE_DEN: i128 = 10_000;
/// 2% up to a notional of 20_000 and 5% above.
const MAINTENANCE: [MaintenanceMarginTier; 2] = [
    MaintenanceMarginTier {
        notional_floor: 0,
        maintenance_rate_num: 200,
    },
    MaintenanceMarginTier {
        notional_floor: 20_000,
        maintenance_rate_num: 500,
    },
];
const LIQUIDATION_FEE_NUM: i128 = 5;

/// Adapter from the query of the gate to `liquidation-rs`.
struct TieredPrices;

fn overflow<T>(_: T) -> RiskError {
    RiskError::InvalidInput("liquidation price out of range")
}

/// Progressive maintenance margin of a position at its mark, rounded up.
fn maintenance(p: &PositionEntry) -> Option<i128> {
    let units = i128::from(p.position_lots.unsigned_abs())
        .checked_mul(i128::try_from(p.lot_size).ok()?)?
        .checked_mul(i128::try_from(p.contract_num).ok()?)?;
    let notional = units
        .checked_mul(i128::try_from(p.mark_price_ticks).ok()?)?
        .checked_div(i128::try_from(p.contract_den).ok()?)?;
    let mut scaled = 0_i128;
    for (i, tier) in MAINTENANCE.iter().enumerate() {
        let floor = i128::try_from(tier.notional_floor).ok()?;
        let top = match MAINTENANCE.get(i + 1) {
            Some(next) => notional.min(i128::try_from(next.notional_floor).ok()?),
            None => notional,
        };
        let part = (top - floor)
            .max(0)
            .checked_mul(tier.maintenance_rate_num)?;
        scaled = scaled.checked_add(part)?;
    }
    scaled.checked_add(RATE_DEN - 1)?.checked_div(RATE_DEN)
}

impl LiquidationPriceSource for TieredPrices {
    fn liquidation_price(&self, q: &LiquidationQuery<'_>) -> Result<LiquidationPrice, RiskError> {
        let target = q.target_position().ok_or_else(|| overflow(()))?;
        let mut others = 0_i128;
        for (i, p) in q.positions.iter().enumerate() {
            if i != q.target {
                others = maintenance(p)
                    .and_then(|m| others.checked_add(m))
                    .ok_or_else(|| overflow(()))?;
            }
        }
        let params = TieredLinearPositionParams {
            quantity_lots: target.position_lots,
            lot_size: u64::try_from(target.lot_size).map_err(overflow)?,
            contract_num: i128::try_from(target.contract_num).map_err(overflow)?,
            contract_den: i128::try_from(target.contract_den).map_err(overflow)?,
            // The collateral of the query is the equity at the mark.
            entry_price_ticks: target.mark_price_ticks,
            allocated_collateral: q.collateral_quanta,
            tiers: &MAINTENANCE,
            fee_rate_num: LIQUIDATION_FEE_NUM,
            rate_den: RATE_DEN,
            tick_size: target.tick_size,
        };
        let price = linear_liquidation_price_tiered_cross_ceteris_paribus(
            params,
            q.collateral_quanta,
            others,
        )
        .map_err(overflow)?;
        Ok(match price {
            LiquidationPriceResult::Found(ticks) => LiquidationPrice::At(ticks),
            LiquidationPriceResult::Unliquidatable => LiquidationPrice::NotLiquidatable,
            _ => LiquidationPrice::Unknown,
        })
    }
}

/// Host with the positions of the pool, one isolated position and the source of prices.
struct Host {
    pool: DemoHost,
    isolated: IsolatedMargin,
}

impl AccountExposureView for Host {
    fn cash_quanta(&self, account: AccountId) -> Result<i128, RiskError> {
        self.pool.cash_quanta(account)
    }

    fn collateral_quanta(&self, account: AccountId) -> Result<i128, RiskError> {
        self.pool.collateral_quanta(account)
    }

    fn base_quanta(&self, account: AccountId, asset: u64) -> Result<i128, RiskError> {
        self.pool.base_quanta(account, asset)
    }

    fn position_lots(
        &self,
        account: AccountId,
        instrument: InstrumentId,
    ) -> Result<i64, RiskError> {
        match self.isolated.position {
            Some(p) if p.instrument_id == instrument => Ok(p.position_lots),
            _ => self.pool.position_lots(account, instrument),
        }
    }

    fn basis_quanta(
        &self,
        account: AccountId,
        instrument: InstrumentId,
    ) -> Result<i128, RiskError> {
        self.pool.basis_quanta(account, instrument)
    }

    fn open_positions(&self, account: AccountId) -> Result<&[PositionEntry], RiskError> {
        self.pool.open_positions(account)
    }

    fn isolated_margin(
        &self,
        _account: AccountId,
        _instrument: InstrumentId,
    ) -> Result<IsolatedMargin, RiskError> {
        Ok(self.isolated)
    }

    fn liquidation_prices(&self) -> Option<&dyn LiquidationPriceSource> {
        Some(&TieredPrices)
    }
}

/// Asks the gate about an order and gives the hold back.
fn decide(
    gate: &mut AdmissionGate,
    host: &Host,
    order: &NewOrderInput,
) -> Result<(), RejectReason> {
    let hold = gate.reserve(
        &demo_context(7, order.instrument_id.0),
        order,
        host,
        &host.pool,
        &ZeroFeeModel,
        None,
        None,
        TimestampNs(1),
    )?;
    gate.rollback(hold);
    Ok(())
}

fn set_minimum(gate: &mut AdmissionGate, bps: u32) -> Result<(), RiskError> {
    gate.hierarchy_mut().set_scope_limits(
        ScopeKey::Global,
        ScopeLimits {
            min_liquidation_distance_bps: Some(bps),
            ..ScopeLimits::default()
        },
    )
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let tiers = LinearTierTable::flat(1_000, 200, 1)?; // 10% IM, 2% MM
    let (mut gate, _cap) = AdmissionGate::new(AdmissionGateConfig::with_capacities(8), tiers)?;
    let account = AccountId(7);
    let isolated = InstrumentId(3);

    let mut host = Host {
        pool: DemoHost::new(
            3_000,
            vec![perp_position(1, 10, 1_000), perp_position(2, -5, 1_000)],
        ),
        isolated: IsolatedMargin::default(),
    };
    gate.set_margin_mode(account, isolated, MarginMode::Isolated, &host)
        .map_err(|r| format!("set_margin_mode failed: {r:?}"))?;
    host.isolated = IsolatedMargin {
        collateral_quanta: 6_500,
        position: Some(perp_position(3, -10, 1_000)),
    };

    // 1. Cross: 15 lots are liquidated at 824 and 20 lots at 873, with the mark at 1_000.
    set_minimum(&mut gate, 1_500)?;
    assert_eq!(
        decide(&mut gate, &host, &perp_order(1, Side::Buy, 5, 1_000, 1_000)),
        Ok(())
    );
    assert_eq!(
        decide(
            &mut gate,
            &host,
            &perp_order(1, Side::Buy, 10, 1_000, 1_000)
        ),
        Err(RejectReason::LiquidationTooClose)
    );

    // 2. An account that is already too close can reduce, but not add.
    host.pool.positions[0] = perp_position(1, 20, 1_000);
    assert_eq!(
        decide(
            &mut gate,
            &host,
            &perp_order(1, Side::Sell, 5, 1_000, 1_000)
        ),
        Ok(())
    );
    assert_eq!(
        decide(
            &mut gate,
            &host,
            &perp_order(2, Side::Sell, 1, 1_000, 1_000)
        ),
        Err(RejectReason::LiquidationTooClose)
    );

    // 3. Isolated: 15 lots short are worth 15_000 now, in the first tier, but 21_510 at their
    //    liquidation price, 1_434. The first tier alone would give 1_437.
    //    Its orders take margin from the pool, whose positions would have to be far enough too.
    host.pool.positions.clear();
    let sell = perp_order(3, Side::Sell, 5, 1_000, 1_000);
    set_minimum(&mut gate, 4_340)?;
    assert_eq!(decide(&mut gate, &host, &sell), Ok(()));
    set_minimum(&mut gate, 4_341)?;
    assert_eq!(
        decide(&mut gate, &host, &sell),
        Err(RejectReason::LiquidationTooClose)
    );

    println!("minimum_liquidation_distance: cross, reduction and isolated checks passed");
    Ok(())
}
