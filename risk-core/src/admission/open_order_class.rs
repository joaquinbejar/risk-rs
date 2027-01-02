//! Open order limit check for replacements that change between ordinary and protective.

use super::pending_ledger::PendingScopeLedger;
use crate::limits::{CompiledScopeRule, ScopeOrderLedger};
use crate::types::RejectReason;

/// Checks a live order that changes class against every scope, as if it were sent again.
///
/// The order already holds one slot in each scope, so that slot is left out of the count.
pub(super) fn check_reclassified_order(
    rule: &CompiledScopeRule,
    scope_orders: &ScopeOrderLedger,
    pending_scope_ledger: &PendingScopeLedger,
    is_protective: bool,
) -> Result<(), RejectReason> {
    for &(scope_key, ref thr, _) in rule.aggregates.as_slice() {
        if let Some(limit) = thr.open_order_limit {
            let others = scope_orders
                .open_orders(scope_key)
                .saturating_add(pending_scope_ledger.scope_totals(scope_key).0)
                .saturating_sub(1);
            limit.check(others, is_protective)?;
        }
    }
    Ok(())
}
