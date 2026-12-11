//! Adapter bridging `margin-rs 0.3` rules into [`MarginOracle`] for differential
//! oracle verification and out-of-domain fallback evaluation (`feature = "margin"`,
//! ADR 0002 §2 & ADR 0003 §4).

use std::collections::BTreeMap;

use margin_rs::Decimal;
use margin_rs::ids::{
    AccountId as MrAccountId, Asset as MrAsset, InstrumentId as MrInstrumentId,
    VenueId as MrVenueId,
};
use margin_rs::initial_margin::{
    ExposurePosition, ExposureView, InitialMarginModel, ProductKind, RuleId,
};
use margin_rs::instrument::ContractSize;
use margin_rs::rules::{MarginTier, TieredLinearIm};

use crate::incremental::LinearMarginTier;
use crate::traits::{MarginOracle, MarginQuery, MarginResult};
use crate::types::{
    FeeTreatment, FillSubsetSemantics, InstrumentId, InstrumentKind, RiskError, Side,
};

fn u64_to_mr_inst(id: InstrumentId) -> Result<MrInstrumentId, RiskError> {
    MrInstrumentId::new(format!("inst-{}", id.0))
        .map_err(|e| RiskError::MarginOracle(e.to_string()))
}

fn decimal_from_ticks(
    ticks: u128,
    contract_num: u128,
    contract_den: u128,
    lot_size: u128,
) -> Result<(Decimal, Decimal), RiskError> {
    let m_u128 = lot_size
        .checked_mul(contract_num)
        .ok_or(RiskError::ArithmeticOverflow)?;
    let m_i128 = i128::try_from(m_u128).map_err(|_| RiskError::ArithmeticOverflow)?;
    let den_i128 = i128::try_from(contract_den).map_err(|_| RiskError::ArithmeticOverflow)?;
    let mult = Decimal::from_i128_with_scale(m_i128, 0)
        .checked_div(Decimal::from_i128_with_scale(den_i128, 0))
        .ok_or(RiskError::ArithmeticOverflow)?;
    let mark_i128 = i128::try_from(ticks).map_err(|_| RiskError::ArithmeticOverflow)?;
    let mark = Decimal::from_i128_with_scale(mark_i128, 0);
    Ok((mult, mark))
}

fn decimal_to_quanta(value: Decimal, cash_dp: u32) -> Result<i128, RiskError> {
    let scale = value.scale();
    if scale > cash_dp {
        let mut rescaled = value;
        rescaled.rescale(cash_dp);
        return Ok(rescaled.mantissa());
    }
    let diff = cash_dp - scale;
    let factor = 10_i128
        .checked_pow(diff)
        .ok_or(RiskError::ArithmeticOverflow)?;
    value
        .mantissa()
        .checked_mul(factor)
        .ok_or(RiskError::ArithmeticOverflow)
}

/// Authoritative [`MarginOracle`] backed by `margin-rs 0.3` [`TieredLinearIm`].
///
/// Enforces exact equivalence with [`IncrementalAccountCache`](crate::IncrementalAccountCache)
/// under matching [`FillSubsetSemantics`] (**I5**).
#[derive(Debug, Clone)]
pub struct MarginRsOracle {
    rule: TieredLinearIm,
    currency: MrAsset,
    venue: MrVenueId,
    cash_dp: u32,
    semantics: FillSubsetSemantics,
}

impl MarginRsOracle {
    /// Builds a [`MarginRsOracle`] wrapping [`TieredLinearIm`] from integer tier settings.
    ///
    /// # Errors
    /// Returns [`RiskError`] if tier rates or `cash_dp` are rejected by `margin-rs`.
    pub fn new(
        tiers: &[LinearMarginTier],
        cash_dp: u32,
        semantics: FillSubsetSemantics,
    ) -> Result<Self, RiskError> {
        let currency = MrAsset::new("USDC").map_err(|e| RiskError::MarginOracle(e.to_string()))?;
        let venue = MrVenueId::new("VENUE").map_err(|e| RiskError::MarginOracle(e.to_string()))?;

        let mut mr_tiers = Vec::with_capacity(tiers.len());
        let scale_factor = 10_i128
            .checked_pow(cash_dp)
            .ok_or(RiskError::ArithmeticOverflow)?;
        for t in tiers {
            let floor_i128 =
                i128::try_from(t.floor_notional).map_err(|_| RiskError::ArithmeticOverflow)?;
            let floor = Decimal::from_i128_with_scale(floor_i128, cash_dp);
            let _ = scale_factor;
            mr_tiers.push(MarginTier {
                floor,
                initial_rate: Decimal::from_i128_with_scale(i128::from(t.im_bps), 4),
                maintenance_rate: Decimal::from_i128_with_scale(i128::from(t.mm_bps), 4),
            });
        }

        let rule = TieredLinearIm::new(
            RuleId::new("risk-rs-linear", 1),
            currency.clone(),
            cash_dp,
            mr_tiers,
        )
        .map_err(|e| RiskError::MarginOracle(e.to_string()))?;

        Ok(Self {
            rule,
            currency,
            venue,
            cash_dp,
            semantics,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_single_leg_lots(
        &self,
        account_mr: &MrAccountId,
        instrument: InstrumentId,
        lots: i128,
        mark_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
    ) -> Result<(i128, i128), RiskError> {
        if lots == 0 || mark_ticks == 0 {
            return Ok((0, 0));
        }
        let (mult, mark) = decimal_from_ticks(mark_ticks, contract_num, contract_den, lot_size)?;
        let pos = ExposurePosition {
            instrument: u64_to_mr_inst(instrument)?,
            product: ProductKind::LinearPerpetual,
            settlement: self.currency.clone(),
            contracts: Decimal::from_i128_with_scale(lots, 0),
            size: ContractSize::Multiplier(mult),
            mark,
        };
        let view = ExposureView {
            account: account_mr.clone(),
            venue: self.venue.clone(),
            positions: vec![pos],
        };
        let req = self
            .rule
            .requirement(&view)
            .map_err(|e| RiskError::MarginOracle(e.to_string()))?;
        let im = decimal_to_quanta(req.initial, self.cash_dp)?;
        let mm = decimal_to_quanta(req.maintenance, self.cash_dp)?;
        Ok((im, mm))
    }
}

impl MarginOracle for MarginRsOracle {
    fn fill_subset_semantics(&self) -> FillSubsetSemantics {
        self.semantics
    }

    fn evaluate_margin(&self, query: &MarginQuery<'_>) -> Result<MarginResult, RiskError> {
        let account_mr = MrAccountId::new(format!("acc-{}", query.account.0))
            .map_err(|e| RiskError::MarginOracle(e.to_string()))?;

        #[derive(Clone, Copy)]
        struct LineSpec {
            kind: InstrumentKind,
            q: i64,
            mark: u128,
            lot_size: u128,
            num: u128,
            den: u128,
            buys: u64,
            sells: u64,
            loss_sum: i128,
            raw_cash_net: i128,
        }

        let mut lines: BTreeMap<InstrumentId, LineSpec> = BTreeMap::new();
        for pos in query.positions {
            lines.insert(
                pos.instrument_id,
                LineSpec {
                    kind: pos.kind,
                    q: pos.position_lots,
                    mark: pos.mark_price_ticks,
                    lot_size: pos.lot_size,
                    num: pos.contract_num,
                    den: pos.contract_den,
                    buys: 0,
                    sells: 0,
                    loss_sum: 0,
                    raw_cash_net: 0,
                },
            );
        }

        for ord in query.resting_orders {
            if ord.res_excluded && ord.kind == InstrumentKind::Spot && ord.side == Side::Buy {
                continue;
            }
            let entry = lines.entry(ord.instrument_id).or_insert(LineSpec {
                kind: ord.kind,
                q: 0,
                mark: ord.mark_price_ticks,
                lot_size: ord.lot_size,
                num: ord.contract_num,
                den: ord.contract_den,
                buys: 0,
                sells: 0,
                loss_sum: 0,
                raw_cash_net: 0,
            });
            match ord.side {
                Side::Buy => entry.buys = entry.buys.saturating_add(ord.qty_lots),
                Side::Sell => entry.sells = entry.sells.saturating_add(ord.qty_lots),
            }
            let add_loss = match query.fee_treatment {
                FeeTreatment::RestingFeesIncluded => ord.frag_loss_quanta,
                FeeTreatment::Adr0014 => ord.raw_loss_quanta.max(0),
            };
            entry.loss_sum = entry
                .loss_sum
                .checked_add(add_loss)
                .ok_or(RiskError::ArithmeticOverflow)?;
        }

        let mut im_pos_only = 0_i128;
        let mut mm_total = 0_i128;
        let mut required_with_orders = 0_i128;

        for (inst, spec) in &lines {
            if spec.kind == InstrumentKind::Spot {
                continue;
            }
            let q = i128::from(spec.q);
            let (im_q, mm_q) = self.eval_single_leg_lots(
                &account_mr,
                *inst,
                q,
                spec.mark,
                spec.lot_size,
                spec.num,
                spec.den,
            )?;
            im_pos_only = im_pos_only
                .checked_add(im_q)
                .ok_or(RiskError::ArithmeticOverflow)?;
            mm_total = mm_total
                .checked_add(mm_q)
                .ok_or(RiskError::ArithmeticOverflow)?;

            let line_req = match self.semantics {
                FillSubsetSemantics::WorstCaseFillSubset => {
                    let (im_b, _) = self.eval_single_leg_lots(
                        &account_mr,
                        *inst,
                        q + i128::from(spec.buys),
                        spec.mark,
                        spec.lot_size,
                        spec.num,
                        spec.den,
                    )?;
                    let (im_s, _) = self.eval_single_leg_lots(
                        &account_mr,
                        *inst,
                        q - i128::from(spec.sells),
                        spec.mark,
                        spec.lot_size,
                        spec.num,
                        spec.den,
                    )?;
                    let worst_im = im_q.max(im_b).max(im_s);
                    worst_im
                        .checked_add(spec.loss_sum)
                        .ok_or(RiskError::ArithmeticOverflow)?
                }
                FillSubsetSemantics::AllOrdersFilled => {
                    let net_lots = q + i128::from(spec.buys) - i128::from(spec.sells);
                    let (im_net, _) = self.eval_single_leg_lots(
                        &account_mr,
                        *inst,
                        net_lots,
                        spec.mark,
                        spec.lot_size,
                        spec.num,
                        spec.den,
                    )?;
                    im_net
                        .checked_add(spec.raw_cash_net)
                        .and_then(|v| v.checked_add(spec.loss_sum))
                        .ok_or(RiskError::ArithmeticOverflow)?
                }
            };
            required_with_orders = required_with_orders
                .checked_add(line_req)
                .ok_or(RiskError::ArithmeticOverflow)?;
        }

        Ok(MarginResult {
            initial_margin_positions_only: im_pos_only,
            maintenance_margin: mm_total,
            required_with_orders,
        })
    }
}
