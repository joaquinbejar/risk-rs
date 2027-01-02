//! Per-market reduce-only causes and rule expiry on [`HierarchicalGate`].

use super::HierarchicalGate;
use super::hierarchical::next_global_epoch;
use crate::limits::{MarketState, ReduceOnlyCause, ReduceOnlyCauses};
use crate::types::{InstrumentId, RiskError, TimestampNs};

impl HierarchicalGate {
    /// Pre-sizes the table of markets that have causes or an expiry, so that later changes do
    /// not allocate.
    pub fn reserve_market_states(&mut self, additional: usize) {
        self.market_states.reserve(additional);
    }

    /// Returns the stored reduce-only state of `instrument`.
    #[must_use]
    pub fn market_state(&self, instrument: InstrumentId) -> MarketState {
        if self.market_states.len() == 0 {
            return MarketState::default();
        }
        self.market_states
            .get(instrument.0)
            .copied()
            .unwrap_or_default()
    }

    /// Returns every cause active on `instrument` at `now`, including expired rules.
    ///
    /// The kill switch is not a cause and is not part of the result.
    #[must_use]
    pub fn reduce_only_causes(
        &self,
        instrument: InstrumentId,
        now: TimestampNs,
    ) -> ReduceOnlyCauses {
        self.market_state(instrument).active_causes(now)
    }

    /// Activates `cause` on `instrument`. Other causes and the kill switch are not touched.
    ///
    /// Returns `true` when the cause was not active before.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] for [`ReduceOnlyCause::RulesExpired`], which only
    /// follows from [`HierarchicalGate::set_market_rules_expiry`].
    pub fn set_reduce_only_cause(
        &mut self,
        instrument: InstrumentId,
        cause: ReduceOnlyCause,
    ) -> Result<bool, RiskError> {
        Self::check_host_cause(cause)?;
        let mut state = self.market_state(instrument);
        state.causes = state.causes.with(cause);
        Ok(self.store_market_state(instrument, state))
    }

    /// Clears `cause` on `instrument`. The market stays in reduce-only while another cause is
    /// active.
    ///
    /// Returns `true` when the cause was active before.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] for [`ReduceOnlyCause::RulesExpired`], which only
    /// follows from [`HierarchicalGate::set_market_rules_expiry`].
    pub fn clear_reduce_only_cause(
        &mut self,
        instrument: InstrumentId,
        cause: ReduceOnlyCause,
    ) -> Result<bool, RiskError> {
        Self::check_host_cause(cause)?;
        let mut state = self.market_state(instrument);
        state.causes = state.causes.without(cause);
        Ok(self.store_market_state(instrument, state))
    }

    /// Sets when the rules of `instrument` expire, or removes the expiry with `None`.
    ///
    /// From `expires_at` on (`now >= expires_at`) the market is in reduce-only, without any other
    /// call from the host. Returns `true` when the stored expiry changed.
    pub fn set_market_rules_expiry(
        &mut self,
        instrument: InstrumentId,
        expires_at: Option<TimestampNs>,
    ) -> bool {
        let mut state = self.market_state(instrument);
        state.causes = state.causes.without(ReduceOnlyCause::RulesExpired);
        state.rules_expire_at = expires_at;
        self.store_market_state(instrument, state)
    }

    fn check_host_cause(cause: ReduceOnlyCause) -> Result<(), RiskError> {
        if cause == ReduceOnlyCause::RulesExpired {
            return Err(RiskError::InvalidInput(
                "RulesExpired is derived from the market rules expiry",
            ));
        }
        Ok(())
    }

    fn store_market_state(&mut self, instrument: InstrumentId, state: MarketState) -> bool {
        if state == self.market_state(instrument) {
            return false;
        }
        if state.is_clear() {
            self.market_states.remove(instrument.0);
        } else {
            self.market_states.insert(instrument.0, state);
        }
        self.config_epoch = next_global_epoch();
        true
    }
}
