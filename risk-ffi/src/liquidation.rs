//! Liquidation prices that the host gives through a callback of `risk_account_snapshot_t`.

#![allow(non_camel_case_types)]

use core::cell::RefCell;
use core::ffi::c_void;
use core::mem::size_of;

use risk_core::{
    FeeTreatment, InstrumentKind, LiquidationPrice, LiquidationPriceSource, LiquidationQuery,
    RestingOrderExposure, RiskError, Side,
};

use crate::isolated::{encode_bucket, risk_margin_bucket_t};
use crate::types::{
    RISK_FEE_TREATMENT_ADR0014, RISK_FEE_TREATMENT_RESTING_FEES_INCLUDED,
    RISK_INSTRUMENT_LINEAR_FUTURE_OR_PERP, RISK_INSTRUMENT_OPTION, RISK_INSTRUMENT_SPOT,
    RISK_SIDE_BUY, RISK_SIDE_SELL, risk_account_leverage_t, risk_fee_treatment_t, risk_i128_t,
    risk_instrument_kind_t, risk_leverage_t, risk_position_entry_t, risk_side_t, risk_u128_t,
};

/// Answer of a `risk_liquidation_price_fn`: `RISK_LIQUIDATION_*`. Any other value is an error.
pub type risk_liquidation_answer_t = u32;
/// The host does not know the price now.
pub const RISK_LIQUIDATION_UNKNOWN: risk_liquidation_answer_t = 0;
/// The price is in `out_price_ticks`.
pub const RISK_LIQUIDATION_AT_PRICE: risk_liquidation_answer_t = 1;
/// No price of the target liquidates the position.
pub const RISK_LIQUIDATION_NOT_LIQUIDATABLE: risk_liquidation_answer_t = 2;
/// The price could not be computed. The gate treats it like `RISK_LIQUIDATION_UNKNOWN`.
pub const RISK_LIQUIDATION_ERROR: risk_liquidation_answer_t = 3;

/// Array element: an order or a hold in `risk_liquidation_query_t`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_resting_order_t {
    /// Instrument identifier.
    pub instrument_id: u64,
    /// Instrument kind (`RISK_INSTRUMENT_*`).
    pub kind: risk_instrument_kind_t,
    /// Side (`RISK_SIDE_*`).
    pub side: risk_side_t,
    /// Lots not filled yet.
    pub qty_lots: u64,
    /// Limit price in ticks.
    pub limit_price_ticks: risk_u128_t,
    /// Mark price in ticks.
    pub mark_price_ticks: risk_u128_t,
    /// Underlying index price in ticks.
    pub index_price_ticks: risk_u128_t,
}

/// State whose liquidation price is asked for: one bucket and one of its positions.
///
/// Every position is valued at its own mark. `collateral_quanta` is the equity at those marks, so
/// it includes the unrealized result, and `basis_quanta` is zero in every position. Every pointer
/// is valid only during the call.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct risk_liquidation_query_t {
    /// `sizeof(risk_liquidation_query_t)`, set by the library.
    pub struct_size: u32,
    /// What backs the positions: `RISK_MARGIN_BUCKET_*`.
    pub bucket_kind: risk_margin_bucket_t,
    /// Pool or isolated instrument, by `bucket_kind`.
    pub bucket_id: u64,
    /// Target account.
    pub account_id: u64,
    /// Pool of the bucket.
    pub pool_id: u64,
    /// Settlement asset of the pool.
    pub asset_id: u64,
    /// Cash quantum of the pool.
    pub cash_quantum: risk_u128_t,
    /// Equity of the bucket in this state. `order_cost_quanta` and, for an isolated position,
    /// the margin of the opened lots are already applied.
    pub collateral_quanta: risk_i128_t,
    /// Losses against the mark and fees of the fills that this state assumes, already deducted.
    pub order_cost_quanta: risk_i128_t,
    /// Fee treatment of the gate (`RISK_FEE_TREATMENT_*`).
    pub fee_treatment: risk_fee_treatment_t,
    /// Explicit zero padding.
    pub _pad: u32,
    /// Positions of the bucket after the fills that this state assumes.
    pub positions: *const risk_position_entry_t,
    /// Number of elements in `positions`.
    pub positions_len: usize,
    /// Index in `positions` of the position whose price is asked for. Only its price moves.
    pub target: usize,
    /// Orders and holds of the bucket, for reference (`NULL` iff `resting_orders_len == 0`). The
    /// fills that matter are already in `positions` and `collateral_quanta`.
    pub resting_orders: *const risk_resting_order_t,
    /// Number of elements in `resting_orders`.
    pub resting_orders_len: usize,
    /// Chosen leverages, sorted by instrument (`NULL` iff `leverages_len == 0`).
    pub leverages: *const risk_account_leverage_t,
    /// Number of elements in `leverages`.
    pub leverages_len: usize,
}

/// Computes the liquidation price of `query->positions[query->target]`.
///
/// It returns `RISK_LIQUIDATION_*` and writes `out_price_ticks` only for
/// `RISK_LIQUIDATION_AT_PRICE`, rounded toward the mark. The maintenance margin has to add one
/// amount per position that depends on its size and whose rate does not go down with size; a
/// margin with offsets has to answer for their worst case.
///
/// It must not call any function on the gate that is evaluating, nor unwind or jump out.
pub type risk_liquidation_price_fn = Option<
    unsafe extern "C" fn(
        user_data: *mut c_void,
        query: *const risk_liquidation_query_t,
        out_price_ticks: *mut risk_u128_t,
    ) -> risk_liquidation_answer_t,
>;

/// Buffers to pass a query to C. Each thread keeps its own, so a warm thread does not allocate.
#[derive(Default)]
struct QueryBuffers {
    positions: Vec<risk_position_entry_t>,
    resting: Vec<risk_resting_order_t>,
    leverages: Vec<risk_account_leverage_t>,
}

thread_local! {
    static BUFFERS: RefCell<QueryBuffers> = RefCell::default();
}

/// Callback of a snapshot.
pub(crate) struct CallbackPrices {
    callback: unsafe extern "C" fn(
        *mut c_void,
        *const risk_liquidation_query_t,
        *mut risk_u128_t,
    ) -> risk_liquidation_answer_t,
    user_data: *mut c_void,
}

impl CallbackPrices {
    /// # Safety
    /// `callback` must be safe to call with `user_data` while the value is in use.
    pub(crate) unsafe fn new(
        callback: risk_liquidation_price_fn,
        user_data: *mut c_void,
    ) -> Option<Self> {
        callback.map(|callback| Self {
            callback,
            user_data,
        })
    }
}

const fn slice_ptr<T>(items: &[T]) -> *const T {
    if items.is_empty() {
        core::ptr::null()
    } else {
        items.as_ptr()
    }
}

const fn encode_kind(kind: InstrumentKind) -> risk_instrument_kind_t {
    match kind {
        InstrumentKind::Spot => RISK_INSTRUMENT_SPOT,
        InstrumentKind::LinearFutureOrPerp => RISK_INSTRUMENT_LINEAR_FUTURE_OR_PERP,
        InstrumentKind::Option => RISK_INSTRUMENT_OPTION,
    }
}

fn encode_order(o: &RestingOrderExposure) -> risk_resting_order_t {
    risk_resting_order_t {
        instrument_id: o.instrument_id.0,
        kind: encode_kind(o.kind),
        side: match o.side {
            Side::Buy => RISK_SIDE_BUY,
            Side::Sell => RISK_SIDE_SELL,
        },
        qty_lots: o.qty_lots,
        limit_price_ticks: risk_u128_t::from_u128(o.limit_price_ticks),
        mark_price_ticks: risk_u128_t::from_u128(o.mark_price_ticks),
        index_price_ticks: risk_u128_t::from_u128(o.index_price_ticks),
    }
}

impl LiquidationPriceSource for CallbackPrices {
    fn liquidation_price(&self, q: &LiquidationQuery<'_>) -> Result<LiquidationPrice, RiskError> {
        // Taken, not borrowed: the callback may evaluate another gate in this thread.
        let mut buffers = BUFFERS.take();
        buffers.positions.clear();
        buffers
            .positions
            .extend(q.positions.iter().map(|p| risk_position_entry_t {
                instrument_id: p.instrument_id.0,
                kind: encode_kind(p.kind),
                _pad: 0,
                position_lots: p.position_lots,
                basis_quanta: risk_i128_t::from_i128(p.basis_quanta),
                mark_price_ticks: risk_u128_t::from_u128(p.mark_price_ticks),
                index_price_ticks: risk_u128_t::from_u128(p.index_price_ticks),
                lot_size: risk_u128_t::from_u128(p.lot_size),
                contract_num: risk_u128_t::from_u128(p.contract_num),
                contract_den: risk_u128_t::from_u128(p.contract_den),
                tick_size: risk_u128_t::from_u128(p.tick_size),
            }));
        buffers.resting.clear();
        buffers
            .resting
            .extend(q.resting_orders.iter().map(encode_order));
        buffers.leverages.clear();
        buffers
            .leverages
            .extend(q.leverages.iter().map(|l| risk_account_leverage_t {
                account_id: q.account.0,
                instrument_id: l.instrument_id.0,
                leverage: risk_leverage_t {
                    num: l.leverage.num(),
                    den: l.leverage.den(),
                },
            }));
        let (bucket_kind, bucket_id) = encode_bucket(q.bucket);
        let query = risk_liquidation_query_t {
            struct_size: size_of::<risk_liquidation_query_t>() as u32,
            bucket_kind,
            bucket_id,
            account_id: q.account.0,
            pool_id: q.pool.id.0,
            asset_id: q.pool.asset.0,
            cash_quantum: risk_u128_t::from_u128(q.pool.cash_quantum),
            collateral_quanta: risk_i128_t::from_i128(q.collateral_quanta),
            order_cost_quanta: risk_i128_t::from_i128(q.order_cost_quanta),
            fee_treatment: match q.fee_treatment {
                FeeTreatment::RestingFeesIncluded => RISK_FEE_TREATMENT_RESTING_FEES_INCLUDED,
                FeeTreatment::Adr0014 => RISK_FEE_TREATMENT_ADR0014,
            },
            _pad: 0,
            positions: slice_ptr(&buffers.positions),
            positions_len: buffers.positions.len(),
            target: q.target,
            resting_orders: slice_ptr(&buffers.resting),
            resting_orders_len: buffers.resting.len(),
            leverages: slice_ptr(&buffers.leverages),
            leverages_len: buffers.leverages.len(),
        };
        let mut price = risk_u128_t::default();
        // SAFETY: `new` requires a callback that is safe to call with `user_data`. `query`, its
        // slices and `price` outlive the call.
        let answer = unsafe { (self.callback)(self.user_data, &raw const query, &raw mut price) };
        BUFFERS.set(buffers);
        match answer {
            RISK_LIQUIDATION_UNKNOWN => Ok(LiquidationPrice::Unknown),
            RISK_LIQUIDATION_AT_PRICE => Ok(LiquidationPrice::At(price.to_u128())),
            RISK_LIQUIDATION_NOT_LIQUIDATABLE => Ok(LiquidationPrice::NotLiquidatable),
            _ => Err(RiskError::InvalidInput(
                "the host failed to compute a liquidation price",
            )),
        }
    }
}
