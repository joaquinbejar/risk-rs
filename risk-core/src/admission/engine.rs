//! Abstract transactional admission engine trait.

use super::tokens::{AdmissionHold, PrivilegedCap};
use crate::traits::{AccountExposureView, FeeModel, MarginOracle, ScopeExposureView};
use crate::types::{
    AccountId, NewOrderInput, OrderId, OrderShape, PrivilegedOrigin, ReferenceQuote, RejectReason,
    RiskContext, RiskError, ScopeKey, TimestampNs,
};

/// Abstract transactional admission trait matching ADR 0003 §1 / Architecture §4.
pub trait AdmissionEngine {
    /// Reserves collateral/limits for a candidate new order, returning a move-only [`AdmissionHold`].
    #[allow(clippy::too_many_arguments)]
    fn reserve(
        &mut self,
        ctx: &RiskContext,
        order: &NewOrderInput,
        account_exposure: &dyn AccountExposureView,
        scope_exposure: &dyn ScopeExposureView,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
        quote: Option<&ReferenceQuote>,
        now: TimestampNs,
    ) -> Result<AdmissionHold, RejectReason>;

    /// Reserves collateral/limits for a candidate new order, skipping the host
    /// `open_positions` sweep when `positions_version` matches the last synced version.
    ///
    /// Default implementation forwards to [`AdmissionEngine::reserve`].
    #[allow(clippy::too_many_arguments)]
    fn reserve_with_positions_version(
        &mut self,
        ctx: &RiskContext,
        order: &NewOrderInput,
        account_exposure: &dyn AccountExposureView,
        scope_exposure: &dyn ScopeExposureView,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
        quote: Option<&ReferenceQuote>,
        now: TimestampNs,
        _positions_version: u64,
    ) -> Result<AdmissionHold, RejectReason> {
        self.reserve(
            ctx,
            order,
            account_exposure,
            scope_exposure,
            fee_model,
            oracle,
            quote,
            now,
        )
    }

    /// Evaluates an in-flight replace from host-supplied `old` shape to `new_shape`.
    #[allow(clippy::too_many_arguments)]
    fn resize(
        &mut self,
        ctx: &RiskContext,
        order_id: OrderId,
        old: &OrderShape,
        new_shape: &OrderShape,
        account_exposure: &dyn AccountExposureView,
        scope_exposure: &dyn ScopeExposureView,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
        quote: Option<&ReferenceQuote>,
        now: TimestampNs,
    ) -> Result<AdmissionHold, RejectReason>;

    /// Evaluates an in-flight replace from host-supplied `old` shape to `new_shape`,
    /// skipping the host `open_positions` sweep when `positions_version` matches the
    /// last synced version.
    ///
    /// Default implementation forwards to [`AdmissionEngine::resize`].
    #[allow(clippy::too_many_arguments)]
    fn resize_with_positions_version(
        &mut self,
        ctx: &RiskContext,
        order_id: OrderId,
        old: &OrderShape,
        new_shape: &OrderShape,
        account_exposure: &dyn AccountExposureView,
        scope_exposure: &dyn ScopeExposureView,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
        quote: Option<&ReferenceQuote>,
        now: TimestampNs,
        _positions_version: u64,
    ) -> Result<AdmissionHold, RejectReason> {
        self.resize(
            ctx,
            order_id,
            old,
            new_shape,
            account_exposure,
            scope_exposure,
            fee_model,
            oracle,
            quote,
            now,
        )
    }

    /// Commits a settled [`AdmissionHold`] into resting state under `order_id`.
    fn commit(&mut self, hold: AdmissionHold, order_id: OrderId);

    /// Rolls back an unsettled [`AdmissionHold`] with zero mutation to committed state.
    fn rollback(&mut self, hold: AdmissionHold);

    /// Records a partial or full fill against resting `order_id` and updates remaining reserves.
    fn on_fill(
        &mut self,
        order_id: OrderId,
        filled_lots: u64,
        fill_cash_quanta: i128,
        fee_quanta: i128,
    );

    /// Like [`AdmissionEngine::on_fill`], with the time of the fill.
    ///
    /// An open interest limit keeps the capacity of a fill until the host supplies later data, so
    /// it needs this time. Default implementation forwards to [`AdmissionEngine::on_fill`].
    fn on_fill_at(
        &mut self,
        order_id: OrderId,
        filled_lots: u64,
        fill_cash_quanta: i128,
        fee_quanta: i128,
        _fill_time: TimestampNs,
    ) {
        self.on_fill(order_id, filled_lots, fill_cash_quanta, fee_quanta);
    }

    /// Releases a terminal order (`Filled`, `Cancelled`, or `Expired`) and zeroes its reserve (**I3**).
    fn release(&mut self, order_id: OrderId);

    /// Returns `true` if `order` closes its account's whole position on its instrument.
    fn closes_position(
        &self,
        account: AccountId,
        order: &NewOrderInput,
        account_exposure: &dyn AccountExposureView,
    ) -> Result<bool, RiskError>;

    /// Reconciles admission-owned open-order counts against the host's resting table (**I11**).
    fn reconcile_scope_orders(&self, host_counts: &[(ScopeKey, u32)]) -> Result<(), RiskError>;

    /// Privileged host bypass (liquidation closeout / ADL / intervention) gated by `&PrivilegedCap`.
    #[allow(clippy::too_many_arguments)]
    fn evaluate_privileged(
        &mut self,
        cap: &PrivilegedCap,
        origin: PrivilegedOrigin,
        ctx: &RiskContext,
        order: &NewOrderInput,
        account_exposure: &dyn AccountExposureView,
        fee_model: &dyn FeeModel,
    ) -> Result<AdmissionHold, RejectReason>;
}
