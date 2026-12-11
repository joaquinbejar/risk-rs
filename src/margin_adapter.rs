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

use crate::incremental::{IncrementalAccountCache, LinearMarginTier};
use crate::traits::{MarginOracle, MarginQuery, MarginResult};
use crate::types::{
    FeeTreatment, FillSubsetSemantics, InstrumentId, InstrumentKind, RiskError, Side,
};

const MAX_DECIMAL_SCALE: u32 = 28;
const PREALLOC_INST_IDS: usize = 64;

fn u64_to_mr_inst_buf(idx: usize) -> Result<MrInstrumentId, RiskError> {
    // Format "i-<idx>" into a stack buffer to avoid `format!` heap allocation.
    let mut buf = [0_u8; 24];
    buf[0] = b'i';
    buf[1] = b'-';
    let mut n = idx;
    let mut digits = [0_u8; 20];
    let mut len = 0_usize;
    if n == 0 {
        digits[0] = b'0';
        len = 1;
    } else {
        while n > 0 {
            digits[len] = b'0' + (n % 10) as u8;
            len += 1;
            n /= 10;
        }
    }
    for i in 0..len {
        buf[2 + i] = digits[len - 1 - i];
    }
    let s = core::str::from_utf8(&buf[..2 + len])
        .map_err(|_| RiskError::InvalidInput("invalid instrument id buffer"))?;
    MrInstrumentId::new(s).map_err(|e| RiskError::MarginOracle(e.to_string()))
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

#[derive(Clone, Copy)]
struct LineSpec {
    instrument_id: InstrumentId,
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
    im_q: i128,
    mm_q: i128,
    im_b: i128,
    im_s: i128,
}

/// Authoritative [`MarginOracle`] backed by `margin-rs 0.3` [`TieredLinearIm`].
///
/// Enforces exact equivalence with [`IncrementalAccountCache`]
/// under matching [`FillSubsetSemantics`] (**I5**).
#[derive(Debug, Clone)]
pub struct MarginRsOracle {
    rule: TieredLinearIm,
    currency: MrAsset,
    venue: MrVenueId,
    default_account: MrAccountId,
    cached_inst_ids: Vec<MrInstrumentId>,
    cash_dp: u32,
    semantics: FillSubsetSemantics,
}

impl MarginRsOracle {
    /// Builds a [`MarginRsOracle`] wrapping [`TieredLinearIm`] from integer tier settings.
    ///
    /// # Errors
    /// Returns [`RiskError`] if `cash_dp > 28`, tier conversions overflow `Decimal`, or
    /// `margin-rs` rejects tier rates or scale.
    pub fn new(
        tiers: &[LinearMarginTier],
        cash_dp: u32,
        semantics: FillSubsetSemantics,
    ) -> Result<Self, RiskError> {
        if cash_dp > MAX_DECIMAL_SCALE {
            return Err(RiskError::InvalidConfig(
                "MarginRsOracle cash_dp must be <= 28",
            ));
        }
        let currency = MrAsset::new("USDC").map_err(|e| RiskError::MarginOracle(e.to_string()))?;
        let venue = MrVenueId::new("VENUE").map_err(|e| RiskError::MarginOracle(e.to_string()))?;
        let default_account =
            MrAccountId::new("acc-0").map_err(|e| RiskError::MarginOracle(e.to_string()))?;

        let mut mr_tiers = Vec::with_capacity(tiers.len());
        for t in tiers {
            let floor_i128 =
                i128::try_from(t.floor_notional).map_err(|_| RiskError::ArithmeticOverflow)?;
            let floor = Decimal::try_from_i128_with_scale(floor_i128, cash_dp)
                .map_err(|_| RiskError::ArithmeticOverflow)?;
            let initial_rate = Decimal::try_from_i128_with_scale(i128::from(t.im_bps), 4)
                .map_err(|_| RiskError::ArithmeticOverflow)?;
            let maintenance_rate = Decimal::try_from_i128_with_scale(i128::from(t.mm_bps), 4)
                .map_err(|_| RiskError::ArithmeticOverflow)?;
            mr_tiers.push(MarginTier {
                floor,
                initial_rate,
                maintenance_rate,
            });
        }

        let rule = TieredLinearIm::new(
            RuleId::new("risk-rs-linear", 1),
            currency.clone(),
            cash_dp,
            mr_tiers,
        )
        .map_err(|e| RiskError::MarginOracle(e.to_string()))?;

        let mut cached_inst_ids = Vec::with_capacity(PREALLOC_INST_IDS);
        for i in 0..PREALLOC_INST_IDS {
            cached_inst_ids.push(u64_to_mr_inst_buf(i)?);
        }

        Ok(Self {
            rule,
            currency,
            venue,
            default_account,
            cached_inst_ids,
            cash_dp,
            semantics,
        })
    }

    #[inline]
    fn mr_inst_for_slot(&self, slot: usize) -> Result<MrInstrumentId, RiskError> {
        if let Some(id) = self.cached_inst_ids.get(slot) {
            Ok(id.clone())
        } else {
            u64_to_mr_inst_buf(slot)
        }
    }

    fn build_exposure_position(
        &self,
        slot: usize,
        lots: i128,
        mark_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
    ) -> Result<ExposurePosition, RiskError> {
        if lot_size == 0 || contract_num == 0 || contract_den == 0 {
            return Err(RiskError::InvalidInput(
                "lot_size, contract_num, and contract_den must be positive",
            ));
        }
        let scale = lot_size
            .checked_mul(contract_num)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let (contracts, mult, mark) = if scale % contract_den == 0 {
            let exact_mult = scale / contract_den;
            let mult_i128 =
                i128::try_from(exact_mult).map_err(|_| RiskError::ArithmeticOverflow)?;
            let mark_i128 =
                i128::try_from(mark_ticks).map_err(|_| RiskError::ArithmeticOverflow)?;
            (
                Decimal::try_from_i128_with_scale(lots, 0)
                    .map_err(|_| RiskError::ArithmeticOverflow)?,
                Decimal::try_from_i128_with_scale(mult_i128, 0)
                    .map_err(|_| RiskError::ArithmeticOverflow)?,
                Decimal::try_from_i128_with_scale(mark_i128, self.cash_dp)
                    .map_err(|_| RiskError::ArithmeticOverflow)?,
            )
        } else if let Some(raw_num) = lots
            .unsigned_abs()
            .checked_mul(mark_ticks)
            .and_then(|v| v.checked_mul(scale))
            .filter(|&r| r % contract_den == 0)
        {
            let exact_notional = raw_num / contract_den;
            let notional_i128 =
                i128::try_from(exact_notional).map_err(|_| RiskError::ArithmeticOverflow)?;
            let sign = if lots < 0 { -1_i128 } else { 1_i128 };
            (
                Decimal::try_from_i128_with_scale(sign, 0)
                    .map_err(|_| RiskError::ArithmeticOverflow)?,
                Decimal::ONE,
                Decimal::try_from_i128_with_scale(notional_i128, self.cash_dp)
                    .map_err(|_| RiskError::ArithmeticOverflow)?,
            )
        } else {
            let m_i128 = i128::try_from(scale).map_err(|_| RiskError::ArithmeticOverflow)?;
            let den_i128 =
                i128::try_from(contract_den).map_err(|_| RiskError::ArithmeticOverflow)?;
            let num_dec = Decimal::try_from_i128_with_scale(m_i128, 0)
                .map_err(|_| RiskError::ArithmeticOverflow)?;
            let den_dec = Decimal::try_from_i128_with_scale(den_i128, 0)
                .map_err(|_| RiskError::ArithmeticOverflow)?;
            let mult = num_dec
                .checked_div(den_dec)
                .ok_or(RiskError::ArithmeticOverflow)?;
            let mark_i128 =
                i128::try_from(mark_ticks).map_err(|_| RiskError::ArithmeticOverflow)?;
            let mark = Decimal::try_from_i128_with_scale(mark_i128, self.cash_dp)
                .map_err(|_| RiskError::ArithmeticOverflow)?;
            (
                Decimal::try_from_i128_with_scale(lots, 0)
                    .map_err(|_| RiskError::ArithmeticOverflow)?,
                mult,
                mark,
            )
        };
        Ok(ExposurePosition {
            instrument: self.mr_inst_for_slot(slot)?,
            product: ProductKind::LinearPerpetual,
            settlement: self.currency.clone(),
            contracts,
            size: ContractSize::Multiplier(mult),
            mark,
        })
    }

    fn eval_batch(
        &self,
        view: &mut ExposureView,
        lines: &mut [LineSpec],
        batch_map: &mut Vec<usize>,
        mode: u8, // 0 = q (im_q, mm_q), 1 = q+buys (im_b), 2 = q-sells (im_s), 3 = net (im_b)
    ) -> Result<(), RiskError> {
        view.positions.clear();
        batch_map.clear();
        for (idx, spec) in lines.iter().enumerate() {
            if spec.kind == InstrumentKind::Spot {
                continue;
            }
            let lots = match mode {
                0 => i128::from(spec.q),
                1 => {
                    if spec.buys == 0 {
                        continue;
                    }
                    i128::from(spec.q) + i128::from(spec.buys)
                }
                2 => {
                    if spec.sells == 0 {
                        continue;
                    }
                    i128::from(spec.q) - i128::from(spec.sells)
                }
                _ => {
                    if spec.buys == 0 && spec.sells == 0 {
                        continue;
                    }
                    i128::from(spec.q) + i128::from(spec.buys) - i128::from(spec.sells)
                }
            };
            if lots == 0 || spec.mark == 0 {
                continue;
            }
            let pos = self.build_exposure_position(
                batch_map.len(),
                lots,
                spec.mark,
                spec.lot_size,
                spec.num,
                spec.den,
            )?;
            view.positions.push(pos);
            batch_map.push(idx);
        }
        if view.positions.is_empty() {
            return Ok(());
        }
        let req = self
            .rule
            .requirement(view)
            .map_err(|e| RiskError::MarginOracle(e.to_string()))?;
        for (&line_idx, pos_req) in batch_map.iter().zip(req.positions.iter()) {
            let im = decimal_to_quanta(pos_req.initial, self.cash_dp)?;
            match mode {
                0 => {
                    let mm = decimal_to_quanta(pos_req.maintenance, self.cash_dp)?;
                    lines[line_idx].im_q = im;
                    lines[line_idx].mm_q = mm;
                }
                1 | 3 => lines[line_idx].im_b = im,
                _ => lines[line_idx].im_s = im,
            }
        }
        Ok(())
    }
}

impl MarginOracle for MarginRsOracle {
    fn fill_subset_semantics(&self) -> FillSubsetSemantics {
        self.semantics
    }

    fn evaluate_margin(&self, query: &MarginQuery<'_>) -> Result<MarginResult, RiskError> {
        if self.semantics == FillSubsetSemantics::AllOrdersFilled
            && query.fee_treatment == FeeTreatment::RestingFeesIncluded
        {
            return Err(RiskError::InvalidConfig(
                "(AllOrdersFilled, RestingFeesIncluded) is forbidden; AllOrdersFilled requires FeeTreatment::Adr0014",
            ));
        }

        let mut lines: Vec<LineSpec> = Vec::with_capacity(query.positions.len());
        let use_linear_lookup = query.positions.len() <= 16 && query.resting_orders.len() <= 16;
        let mut idx_map: BTreeMap<InstrumentId, usize> = BTreeMap::new();

        for pos in query.positions {
            if pos.lot_size == 0
                || pos.contract_num == 0
                || pos.contract_den == 0
                || pos.tick_size == 0
                || (pos.kind != InstrumentKind::Option && pos.mark_price_ticks == 0)
            {
                return Err(RiskError::InvalidInput(
                    "position requires positive multipliers, tick_size, and non-option mark",
                ));
            }
            let spec = LineSpec {
                instrument_id: pos.instrument_id,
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
                im_q: 0,
                mm_q: 0,
                im_b: 0,
                im_s: 0,
            };
            if use_linear_lookup {
                if let Some(existing) = lines
                    .iter_mut()
                    .find(|l| l.instrument_id == pos.instrument_id)
                {
                    *existing = spec;
                } else {
                    lines.push(spec);
                }
            } else if let Some(&slot) = idx_map.get(&pos.instrument_id) {
                lines[slot] = spec;
            } else {
                let slot = lines.len();
                lines.push(spec);
                idx_map.insert(pos.instrument_id, slot);
            }
        }

        for ord in query.resting_orders {
            if ord.lot_size == 0
                || ord.contract_num == 0
                || ord.contract_den == 0
                || ord.tick_size == 0
                || (ord.kind != InstrumentKind::Option && ord.mark_price_ticks == 0)
            {
                return Err(RiskError::InvalidInput(
                    "resting order requires positive multipliers, tick_size, and non-option mark",
                ));
            }
            if ord.res_excluded && ord.kind == InstrumentKind::Spot && ord.side == Side::Buy {
                continue;
            }
            let slot = if use_linear_lookup {
                if let Some(pos) = lines
                    .iter()
                    .position(|l| l.instrument_id == ord.instrument_id)
                {
                    pos
                } else {
                    lines.push(LineSpec {
                        instrument_id: ord.instrument_id,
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
                        im_q: 0,
                        mm_q: 0,
                        im_b: 0,
                        im_s: 0,
                    });
                    lines.len() - 1
                }
            } else if let Some(&slot) = idx_map.get(&ord.instrument_id) {
                slot
            } else {
                let slot = lines.len();
                lines.push(LineSpec {
                    instrument_id: ord.instrument_id,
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
                    im_q: 0,
                    mm_q: 0,
                    im_b: 0,
                    im_s: 0,
                });
                idx_map.insert(ord.instrument_id, slot);
                slot
            };

            let entry = &mut lines[slot];
            match ord.side {
                Side::Buy => {
                    entry.buys = entry
                        .buys
                        .checked_add(ord.qty_lots)
                        .ok_or(RiskError::ArithmeticOverflow)?;
                }
                Side::Sell => {
                    entry.sells = entry
                        .sells
                        .checked_add(ord.qty_lots)
                        .ok_or(RiskError::ArithmeticOverflow)?;
                }
            }
            let add_loss = match query.fee_treatment {
                FeeTreatment::RestingFeesIncluded => ord.frag_loss_quanta,
                FeeTreatment::Adr0014 => ord.raw_loss_quanta.max(0),
            };
            entry.loss_sum = entry
                .loss_sum
                .checked_add(add_loss)
                .ok_or(RiskError::ArithmeticOverflow)?;

            if self.semantics == FillSubsetSemantics::AllOrdersFilled {
                let cash_move = IncrementalAccountCache::order_cash_signed_cq(
                    1,
                    ord.side,
                    ord.qty_lots,
                    ord.limit_price_ticks,
                    ord.lot_size,
                    ord.contract_num,
                    ord.contract_den,
                )?;
                entry.raw_cash_net = entry
                    .raw_cash_net
                    .checked_add(cash_move)
                    .ok_or(RiskError::ArithmeticOverflow)?;
            }
        }

        if lines.is_empty() {
            return Ok(MarginResult::default());
        }

        let mut view = ExposureView {
            account: self.default_account.clone(),
            venue: self.venue.clone(),
            positions: Vec::with_capacity(lines.len()),
        };
        let mut batch_map: Vec<usize> = Vec::with_capacity(lines.len());

        // 1) Base positions (q != 0)
        self.eval_batch(&mut view, &mut lines, &mut batch_map, 0)?;

        // Pre-fill defaults for zero-order legs; legs with orders that net to 0 lots start at 0.
        for spec in &mut lines {
            match self.semantics {
                FillSubsetSemantics::WorstCaseFillSubset => {
                    spec.im_b = if spec.buys == 0 { spec.im_q } else { 0 };
                    spec.im_s = if spec.sells == 0 { spec.im_q } else { 0 };
                }
                FillSubsetSemantics::AllOrdersFilled => {
                    spec.im_b = if spec.buys == 0 && spec.sells == 0 {
                        spec.im_q
                    } else {
                        0
                    };
                    spec.im_s = 0;
                }
            }
        }

        // 2) Order legs (reusing the same ExposureView and batch_map buffers).
        match self.semantics {
            FillSubsetSemantics::WorstCaseFillSubset => {
                self.eval_batch(&mut view, &mut lines, &mut batch_map, 1)?;
                self.eval_batch(&mut view, &mut lines, &mut batch_map, 2)?;
            }
            FillSubsetSemantics::AllOrdersFilled => {
                self.eval_batch(&mut view, &mut lines, &mut batch_map, 3)?;
            }
        }

        let mut im_pos_only = 0_i128;
        let mut mm_total = 0_i128;
        let mut required_with_orders = 0_i128;

        for spec in &lines {
            if spec.kind == InstrumentKind::Spot {
                continue;
            }
            im_pos_only = im_pos_only
                .checked_add(spec.im_q)
                .ok_or(RiskError::ArithmeticOverflow)?;
            mm_total = mm_total
                .checked_add(spec.mm_q)
                .ok_or(RiskError::ArithmeticOverflow)?;

            let line_req = match self.semantics {
                FillSubsetSemantics::WorstCaseFillSubset => {
                    let worst_im = spec.im_q.max(spec.im_b).max(spec.im_s);
                    worst_im
                        .checked_add(spec.loss_sum)
                        .ok_or(RiskError::ArithmeticOverflow)?
                }
                FillSubsetSemantics::AllOrdersFilled => {
                    let q = i128::from(spec.q);
                    let net_lots = q + i128::from(spec.buys) - i128::from(spec.sells);
                    let value_old = IncrementalAccountCache::signed_value_cq(
                        1,
                        q,
                        spec.mark,
                        spec.lot_size,
                        spec.num,
                        spec.den,
                    )?;
                    let value_new = IncrementalAccountCache::signed_value_cq(
                        1,
                        net_lots,
                        spec.mark,
                        spec.lot_size,
                        spec.num,
                        spec.den,
                    )?;
                    let dv = spec
                        .raw_cash_net
                        .checked_add(value_new)
                        .and_then(|v| v.checked_sub(value_old))
                        .ok_or(RiskError::ArithmeticOverflow)?;
                    spec.im_b
                        .checked_sub(dv)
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
