//! Integration checks for `CommitOutcome` and `AdmissionGate::commit_with_outcome`
//! facade/prelude re-exports.

use risk_rs::CommitOutcome as FacadeCommitOutcome;
use risk_rs::prelude::*;

#[test]
fn commit_outcome_prelude_and_facade_reexports() {
    let outcomes = [
        CommitOutcome::Committed,
        CommitOutcome::RolledBackStale,
        CommitOutcome::RolledBackResizeTargetMissing,
        CommitOutcome::RolledBackDuplicateOrderId,
    ];
    assert_eq!(outcomes[0], FacadeCommitOutcome::Committed);
    assert_ne!(outcomes[0], outcomes[1]);
    assert_ne!(outcomes[1], outcomes[2]);
    assert_ne!(outcomes[2], outcomes[3]);

    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let (mut gate_a, _) =
        AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
    let (mut gate_b, _) = AdmissionGate::new(AdmissionGateConfig::default(), tiers).unwrap();

    struct EmptyHost;
    impl AccountExposureView for EmptyHost {
        fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
            Ok(10_000)
        }
        fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
            Ok(10_000)
        }
        fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
            Ok(0)
        }
        fn position_lots(&self, _: AccountId, _: InstrumentId) -> Result<i64, RiskError> {
            Ok(0)
        }
        fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
            Ok(0)
        }
        fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> {
            Ok(&[])
        }
    }
    impl ScopeExposureView for EmptyHost {
        fn scope_position_lots(&self, _: ScopeKey, _: InstrumentId) -> Result<i64, RiskError> {
            Ok(0)
        }
        fn scope_gross_notional(&self, _: ScopeKey) -> Result<i128, RiskError> {
            Ok(0)
        }
        fn scope_net_notional(&self, _: ScopeKey) -> Result<i128, RiskError> {
            Ok(0)
        }
        fn scope_equity_quanta(&self, _: ScopeKey) -> Result<Option<i128>, RiskError> {
            Ok(Some(1_000_000))
        }
    }

    let c = RiskContext {
        venue: VenueId(1),
        account: AccountId(1),
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument: InstrumentId(1),
    };
    let order = NewOrderInput {
        instrument_id: InstrumentId(1),
        kind: InstrumentKind::LinearFutureOrPerp,
        side: Side::Buy,
        qty_lots: 10,
        limit_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks: 100,
        index_price_ticks: 100,
        tick_size: 1,
        is_cancel: false,
        reduce_only: false,
        trigger: false,
    };
    let hold = gate_a
        .reserve(
            &c,
            &order,
            &EmptyHost,
            &EmptyHost,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    let returned = gate_b.commit_with_outcome(hold, OrderId(1)).unwrap_err();
    assert_eq!(
        gate_a.commit_with_outcome(returned, OrderId(1)).unwrap(),
        CommitOutcome::Committed
    );
    assert_eq!(
        gate_a.order_booking_stats(OrderId(1)).map(|s| s.0),
        Some(10)
    );
}
