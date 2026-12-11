//! Exact $O(1)$ / $O(S)$ incremental admission aggregates ("Fast Exact Path",
//! ADR 0002 §2 & ADR 0003 §4) with `2^126` overflow immunity and transparent
//! fallback to [`MarginOracle`].

use std::collections::BTreeMap;

use crate::traits::{
    FeeModel, MarginOracle, MarginQuery, RestingOrderExposure, quantize_fee_quanta,
};
use crate::types::{
    AccountId, FeeTreatment, FillSubsetSemantics, InstrumentId, InstrumentKind, NewOrderInput,
    PositionEntry, RejectReason, RiskError, SellFeeBound, Side,
};

const ABS_GUARD_LIMIT: u128 = 1_u128 << 126;
const BPS_SCALE: u128 = 10_000;
const DENSE_SCENARIO_SUM_LIMIT: u128 = 1_u128 << 96;

/// Progressive linear margin tier (`0 < mm_bps <= im_bps <= 10_000`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LinearMarginTier {
    /// Lower notional bound in cash quanta (`tiers[0].floor_notional` must be `0`).
    pub floor_notional: u128,
    /// Initial margin rate in basis points (`<= 10_000`).
    pub im_bps: u32,
    /// Maintenance margin rate in basis points (`<= im_bps`).
    pub mm_bps: u32,
}

/// Validates and evaluates progressive piecewise-linear margin tiers.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LinearTierTable {
    tiers: Vec<LinearMarginTier>,
    cash_quantum: u128,
}

impl LinearTierTable {
    /// Builds a single flat tier (`[0, inf)` at `(im_bps, mm_bps)`).
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] on invalid rates or zero `cash_quantum`.
    pub fn flat(im_bps: u32, mm_bps: u32, cash_quantum: u128) -> Result<Self, RiskError> {
        Self::new(
            vec![LinearMarginTier {
                floor_notional: 0,
                im_bps,
                mm_bps,
            }],
            cash_quantum,
        )
    }

    /// Validates that tiers start at `0`, strictly ascend in `floor_notional`, have
    /// `0 < mm_bps <= im_bps <= 10_000`, and have non-decreasing `im_bps` (convexity).
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] if convexity or range invariants fail.
    pub fn new(tiers: Vec<LinearMarginTier>, cash_quantum: u128) -> Result<Self, RiskError> {
        if tiers.is_empty() || cash_quantum == 0 {
            return Err(RiskError::InvalidConfig(
                "linear margin table requires non-empty tiers and cash_quantum > 0",
            ));
        }
        if tiers[0].floor_notional != 0 {
            return Err(RiskError::InvalidConfig(
                "linear margin table must start at floor_notional = 0",
            ));
        }
        for (idx, tier) in tiers.iter().enumerate() {
            if tier.mm_bps == 0 || tier.mm_bps > tier.im_bps || tier.im_bps > 10_000 {
                return Err(RiskError::InvalidConfig(
                    "tier rates must satisfy 0 < mm_bps <= im_bps <= 10_000",
                ));
            }
            if idx > 0 {
                let prev = &tiers[idx - 1];
                if tier.floor_notional <= prev.floor_notional {
                    return Err(RiskError::InvalidConfig(
                        "tier floor_notional must be strictly ascending",
                    ));
                }
                if tier.im_bps < prev.im_bps || tier.mm_bps < prev.mm_bps {
                    return Err(RiskError::InvalidConfig(
                        "tier margin rates must be non-decreasing for convexity (WorstCaseFillSubset)",
                    ));
                }
            }
        }
        Ok(Self {
            tiers,
            cash_quantum,
        })
    }

    /// Cash quantum unit configured for this table.
    #[must_use]
    pub const fn cash_quantum(&self) -> u128 {
        self.cash_quantum
    }

    /// Computes exact `(initial_margin, maintenance_margin)` for signed lots `lots`.
    ///
    /// # Errors
    /// Returns [`RiskError::ArithmeticOverflow`] if notional/tier multiplication overflows.
    pub fn margin_for_lots(
        &self,
        lots: i128,
        mark_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
    ) -> Result<(i128, i128), RiskError> {
        if lots == 0 || mark_ticks == 0 {
            return Ok((0, 0));
        }
        if contract_den == 0 {
            return Err(RiskError::InvalidInput("contract_den must be positive"));
        }
        let raw_num = lots
            .unsigned_abs()
            .checked_mul(mark_ticks)
            .and_then(|v| v.checked_mul(lot_size))
            .and_then(|v| v.checked_mul(contract_num))
            .ok_or(RiskError::ArithmeticOverflow)?;
        let notional = quantize_fee_quanta(raw_num, contract_den, 1, true)?;
        let notional_u128 = u128::try_from(notional).map_err(|_| RiskError::ArithmeticOverflow)?;

        let mut im_num = 0_u128;
        let mut mm_num = 0_u128;
        for (idx, tier) in self.tiers.iter().enumerate() {
            let upper = self
                .tiers
                .get(idx + 1)
                .map_or(u128::MAX, |next| next.floor_notional);
            let capped = notional_u128.min(upper);
            if capped <= tier.floor_notional {
                continue;
            }
            let slice = capped - tier.floor_notional;
            im_num = im_num
                .checked_add(
                    slice
                        .checked_mul(u128::from(tier.im_bps))
                        .ok_or(RiskError::ArithmeticOverflow)?,
                )
                .ok_or(RiskError::ArithmeticOverflow)?;
            mm_num = mm_num
                .checked_add(
                    slice
                        .checked_mul(u128::from(tier.mm_bps))
                        .ok_or(RiskError::ArithmeticOverflow)?,
                )
                .ok_or(RiskError::ArithmeticOverflow)?;
        }

        let im = quantize_fee_quanta(im_num, BPS_SCALE, self.cash_quantum, true)?;
        let mm = quantize_fee_quanta(mm_num, BPS_SCALE, self.cash_quantum, true)?;
        Ok((im, mm))
    }
}

/// Telemetry counters matching Xynthex `M2Stats` (`answered`, `fallbacks`, `builds`, `deferred`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CacheStats {
    /// Number of admission queries answered directly by the fast exact cache.
    pub answered: u64,
    /// Number of queries that fell back to [`MarginOracle`] (`ABS >= 2^126`, uncertified fee, etc.).
    pub fallbacks: u64,
    /// Number of full per-account cache rebuilds from resting positions/orders.
    pub builds: u64,
    /// Number of deferred rebuilds triggered by mark/index epoch advances.
    pub deferred: u64,
}

/// Computes signed per-lot mark loss `d_lot` (positive = adverse relative to mark)
/// and unsigned 1-lot cash principal ceiling for buy reservations.
#[inline]
pub fn per_lot_mark_delta_and_principal(
    side: Side,
    limit_ticks: u128,
    mark_ticks: u128,
    lot_size: u128,
    contract_num: u128,
    contract_den: u128,
    cash_quantum: u128,
) -> Result<(i128, i128), RiskError> {
    if contract_den == 0 || cash_quantum == 0 {
        return Err(RiskError::InvalidInput(
            "contract_den and cash_quantum must be positive",
        ));
    }
    let scale = lot_size
        .checked_mul(contract_num)
        .ok_or(RiskError::ArithmeticOverflow)?;
    let principal_num = limit_ticks
        .checked_mul(scale)
        .ok_or(RiskError::ArithmeticOverflow)?;
    let principal = quantize_fee_quanta(principal_num, contract_den, cash_quantum, true)?;

    let d_lot = match side {
        Side::Buy => {
            if limit_ticks >= mark_ticks {
                let diff = limit_ticks - mark_ticks;
                let num = diff
                    .checked_mul(scale)
                    .ok_or(RiskError::ArithmeticOverflow)?;
                quantize_fee_quanta(num, contract_den, cash_quantum, true)?
            } else {
                let diff = mark_ticks - limit_ticks;
                let num = diff
                    .checked_mul(scale)
                    .ok_or(RiskError::ArithmeticOverflow)?;
                -quantize_fee_quanta(num, contract_den, cash_quantum, false)?
            }
        }
        Side::Sell => {
            if mark_ticks >= limit_ticks {
                let diff = mark_ticks - limit_ticks;
                let num = diff
                    .checked_mul(scale)
                    .ok_or(RiskError::ArithmeticOverflow)?;
                quantize_fee_quanta(num, contract_den, cash_quantum, true)?
            } else {
                let diff = limit_ticks - mark_ticks;
                let num = diff
                    .checked_mul(scale)
                    .ok_or(RiskError::ArithmeticOverflow)?;
                -quantize_fee_quanta(num, contract_den, cash_quantum, false)?
            }
        }
    };
    Ok((d_lot, principal))
}

/// Computes `(frag_loss_o, raw_loss_o, res_o, per_lot_fee_term, per_lot_combined_signed)` for a
/// single order under `fee_treatment` and `FeeModel` invariants (ADR 0003 §2 & §3).
#[allow(clippy::too_many_arguments)]
pub fn compute_order_risk_terms(
    instrument: InstrumentId,
    kind: InstrumentKind,
    side: Side,
    qty_lots: u64,
    limit_ticks: u128,
    mark_ticks: u128,
    index_ticks: u128,
    lot_size: u128,
    contract_num: u128,
    contract_den: u128,
    cash_quantum: u128,
    fee_treatment: FeeTreatment,
    fee_model: &dyn FeeModel,
) -> Result<(i128, i128, i128, i128, i128), RejectReason> {
    let (d_lot, principal_per_lot) = per_lot_mark_delta_and_principal(
        side,
        limit_ticks,
        mark_ticks,
        lot_size,
        contract_num,
        contract_den,
        cash_quantum,
    )
    .map_err(|_| RejectReason::ArithmeticOverflow)?;

    let qty_i128 = i128::from(qty_lots);
    let cq_i128 = i128::try_from(cash_quantum).map_err(|_| RejectReason::ArithmeticOverflow)?;
    let raw_d_order = qty_i128
        .checked_mul(d_lot)
        .ok_or(RejectReason::ArithmeticOverflow)?;

    let is_spot_buy = kind == InstrumentKind::Spot && side == Side::Buy;

    match fee_treatment {
        FeeTreatment::RestingFeesIncluded => {
            let fee_ind = fee_model
                .max_fee_per_lot_index_independent(instrument, side, limit_ticks)
                .map_err(|_| RejectReason::InvalidState)?;
            let frag_fee = qty_i128
                .checked_mul(fee_ind)
                .ok_or(RejectReason::ArithmeticOverflow)?;

            let per_lot_combined_signed = match (side, fee_model.sell_fee_bound(instrument)) {
                (Side::Buy, _) | (Side::Sell, SellFeeBound::NonIncreasing) => d_lot
                    .checked_add(fee_ind)
                    .ok_or(RejectReason::ArithmeticOverflow)?,
                (Side::Sell, SellFeeBound::BoundedByNotionalDelta) => d_lot
                    .checked_add(fee_ind)
                    .and_then(|v| v.checked_add(cq_i128))
                    .ok_or(RejectReason::ArithmeticOverflow)?,
                (Side::Sell, SellFeeBound::RequiresCertifiedIntervalBound) => fee_model
                    .certified_max_loss_plus_fee_per_lot(
                        instrument,
                        Side::Sell,
                        limit_ticks,
                        mark_ticks,
                        index_ticks,
                    )
                    .map_err(|_| RejectReason::InvalidState)?
                    .ok_or(RejectReason::FeeUncertified)?,
            };

            let res_o = if is_spot_buy {
                let per_lot_res = principal_per_lot
                    .checked_add(fee_ind)
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                qty_i128
                    .checked_mul(per_lot_res)
                    .ok_or(RejectReason::ArithmeticOverflow)?
            } else {
                0
            };

            let frag_loss_o = if is_spot_buy {
                0
            } else {
                let pos_per_lot = if per_lot_combined_signed > 0 {
                    per_lot_combined_signed
                } else {
                    0
                };
                qty_i128
                    .checked_mul(pos_per_lot)
                    .ok_or(RejectReason::ArithmeticOverflow)?
            };

            Ok((
                frag_loss_o,
                raw_d_order,
                res_o,
                frag_fee,
                per_lot_combined_signed,
            ))
        }
        FeeTreatment::Adr0014 => {
            let cand_max_fee = fee_model
                .max_fee_order(instrument, side, limit_ticks, qty_lots, index_ticks)
                .map_err(|_| RejectReason::InvalidState)?;
            let fee_at_idx = fee_model
                .max_fee_per_lot_at_index(instrument, side, limit_ticks, index_ticks)
                .map_err(|_| RejectReason::InvalidState)?;

            let res_o = if is_spot_buy {
                let per_lot_res = principal_per_lot
                    .checked_add(fee_at_idx)
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                qty_i128
                    .checked_mul(per_lot_res)
                    .ok_or(RejectReason::ArithmeticOverflow)?
            } else {
                0
            };

            let raw_loss_pos = if is_spot_buy {
                0
            } else if raw_d_order > 0 {
                raw_d_order
            } else {
                0
            };
            // Note: Adr0014 excludes resting fees from D_adm/dv_i; candidate deducts cand_max_fee.
            Ok((raw_loss_pos, raw_d_order, res_o, cand_max_fee, d_lot))
        }
    }
}

/// Cached per-instrument aggregate state for O(1) incremental additive evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct LineAggregate {
    instrument_id: InstrumentId,
    kind: InstrumentKind,
    q_lots: i64,
    mark_price_ticks: u128,
    index_price_ticks: u128,
    lot_size: u128,
    contract_num: u128,
    contract_den: u128,
    buys_lots: u64,
    sells_lots: u64,
    reducing_buys: u64,
    reducing_sells: u64,
    res_quanta: i128,
    frag_loss_sum: i128,
    raw_loss_pos_sum: i128,
    cash_buy_net: i128,
    cash_sell_net: i128,
    value_old: i128,
    value_new: i128,
    dv_quanta: i128,
    im_req: i128,
    mm_req: i128,
    bad_line: bool,
}

/// Per-account exact fixed-point incremental evaluator (ADR 0003 §4.A).
#[derive(Debug, Clone)]
pub struct IncrementalAccountCache {
    account: AccountId,
    semantics: FillSubsetSemantics,
    fee_treatment: FeeTreatment,
    tier_table: LinearTierTable,
    lines: BTreeMap<InstrumentId, LineAggregate>,
    total_res: i128,
    total_req_lines: i128,
    abs_sum: u128,
    bad_count: usize,
    marks_epoch: u64,
    stats: CacheStats,
}

impl IncrementalAccountCache {
    /// Creates an incremental cache for `account`.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] for the invalid combination
    /// `(FillSubsetSemantics::AllOrdersFilled, FeeTreatment::RestingFeesIncluded)`.
    pub fn new(
        account: AccountId,
        semantics: FillSubsetSemantics,
        fee_treatment: FeeTreatment,
        tier_table: LinearTierTable,
    ) -> Result<Self, RiskError> {
        if semantics == FillSubsetSemantics::AllOrdersFilled
            && fee_treatment == FeeTreatment::RestingFeesIncluded
        {
            return Err(RiskError::InvalidConfig(
                "(AllOrdersFilled, RestingFeesIncluded) is forbidden; AllOrdersFilled requires FeeTreatment::Adr0014",
            ));
        }
        Ok(Self {
            account,
            semantics,
            fee_treatment,
            tier_table,
            lines: BTreeMap::new(),
            total_res: 0,
            total_req_lines: 0,
            abs_sum: 0,
            bad_count: 0,
            marks_epoch: 0,
            stats: CacheStats::default(),
        })
    }

    /// Returns telemetry counters (`answered`, `fallbacks`, `builds`, `deferred`).
    #[must_use]
    pub const fn stats(&self) -> CacheStats {
        self.stats
    }

    /// Rebuilds the incremental cache from current host positions and resting orders.
    pub fn rebuild(
        &mut self,
        positions: &[PositionEntry],
        resting: &[RestingOrderExposure],
        marks_epoch: u64,
    ) {
        self.lines.clear();
        self.marks_epoch = marks_epoch;
        self.stats.builds = self.stats.builds.saturating_add(1);

        for pos in positions {
            let line = LineAggregate {
                instrument_id: pos.instrument_id,
                kind: pos.kind,
                q_lots: pos.position_lots,
                mark_price_ticks: pos.mark_price_ticks,
                index_price_ticks: pos.index_price_ticks,
                lot_size: pos.lot_size,
                contract_num: pos.contract_num,
                contract_den: pos.contract_den,
                ..LineAggregate::default()
            };
            self.lines.insert(pos.instrument_id, line);
        }

        let cash_quantum = self.tier_table.cash_quantum;
        for ord in resting {
            let line = self
                .lines
                .entry(ord.instrument_id)
                .or_insert(LineAggregate {
                    instrument_id: ord.instrument_id,
                    kind: ord.kind,
                    q_lots: 0,
                    mark_price_ticks: ord.mark_price_ticks,
                    index_price_ticks: ord.index_price_ticks,
                    lot_size: ord.lot_size,
                    contract_num: ord.contract_num,
                    contract_den: ord.contract_den,
                    ..LineAggregate::default()
                });
            match ord.side {
                Side::Buy => {
                    line.buys_lots = line.buys_lots.saturating_add(ord.qty_lots);
                    if line.q_lots < 0 {
                        line.reducing_buys = line.reducing_buys.saturating_add(ord.qty_lots);
                    }
                }
                Side::Sell => {
                    line.sells_lots = line.sells_lots.saturating_add(ord.qty_lots);
                    if line.q_lots > 0 {
                        line.reducing_sells = line.reducing_sells.saturating_add(ord.qty_lots);
                    }
                }
            }
            if ord.res_excluded && ord.kind == InstrumentKind::Spot && ord.side == Side::Buy {
                line.res_quanta = line.res_quanta.saturating_add(ord.res_quanta);
            } else {
                line.frag_loss_sum = line.frag_loss_sum.saturating_add(ord.frag_loss_quanta);
                let raw_pos = if ord.raw_loss_quanta > 0 {
                    ord.raw_loss_quanta
                } else {
                    0
                };
                line.raw_loss_pos_sum = line.raw_loss_pos_sum.saturating_add(raw_pos);
                let cash_move = Self::order_cash_signed_cq(
                    cash_quantum,
                    ord.side,
                    ord.qty_lots,
                    ord.limit_price_ticks,
                    ord.lot_size,
                    ord.contract_num,
                    ord.contract_den,
                )
                .unwrap_or(0);
                match ord.side {
                    Side::Buy => line.cash_buy_net = line.cash_buy_net.saturating_add(cash_move),
                    Side::Sell => line.cash_sell_net = line.cash_sell_net.saturating_add(cash_move),
                }
            }
        }

        self.recompute_totals();
    }

    fn order_cash_signed_cq(
        cash_quantum: u128,
        side: Side,
        qty: u64,
        limit_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
    ) -> Result<i128, RiskError> {
        let raw = u128::from(qty)
            .checked_mul(limit_ticks)
            .and_then(|v| v.checked_mul(lot_size))
            .and_then(|v| v.checked_mul(contract_num))
            .ok_or(RiskError::ArithmeticOverflow)?;
        let q = quantize_fee_quanta(raw, contract_den, cash_quantum, true)?;
        Ok(match side {
            Side::Buy => -q,
            Side::Sell => q,
        })
    }

    fn order_cash_signed(
        &self,
        side: Side,
        qty: u64,
        limit_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
    ) -> Result<i128, RiskError> {
        Self::order_cash_signed_cq(
            self.tier_table.cash_quantum,
            side,
            qty,
            limit_ticks,
            lot_size,
            contract_num,
            contract_den,
        )
    }

    fn signed_value(
        &self,
        lots: i128,
        mark_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
    ) -> Result<i128, RiskError> {
        if lots == 0 || mark_ticks == 0 {
            return Ok(0);
        }
        let raw = lots
            .unsigned_abs()
            .checked_mul(mark_ticks)
            .and_then(|v| v.checked_mul(lot_size))
            .and_then(|v| v.checked_mul(contract_num))
            .ok_or(RiskError::ArithmeticOverflow)?;
        let mag = quantize_fee_quanta(raw, contract_den, self.tier_table.cash_quantum, false)?;
        Ok(if lots < 0 { -mag } else { mag })
    }

    fn recompute_line(
        &self,
        line: &mut LineAggregate,
        extra: Option<&NewOrderInput>,
        extra_frag_loss: i128,
        extra_raw_loss: i128,
        extra_res: i128,
    ) -> Result<(i128, i128, u128), RiskError> {
        let mut buys = i128::from(line.buys_lots);
        let mut sells = i128::from(line.sells_lots);
        let mut res = line.res_quanta;
        let mut frag_sum = line.frag_loss_sum;
        let mut raw_pos_sum = line.raw_loss_pos_sum;
        let mut cash_buy = line.cash_buy_net;
        let mut cash_sell = line.cash_sell_net;

        if let Some(cand) = extra {
            let cq = i128::from(cand.qty_lots);
            if cand.kind == InstrumentKind::Spot && cand.side == Side::Buy {
                res = res
                    .checked_add(extra_res)
                    .ok_or(RiskError::ArithmeticOverflow)?;
            } else {
                match cand.side {
                    Side::Buy => {
                        buys = buys.checked_add(cq).ok_or(RiskError::ArithmeticOverflow)?
                    }
                    Side::Sell => {
                        sells = sells.checked_add(cq).ok_or(RiskError::ArithmeticOverflow)?;
                    }
                }
                frag_sum = frag_sum
                    .checked_add(extra_frag_loss)
                    .ok_or(RiskError::ArithmeticOverflow)?;
                if extra_raw_loss > 0 {
                    raw_pos_sum = raw_pos_sum
                        .checked_add(extra_raw_loss)
                        .ok_or(RiskError::ArithmeticOverflow)?;
                }
                let cm = self.order_cash_signed(
                    cand.side,
                    cand.qty_lots,
                    cand.limit_price_ticks,
                    cand.lot_size,
                    cand.contract_num,
                    cand.contract_den,
                )?;
                match cand.side {
                    Side::Buy => {
                        cash_buy = cash_buy
                            .checked_add(cm)
                            .ok_or(RiskError::ArithmeticOverflow)?
                    }
                    Side::Sell => {
                        cash_sell = cash_sell
                            .checked_add(cm)
                            .ok_or(RiskError::ArithmeticOverflow)?;
                    }
                }
            }
        }

        let q = i128::from(line.q_lots);
        let lot_budget = q
            .unsigned_abs()
            .checked_add(buys.unsigned_abs())
            .and_then(|v| v.checked_add(sells.unsigned_abs()))
            .ok_or(RiskError::ArithmeticOverflow)?;
        if lot_budget > (i64::MAX as u128) {
            return Err(RiskError::ArithmeticOverflow);
        }

        let value_old = self.signed_value(
            q,
            line.mark_price_ticks,
            line.lot_size,
            line.contract_num,
            line.contract_den,
        )?;
        let new_lots = q
            .checked_add(buys)
            .and_then(|v| v.checked_sub(sells))
            .ok_or(RiskError::ArithmeticOverflow)?;
        let value_new = self.signed_value(
            new_lots,
            line.mark_price_ticks,
            line.lot_size,
            line.contract_num,
            line.contract_den,
        )?;

        let (im_req, mm_req, dv) = if line.kind == InstrumentKind::Spot {
            (0, 0, 0)
        } else {
            match self.semantics {
                FillSubsetSemantics::WorstCaseFillSubset => {
                    let q_plus_b = q.checked_add(buys).ok_or(RiskError::ArithmeticOverflow)?;
                    let q_minus_s = q.checked_sub(sells).ok_or(RiskError::ArithmeticOverflow)?;
                    let (im0, mm0) = self.tier_table.margin_for_lots(
                        q,
                        line.mark_price_ticks,
                        line.lot_size,
                        line.contract_num,
                        line.contract_den,
                    )?;
                    let (im_b, _) = self.tier_table.margin_for_lots(
                        q_plus_b,
                        line.mark_price_ticks,
                        line.lot_size,
                        line.contract_num,
                        line.contract_den,
                    )?;
                    let (im_s, _) = self.tier_table.margin_for_lots(
                        q_minus_s,
                        line.mark_price_ticks,
                        line.lot_size,
                        line.contract_num,
                        line.contract_den,
                    )?;
                    let im = im0.max(im_b).max(im_s);
                    let dv = match self.fee_treatment {
                        FeeTreatment::RestingFeesIncluded => frag_sum,
                        FeeTreatment::Adr0014 => raw_pos_sum,
                    };
                    (im, mm0, dv)
                }
                FillSubsetSemantics::AllOrdersFilled => {
                    let (im, mm) = self.tier_table.margin_for_lots(
                        new_lots,
                        line.mark_price_ticks,
                        line.lot_size,
                        line.contract_num,
                        line.contract_den,
                    )?;
                    let dv = cash_buy
                        .checked_add(cash_sell)
                        .and_then(|v| v.checked_add(value_new))
                        .and_then(|v| v.checked_sub(value_old))
                        .ok_or(RiskError::ArithmeticOverflow)?;
                    (im, mm, dv)
                }
            }
        };

        let req = im_req
            .checked_add(dv)
            .ok_or(RiskError::ArithmeticOverflow)?;

        line.value_old = value_old;
        line.value_new = value_new;
        line.dv_quanta = dv;
        line.im_req = im_req;
        line.mm_req = mm_req;

        let line_abs = cash_buy
            .unsigned_abs()
            .saturating_add(cash_sell.unsigned_abs())
            .saturating_add(value_new.unsigned_abs())
            .saturating_add(value_old.unsigned_abs())
            .saturating_add(dv.unsigned_abs())
            .saturating_add(im_req.unsigned_abs())
            .saturating_add(mm_req.unsigned_abs());

        Ok((res, req, line_abs))
    }

    fn recompute_totals(&mut self) {
        let mut total_res = 0_i128;
        let mut total_req = 0_i128;
        let mut abs_sum = 0_u128;
        let mut bad_count = 0_usize;

        let keys: Vec<InstrumentId> = self.lines.keys().copied().collect();
        for key in keys {
            if let Some(mut line) = self.lines.get(&key).copied() {
                match self.recompute_line(&mut line, None, 0, 0, 0) {
                    Ok((res, req, l_abs)) => {
                        line.bad_line = false;
                        total_res = total_res.saturating_add(res);
                        total_req = total_req.saturating_add(req);
                        abs_sum = abs_sum.saturating_add(l_abs);
                    }
                    Err(_) => {
                        line.bad_line = true;
                        bad_count += 1;
                    }
                }
                self.lines.insert(key, line);
            }
        }
        self.total_res = total_res;
        self.total_req_lines = total_req;
        self.abs_sum = abs_sum;
        self.bad_count = bad_count;
    }

    /// Evaluates candidate admission using the O(1) incremental path when `bad == 0` and
    /// `ABS < 2^126`, falling back to `oracle` otherwise (**I5**, ADR 0003 §4.A).
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_candidate(
        &mut self,
        collateral_quanta: i128,
        positions: &[PositionEntry],
        resting: &[RestingOrderExposure],
        cand: &NewOrderInput,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
    ) -> Result<(bool, i128, i128), RejectReason> {
        let (cand_frag_loss, cand_raw_loss, cand_res, cand_fee_lhs, _) = compute_order_risk_terms(
            cand.instrument_id,
            cand.kind,
            cand.side,
            cand.qty_lots,
            cand.limit_price_ticks,
            cand.mark_price_ticks,
            cand.index_price_ticks,
            cand.lot_size,
            cand.contract_num,
            cand.contract_den,
            self.tier_table.cash_quantum,
            self.fee_treatment,
            fee_model,
        )?;

        let existing_line = self
            .lines
            .get(&cand.instrument_id)
            .copied()
            .unwrap_or(LineAggregate {
                instrument_id: cand.instrument_id,
                kind: cand.kind,
                q_lots: 0,
                mark_price_ticks: cand.mark_price_ticks,
                index_price_ticks: cand.index_price_ticks,
                lot_size: cand.lot_size,
                contract_num: cand.contract_num,
                contract_den: cand.contract_den,
                ..LineAggregate::default()
            });

        let mut proj_line = existing_line;
        let line_eval = self.recompute_line(
            &mut proj_line,
            Some(cand),
            cand_frag_loss,
            cand_raw_loss,
            cand_res,
        );

        let extra_lhs_fee = match self.fee_treatment {
            FeeTreatment::RestingFeesIncluded => 0,
            FeeTreatment::Adr0014 => cand_fee_lhs,
        };

        if self.bad_count == 0 {
            if let Ok((new_line_res, new_line_req, new_line_abs)) = line_eval {
                let old_line_abs = existing_line
                    .cash_buy_net
                    .unsigned_abs()
                    .saturating_add(existing_line.cash_sell_net.unsigned_abs())
                    .saturating_add(existing_line.value_new.unsigned_abs())
                    .saturating_add(existing_line.value_old.unsigned_abs())
                    .saturating_add(existing_line.dv_quanta.unsigned_abs())
                    .saturating_add(existing_line.im_req.unsigned_abs())
                    .saturating_add(existing_line.mm_req.unsigned_abs());

                let proj_res = self
                    .total_res
                    .checked_sub(existing_line.res_quanta)
                    .and_then(|v| v.checked_add(new_line_res));
                let proj_req = self
                    .total_req_lines
                    .checked_sub(existing_line.im_req + existing_line.dv_quanta)
                    .and_then(|v| v.checked_add(new_line_req));

                if let (Some(res_tot), Some(req_tot)) = (proj_res, proj_req) {
                    let total_abs = collateral_quanta
                        .unsigned_abs()
                        .saturating_add(res_tot.unsigned_abs())
                        .saturating_add(extra_lhs_fee.unsigned_abs())
                        .saturating_add(self.abs_sum.saturating_sub(old_line_abs))
                        .saturating_add(new_line_abs)
                        .saturating_add(cand_frag_loss.unsigned_abs());

                    if total_abs < ABS_GUARD_LIMIT {
                        if let Some(avail) = collateral_quanta
                            .checked_sub(res_tot)
                            .and_then(|v| v.checked_sub(extra_lhs_fee))
                        {
                            self.stats.answered = self.stats.answered.saturating_add(1);
                            return Ok((avail >= req_tot, avail, req_tot));
                        }
                    }
                }
            }
        }

        // Transparent fallback to full-precision oracle when ABS >= 2^126 or out-of-domain.
        self.stats.fallbacks = self.stats.fallbacks.saturating_add(1);
        let Some(oracle_impl) = oracle else {
            return Err(RejectReason::ArithmeticOverflow);
        };
        let mut combined_resting = Vec::with_capacity(resting.len() + 1);
        combined_resting.extend_from_slice(resting);
        combined_resting.push(RestingOrderExposure {
            instrument_id: cand.instrument_id,
            kind: cand.kind,
            side: cand.side,
            qty_lots: cand.qty_lots,
            limit_price_ticks: cand.limit_price_ticks,
            mark_price_ticks: cand.mark_price_ticks,
            index_price_ticks: cand.index_price_ticks,
            lot_size: cand.lot_size,
            contract_num: cand.contract_num,
            contract_den: cand.contract_den,
            tick_size: cand.tick_size,
            frag_loss_quanta: cand_frag_loss,
            raw_loss_quanta: cand_raw_loss,
            res_excluded: cand.kind == InstrumentKind::Spot && cand.side == Side::Buy,
            res_quanta: cand_res,
        });

        let query = MarginQuery {
            account: self.account,
            collateral_quanta,
            fee_treatment: self.fee_treatment,
            positions,
            resting_orders: &combined_resting,
            candidate: Some(cand),
        };
        let res = oracle_impl
            .evaluate_margin(&query)
            .map_err(|_| RejectReason::ArithmeticOverflow)?;
        let avail = collateral_quanta
            .checked_sub(self.total_res + cand_res)
            .and_then(|v| v.checked_sub(extra_lhs_fee))
            .ok_or(RejectReason::ArithmeticOverflow)?;
        Ok((
            avail >= res.required_with_orders,
            avail,
            res.required_with_orders,
        ))
    }
}

/// Configuration for [`DenseScenarioCache`] flat scenario storage (ADR 0003 §4.B).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DenseScenarioConfig {
    /// Decimal places of cash (`<= 18`).
    pub cash_dp: u32,
    /// Product scale `K` of intermediate scenario terms (`<= 28`).
    pub product_scale_k: u32,
    /// Number of scenarios `S >= 1` (stride of the flat `Vec<i128>` slab).
    pub num_scenarios: usize,
    /// Short option floor rate in basis points (`0..=10_000`).
    pub short_option_floor_bps: u32,
    /// Linear leg floor rate in basis points (`0..=10_000`).
    pub linear_floor_bps: u32,
    /// Fee treatment governing scenario order terms and `D_adm`.
    pub fee_treatment: FeeTreatment,
    /// Strictly ascending price/vol grid nodes validating scenario layout.
    pub grid_moves_bps: Vec<i32>,
}

impl DenseScenarioConfig {
    /// Validates domain limits (`dp <= 18`, `K <= 28`, strictly ascending grid, floors in `[0, 1]`).
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] on any domain violation.
    pub fn validate(&self) -> Result<(), RiskError> {
        if self.cash_dp > 18 || self.product_scale_k > 28 {
            return Err(RiskError::InvalidConfig(
                "DenseScenarioCache requires cash_dp <= 18 and product_scale_k <= 28",
            ));
        }
        if self.num_scenarios == 0 || self.grid_moves_bps.is_empty() {
            return Err(RiskError::InvalidConfig(
                "DenseScenarioCache requires at least one scenario and non-empty grid",
            ));
        }
        if self.short_option_floor_bps > 10_000 || self.linear_floor_bps > 10_000 {
            return Err(RiskError::InvalidConfig(
                "floor rates must lie within [0, 10_000] bps",
            ));
        }
        for w in self.grid_moves_bps.windows(2) {
            if w[1] <= w[0] {
                return Err(RiskError::InvalidConfig(
                    "scenario grid moves must be strictly ascending",
                ));
            }
        }
        Ok(())
    }
}

/// Flat stride-`S` `Vec<i128>` slab evaluating portfolio scenario requirements `B(P, O)`
/// without per-account `[i128; 32]` inline buffers (ADR 0003 §4.B).
#[derive(Debug, Clone)]
pub struct DenseScenarioCache {
    config: DenseScenarioConfig,
    /// Flat row-major scenario PnL buffer: length = `num_scenarios` for portfolio sums `R_s`.
    portfolio_r_s: Vec<i128>,
    d_adm: i128,
    short_option_floor: i128,
    linear_floor: i128,
}

impl DenseScenarioCache {
    /// Pre-allocates the flat stride-`S` scenario slab.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] when domain validation fails.
    pub fn new(config: DenseScenarioConfig) -> Result<Self, RiskError> {
        config.validate()?;
        let s = config.num_scenarios;
        Ok(Self {
            config,
            portfolio_r_s: vec![0; s],
            d_adm: 0,
            short_option_floor: 0,
            linear_floor: 0,
        })
    }

    /// Evaluates portfolio `B(P, O)` over explicit leg/order scenario vectors and checks
    /// the `< 2^96` partial-sum domain bound.
    ///
    /// Each slice in `leg_losses_by_scenario` and `order_losses_by_scenario` has stride `S`.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] on stride mismatch or [`RiskError::ArithmeticOverflow`]
    /// if scenario values violate `< 2^96` bound.
    pub fn evaluate_portfolio_b(
        &mut self,
        leg_losses_by_scenario: &[i128],
        order_losses_by_scenario: &[i128],
        order_d_adm_terms: &[i128],
        short_option_floor: i128,
        linear_floor: i128,
    ) -> Result<i128, RiskError> {
        let s = self.config.num_scenarios;
        if leg_losses_by_scenario.len() % s != 0 || order_losses_by_scenario.len() % s != 0 {
            return Err(RiskError::InvalidInput(
                "scenario vector length must be a multiple of num_scenarios stride S",
            ));
        }
        self.portfolio_r_s.fill(0);

        for leg_chunk in leg_losses_by_scenario.chunks_exact(s) {
            for (dst, &val) in self.portfolio_r_s.iter_mut().zip(leg_chunk.iter()) {
                if val.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT {
                    return Err(RiskError::ArithmeticOverflow);
                }
                *dst = dst.checked_add(val).ok_or(RiskError::ArithmeticOverflow)?;
                if dst.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT {
                    return Err(RiskError::ArithmeticOverflow);
                }
            }
        }

        for ord_chunk in order_losses_by_scenario.chunks_exact(s) {
            for (dst, &val) in self.portfolio_r_s.iter_mut().zip(ord_chunk.iter()) {
                if val > 0 {
                    *dst = dst.checked_add(val).ok_or(RiskError::ArithmeticOverflow)?;
                    if dst.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT {
                        return Err(RiskError::ArithmeticOverflow);
                    }
                }
            }
        }

        let mut d_adm = 0_i128;
        for &d in order_d_adm_terms {
            if d > 0 {
                d_adm = d_adm.checked_add(d).ok_or(RiskError::ArithmeticOverflow)?;
            }
        }

        let max_r = self
            .portfolio_r_s
            .iter()
            .copied()
            .fold(0_i128, |acc, r| if r > acc { r } else { acc });
        let base = if d_adm > max_r { d_adm } else { max_r };

        self.d_adm = d_adm;
        self.short_option_floor = short_option_floor;
        self.linear_floor = linear_floor;

        base.checked_add(short_option_floor)
            .and_then(|v| v.checked_add(linear_floor))
            .ok_or(RiskError::ArithmeticOverflow)
    }

    /// Evaluates the XM3-13b portfolio risk-reducing condition (ADR 0003 §3.3):
    /// `order_cost_term + b_after <= b_before`.
    ///
    /// Under `FeeTreatment::RestingFeesIncluded`, `order_cost_term = q_o * (d_lot + fee_comb_o)`.
    /// Under `FeeTreatment::Adr0014`, `order_cost_term = d_o` (verbatim fee-free XM3-13b).
    #[inline]
    #[must_use]
    pub fn check_xm3_13b_reducing(order_cost_term: i128, b_before: i128, b_after: i128) -> bool {
        let Some(lhs) = order_cost_term.checked_add(b_after) else {
            return false;
        };
        lhs <= b_before
    }
}
