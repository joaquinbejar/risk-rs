//! Adapter bridging `margin-rs 0.3` rules into [`MarginOracle`] for differential
//! oracle verification and out-of-domain fallback evaluation (`feature = "margin"`,
//! ADR 0002 §2 & ADR 0003 §4).

use std::sync::Mutex;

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
use crate::traits::{MarginOracle, MarginQuery, MarginResult, quantize_fee_quanta};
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

#[inline]
fn ceil_to_quantum(value: i128, cash_quantum: u128) -> Result<i128, RiskError> {
    if cash_quantum == 1 || value == 0 {
        return Ok(value);
    }
    if value < 0 {
        return Err(RiskError::MarginOracle(
            "negative margin requirement cannot be quantized".to_string(),
        ));
    }
    quantize_fee_quanta(value as u128, 1, cash_quantum, true)
}

#[inline]
const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

#[derive(Debug, Clone)]
struct OracleSlotMap {
    entries: Vec<Option<(u64, usize)>>,
    len: usize,
}

impl OracleSlotMap {
    fn with_capacity(expected_items: usize) -> Self {
        let cap = expected_items.max(16).saturating_mul(4).next_power_of_two();
        Self {
            entries: vec![None; cap],
            len: 0,
        }
    }

    #[inline]
    fn clear(&mut self) {
        if self.len > 0 {
            self.entries.fill(None);
            self.len = 0;
        }
    }

    #[inline]
    fn get(&self, key: u64) -> Option<usize> {
        let mask = self.entries.len() - 1;
        let mut idx = (splitmix64(key) as usize) & mask;
        loop {
            match self.entries[idx] {
                Some((k, val)) if k == key => return Some(val),
                Some(_) => idx = (idx + 1) & mask,
                None => return None,
            }
        }
    }

    #[cold]
    fn grow_and_rehash(&mut self) {
        let new_cap = (self.entries.len() * 2).max(64);
        let mask = new_cap - 1;
        let mut new_entries = vec![None; new_cap];
        for item in self.entries.iter().flatten() {
            let (k, v) = *item;
            let mut idx = (splitmix64(k) as usize) & mask;
            while new_entries[idx].is_some() {
                idx = (idx + 1) & mask;
            }
            new_entries[idx] = Some((k, v));
        }
        self.entries = new_entries;
    }

    #[inline]
    fn insert(&mut self, key: u64, slot: usize) {
        if (self.len + 1).saturating_mul(2) > self.entries.len() {
            self.grow_and_rehash();
        }
        let mask = self.entries.len() - 1;
        let mut idx = (splitmix64(key) as usize) & mask;
        loop {
            match &mut self.entries[idx] {
                Some((k, val)) if *k == key => {
                    *val = slot;
                    return;
                }
                Some(_) => idx = (idx + 1) & mask,
                slot_ref @ None => {
                    *slot_ref = Some((key, slot));
                    self.len += 1;
                    return;
                }
            }
        }
    }
}

#[derive(Debug)]
struct OracleScratch {
    lines: Vec<LineSpec>,
    slot_map: OracleSlotMap,
    batch_map: Vec<usize>,
    view: ExposureView,
    cached_positions: Vec<ExposurePosition>,
}

impl OracleScratch {
    fn new(
        account: &MrAccountId,
        venue: &MrVenueId,
        currency: &MrAsset,
        cached_inst_ids: &[MrInstrumentId],
    ) -> Self {
        let mut cached_positions = Vec::with_capacity(cached_inst_ids.len());
        for inst in cached_inst_ids {
            cached_positions.push(ExposurePosition {
                instrument: inst.clone(),
                product: ProductKind::LinearPerpetual,
                settlement: currency.clone(),
                contracts: Decimal::ZERO,
                size: ContractSize::Multiplier(Decimal::ONE),
                mark: Decimal::ONE,
            });
        }
        Self {
            lines: Vec::with_capacity(PREALLOC_INST_IDS),
            slot_map: OracleSlotMap::with_capacity(PREALLOC_INST_IDS),
            batch_map: Vec::with_capacity(PREALLOC_INST_IDS),
            view: ExposureView {
                account: account.clone(),
                venue: venue.clone(),
                positions: Vec::with_capacity(PREALLOC_INST_IDS),
            },
            cached_positions,
        }
    }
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

impl core::fmt::Debug for LineSpec {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("LineSpec")
            .field("instrument_id", &self.instrument_id)
            .field("q", &self.q)
            .finish()
    }
}

/// Authoritative [`MarginOracle`] backed by `margin-rs 0.3` [`TieredLinearIm`].
///
/// Enforces exact equivalence with [`IncrementalAccountCache`]
/// under matching [`FillSubsetSemantics`] (**I5**).
#[derive(Debug)]
pub struct MarginRsOracle {
    rule: TieredLinearIm,
    currency: MrAsset,
    venue: MrVenueId,
    default_account: MrAccountId,
    cached_inst_ids: Vec<MrInstrumentId>,
    cash_dp: u32,
    cash_quantum: u128,
    semantics: FillSubsetSemantics,
    scratch: Mutex<OracleScratch>,
}

impl Clone for MarginRsOracle {
    fn clone(&self) -> Self {
        let scratch = OracleScratch::new(
            &self.default_account,
            &self.venue,
            &self.currency,
            &self.cached_inst_ids,
        );
        Self {
            rule: self.rule.clone(),
            currency: self.currency.clone(),
            venue: self.venue.clone(),
            default_account: self.default_account.clone(),
            cached_inst_ids: self.cached_inst_ids.clone(),
            cash_dp: self.cash_dp,
            cash_quantum: self.cash_quantum,
            semantics: self.semantics,
            scratch: Mutex::new(scratch),
        }
    }
}

impl MarginRsOracle {
    /// Builds a [`MarginRsOracle`] wrapping [`TieredLinearIm`] from integer tier settings
    /// with `cash_quantum = 1`.
    ///
    /// # Errors
    /// Returns [`RiskError`] if `cash_dp > 28`, tier conversions overflow `Decimal`, or
    /// `margin-rs` rejects tier rates or scale.
    pub fn new(
        tiers: &[LinearMarginTier],
        cash_dp: u32,
        semantics: FillSubsetSemantics,
    ) -> Result<Self, RiskError> {
        Self::new_with_quantum(tiers, cash_dp, 1, semantics)
    }

    /// Builds a [`MarginRsOracle`] wrapping [`TieredLinearIm`] from integer tier settings
    /// and explicit `cash_quantum >= 1`.
    ///
    /// # Errors
    /// Returns [`RiskError`] if `cash_quantum == 0`, `cash_dp > 28`, tier conversions overflow
    /// `Decimal`, or `margin-rs` rejects tier rates or scale.
    pub fn new_with_quantum(
        tiers: impl AsRef<[LinearMarginTier]>,
        cash_dp: u32,
        cash_quantum: u128,
        semantics: FillSubsetSemantics,
    ) -> Result<Self, RiskError> {
        if cash_quantum == 0 {
            return Err(RiskError::InvalidConfig(
                "MarginRsOracle cash_quantum must be >= 1",
            ));
        }
        if cash_dp > MAX_DECIMAL_SCALE {
            return Err(RiskError::InvalidConfig(
                "MarginRsOracle cash_dp must be <= 28",
            ));
        }
        let currency = MrAsset::new("USDC").map_err(|e| RiskError::MarginOracle(e.to_string()))?;
        let venue = MrVenueId::new("VENUE").map_err(|e| RiskError::MarginOracle(e.to_string()))?;
        let default_account =
            MrAccountId::new("acc-0").map_err(|e| RiskError::MarginOracle(e.to_string()))?;

        let tier_slice = tiers.as_ref();
        let mut mr_tiers = Vec::with_capacity(tier_slice.len());
        for t in tier_slice {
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

        let scratch = OracleScratch::new(&default_account, &venue, &currency, &cached_inst_ids);

        Ok(Self {
            rule,
            currency,
            venue,
            default_account,
            cached_inst_ids,
            cash_dp,
            cash_quantum,
            semantics,
            scratch: Mutex::new(scratch),
        })
    }

    /// Configured cash quantum grid unit for this oracle.
    #[must_use]
    pub const fn cash_quantum(&self) -> u128 {
        self.cash_quantum
    }

    #[inline]
    fn mr_inst_for_slot(&self, slot: usize) -> Result<MrInstrumentId, RiskError> {
        if let Some(id) = self.cached_inst_ids.get(slot) {
            Ok(id.clone())
        } else {
            u64_to_mr_inst_buf(slot)
        }
    }

    fn compute_contracts_mult_mark(
        &self,
        lots: i128,
        mark_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
    ) -> Result<(Decimal, Decimal, Decimal), RiskError> {
        if lot_size == 0 || contract_num == 0 || contract_den == 0 {
            return Err(RiskError::InvalidInput(
                "lot_size, contract_num, and contract_den must be positive",
            ));
        }
        let scale = lot_size
            .checked_mul(contract_num)
            .ok_or(RiskError::ArithmeticOverflow)?;
        if scale % contract_den == 0 {
            let exact_mult = scale / contract_den;
            let mult_i128 =
                i128::try_from(exact_mult).map_err(|_| RiskError::ArithmeticOverflow)?;
            let mark_i128 =
                i128::try_from(mark_ticks).map_err(|_| RiskError::ArithmeticOverflow)?;
            Ok((
                Decimal::try_from_i128_with_scale(lots, 0)
                    .map_err(|_| RiskError::ArithmeticOverflow)?,
                Decimal::try_from_i128_with_scale(mult_i128, 0)
                    .map_err(|_| RiskError::ArithmeticOverflow)?,
                Decimal::try_from_i128_with_scale(mark_i128, self.cash_dp)
                    .map_err(|_| RiskError::ArithmeticOverflow)?,
            ))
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
            Ok((
                Decimal::try_from_i128_with_scale(sign, 0)
                    .map_err(|_| RiskError::ArithmeticOverflow)?,
                Decimal::ONE,
                Decimal::try_from_i128_with_scale(notional_i128, self.cash_dp)
                    .map_err(|_| RiskError::ArithmeticOverflow)?,
            ))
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
            Ok((
                Decimal::try_from_i128_with_scale(lots, 0)
                    .map_err(|_| RiskError::ArithmeticOverflow)?,
                mult,
                mark,
            ))
        }
    }

    fn eval_batch(
        &self,
        scratch: &mut OracleScratch,
        mode: u8, // 0 = q (im_q, mm_q), 1 = q+buys (im_b), 2 = q-sells (im_s), 3 = net (im_b)
    ) -> Result<(), RiskError> {
        scratch.view.positions.clear();
        scratch.batch_map.clear();
        for (idx, spec) in scratch.lines.iter().enumerate() {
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
            let slot = scratch.batch_map.len();
            while scratch.cached_positions.len() <= slot {
                let next_slot = scratch.cached_positions.len();
                scratch.cached_positions.push(ExposurePosition {
                    instrument: self.mr_inst_for_slot(next_slot)?,
                    product: ProductKind::LinearPerpetual,
                    settlement: self.currency.clone(),
                    contracts: Decimal::ZERO,
                    size: ContractSize::Multiplier(Decimal::ONE),
                    mark: Decimal::ONE,
                });
            }
            let (contracts, mult, mark) = self.compute_contracts_mult_mark(
                lots,
                spec.mark,
                spec.lot_size,
                spec.num,
                spec.den,
            )?;
            let entry = &mut scratch.cached_positions[slot];
            entry.contracts = contracts;
            entry.size = ContractSize::Multiplier(mult);
            entry.mark = mark;
            scratch.batch_map.push(idx);
        }
        let count = scratch.batch_map.len();
        if count == 0 {
            return Ok(());
        }
        scratch
            .view
            .positions
            .extend(scratch.cached_positions.drain(..count));
        let req_res = self
            .rule
            .requirement(&scratch.view)
            .map_err(|e| RiskError::MarginOracle(e.to_string()));
        scratch
            .cached_positions
            .splice(0..0, scratch.view.positions.drain(..));
        let req = req_res?;

        for (&line_idx, pos_req) in scratch.batch_map.iter().zip(req.positions.iter()) {
            let im_raw = decimal_to_quanta(pos_req.initial, self.cash_dp)?;
            let im = ceil_to_quantum(im_raw, self.cash_quantum)?;
            match mode {
                0 => {
                    let mm_raw = decimal_to_quanta(pos_req.maintenance, self.cash_dp)?;
                    let mm = ceil_to_quantum(mm_raw, self.cash_quantum)?;
                    scratch.lines[line_idx].im_q = im;
                    scratch.lines[line_idx].mm_q = mm;
                }
                1 | 3 => scratch.lines[line_idx].im_b = im,
                _ => scratch.lines[line_idx].im_s = im,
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

        let mut scratch = self
            .scratch
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        scratch.lines.clear();
        scratch.slot_map.clear();
        let use_linear_lookup = query.positions.len() <= 16 && query.resting_orders.len() <= 16;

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
                if let Some(existing) = scratch
                    .lines
                    .iter_mut()
                    .find(|l| l.instrument_id == pos.instrument_id)
                {
                    *existing = spec;
                } else {
                    scratch.lines.push(spec);
                }
            } else if let Some(slot) = scratch.slot_map.get(pos.instrument_id.0) {
                scratch.lines[slot] = spec;
            } else {
                let slot = scratch.lines.len();
                scratch.lines.push(spec);
                scratch.slot_map.insert(pos.instrument_id.0, slot);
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
                if let Some(pos) = scratch
                    .lines
                    .iter()
                    .position(|l| l.instrument_id == ord.instrument_id)
                {
                    pos
                } else {
                    scratch.lines.push(LineSpec {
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
                    scratch.lines.len() - 1
                }
            } else if let Some(slot) = scratch.slot_map.get(ord.instrument_id.0) {
                slot
            } else {
                let slot = scratch.lines.len();
                scratch.lines.push(LineSpec {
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
                scratch.slot_map.insert(ord.instrument_id.0, slot);
                slot
            };

            let entry = &mut scratch.lines[slot];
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
                    self.cash_quantum,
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

        if scratch.lines.is_empty() {
            return Ok(MarginResult::default());
        }

        // 1) Base positions (q != 0)
        self.eval_batch(&mut scratch, 0)?;

        // Pre-fill defaults for zero-order legs; legs with orders that net to 0 lots start at 0.
        for spec in &mut scratch.lines {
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

        // 2) Order legs (reusing the same ExposureView, cached_positions, and batch_map buffers).
        match self.semantics {
            FillSubsetSemantics::WorstCaseFillSubset => {
                self.eval_batch(&mut scratch, 1)?;
                self.eval_batch(&mut scratch, 2)?;
            }
            FillSubsetSemantics::AllOrdersFilled => {
                self.eval_batch(&mut scratch, 3)?;
            }
        }

        let mut im_pos_only = 0_i128;
        let mut mm_total = 0_i128;
        let mut required_with_orders = 0_i128;

        for spec in &scratch.lines {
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
                        self.cash_quantum,
                        q,
                        spec.mark,
                        spec.lot_size,
                        spec.num,
                        spec.den,
                    )?;
                    let value_new = IncrementalAccountCache::signed_value_cq(
                        self.cash_quantum,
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
