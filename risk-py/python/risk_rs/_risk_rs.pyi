"""Type stubs for `risk_rs._risk_rs`."""

from decimal import Decimal
from enum import IntEnum
from types import TracebackType
from typing import (
    Any,
    Callable,
    ClassVar,
    Literal,
    Mapping,
    NoReturn,
    Optional,
    Protocol,
    Sequence,
    Union,
)

__version__: str
HAS_MARGIN_ORACLE: bool
RISK_MONITOR_MAX_ACTIONS: int

# ---------------------------------------------------------------------------
# Exceptions
# ---------------------------------------------------------------------------

class RiskRsError(Exception): ...
class InvalidConfigError(RiskRsError): ...
class InvalidInputError(RiskRsError): ...
class ArithmeticOverflowError(RiskRsError): ...
class HostViewError(RiskRsError): ...
class FeeModelError(RiskRsError): ...
class MarginOracleError(RiskRsError): ...
class OrderNotFoundError(RiskRsError): ...
class ReconciliationError(RiskRsError): ...
class HoldError(RiskRsError): ...
class HoldTableFullError(RiskRsError): ...
class PrivilegedCapError(RiskRsError): ...
class AnalyticsError(RiskRsError): ...
class NotPositiveDefiniteError(AnalyticsError): ...
class NonMonotoneExpansionError(AnalyticsError): ...
class ConvergenceFailedError(AnalyticsError): ...
class NonFiniteResultError(AnalyticsError): ...

# ---------------------------------------------------------------------------
# Enums
# ---------------------------------------------------------------------------

class Side(IntEnum):
    Buy = 0
    Sell = 1

class InstrumentKind(IntEnum):
    Spot = 0
    LinearFutureOrPerp = 1
    Option = 2

class KillSwitchMode(IntEnum):
    Active = 0
    ReduceOnly = 1
    Halted = 2
    def stricter(self, other: KillSwitchMode) -> KillSwitchMode: ...

class PrivilegedOrigin(IntEnum):
    LiquidationCloseout = 0
    AdlForcedMatch = 1
    AdminIntervention = 2

class FillSubsetSemantics(IntEnum):
    WorstCaseFillSubset = 0
    AllOrdersFilled = 1

class FeeTreatment(IntEnum):
    RestingFeesIncluded = 0
    Adr0014 = 1

class SellFeeBound(IntEnum):
    NonIncreasing = 0
    BoundedByNotionalDelta = 1
    RequiresCertifiedIntervalBound = 2

class KillSwitchActionFilter(IntEnum):
    RiskIncreasingOnly = 0
    All = 1

class StrictCashDefaultPolicy(IntEnum):
    AllowPrivilegedOnly = 0
    AllowInReduceOnly = 1
    DenyAlways = 2

class OptionBuybackPolicy:
    CollateralDelta: ClassVar[OptionBuybackPolicy]
    PerInstrumentExemption: ClassVar[OptionBuybackPolicy]
    @staticmethod
    def collateral_delta() -> OptionBuybackPolicy: ...
    @staticmethod
    def strict_cash(
        policy: StrictCashDefaultPolicy = StrictCashDefaultPolicy.AllowPrivilegedOnly,
    ) -> OptionBuybackPolicy: ...
    @staticmethod
    def per_instrument_exemption() -> OptionBuybackPolicy: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class RejectReason(IntEnum):
    ZeroQuantity = 1
    KillSwitchHalted = 2
    ReduceOnlyRequired = 3
    OrderQtyExceeded = 4
    PositionLimitExceeded = 5
    MaxOpenOrdersExceeded = 6
    ArithmeticOverflow = 7
    OrderNotionalExceeded = 8
    GrossNotionalExceeded = 9
    NetNotionalExceeded = 10
    LeverageExceeded = 11
    RateLimitExceeded = 12
    OtrLimitExceeded = 13
    PriceBandExceeded = 14
    CircuitBreakerTripped = 15
    StaleMarketData = 16
    LookAheadMarketData = 17
    ShortLocateInsufficient = 18
    InsufficientCollateral = 19
    InsufficientCash = 20
    GreeksLimitExceeded = 21
    ConcentrationLimitExceeded = 22
    StressBudgetExceeded = 23
    FeeUncertified = 24
    InvalidState = 25
    InstrumentRestricted = 26
    LeverageAboveMaximum = 27
    InstrumentPoolUnassigned = 29
    PoolValuationMissing = 30
    CollateralPoolMismatch = 31
    ActionQuotaExceeded = 35
    OpenOrderLimitExceeded = 36
    ProtectiveOrderLimitExceeded = 37
    OraclePriceMissing = 38
    MarkPriceMissing = 39
    LookAheadOraclePrice = 40
    LookAheadMarkPrice = 41
    StaleOraclePrice = 42
    StaleMarkPrice = 43
    MarkOracleBandExceeded = 44
    OracleBandExceeded = 45
    MarkBandExceeded = 46
    ReduceOnlySessionClosed = 48
    ReduceOnlyVenueNotice = 49
    ReduceOnlyRulesExpired = 50
    ReduceOnlyHostDefined = 51
    OpenInterestCapExceeded = 54
    OpenInterestDataUnavailable = 55
    OpenInterestDataFromFuture = 56
    MarginModeInUse = 57
    MarginModeUnsupported = 58
    IsolatedWithdrawalNotAllowed = 59
    IsolatedMarginInsufficient = 60
    LiquidationTooClose = 61
    LiquidationPriceUnknown = 62
    BeyondLiquidationPrice = 63
    FundingRateExceeded = 64
    FundingPaidExceeded = 65
    StaleFundingRate = 66
    LookAheadFundingRate = 67

class ReduceOnlyCause(IntEnum):
    SessionClosed = 1
    VenueNotice = 2
    RulesExpired = 4
    HostDefined = 8

class MarginMode(IntEnum):
    Cross = 0
    Isolated = 1
    IsolatedNoWithdrawal = 2

class CommitOutcome(IntEnum):
    Committed = 0
    RolledBackStale = 1
    RolledBackResizeTargetMissing = 2
    RolledBackDuplicateOrderId = 3

class RiskVerdict:
    approved: bool
    reason: Optional[RejectReason]
    def __init__(
        self, approved: bool, reason: Optional[RejectReason] = None
    ) -> None: ...
    @staticmethod
    def approved_verdict() -> RiskVerdict: ...
    @staticmethod
    def rejected(reason: RejectReason) -> RiskVerdict: ...
    def is_approved(self) -> bool: ...
    def __bool__(self) -> NoReturn: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

# ---------------------------------------------------------------------------
# Core structs & gates
# ---------------------------------------------------------------------------

class ScopeKey:
    GLOBAL: ClassVar[ScopeKey]
    kind: str
    id: Optional[int]
    @staticmethod
    def global_scope() -> ScopeKey: ...
    @staticmethod
    def venue(id: int) -> ScopeKey: ...
    @staticmethod
    def account(id: int) -> ScopeKey: ...
    @staticmethod
    def strategy(id: int) -> ScopeKey: ...
    @staticmethod
    def underlying(id: int) -> ScopeKey: ...
    @staticmethod
    def instrument(id: int) -> ScopeKey: ...
    def __eq__(self, other: object) -> bool: ...
    def __lt__(self, other: ScopeKey) -> bool: ...
    def __le__(self, other: ScopeKey) -> bool: ...
    def __gt__(self, other: ScopeKey) -> bool: ...
    def __ge__(self, other: ScopeKey) -> bool: ...
    def __hash__(self) -> int: ...

class RiskContext:
    venue: int
    account: int
    strategy: int
    underlying: int
    instrument: int
    def __init__(
        self, venue: int, account: int, strategy: int, underlying: int, instrument: int
    ) -> None: ...
    def scope_chain(self) -> list[ScopeKey]: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class OrderLimits:
    max_order_qty: Optional[int]
    max_position_abs: Optional[int]
    max_open_orders: Optional[int]
    def __init__(
        self,
        max_order_qty: Optional[int] = None,
        max_position_abs: Optional[int] = None,
        max_open_orders: Optional[int] = None,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class OrderCheckInput:
    instrument_id: int
    side: Side
    qty: int
    current_position: int
    open_orders: int
    resting_reducing: int
    def __init__(
        self,
        instrument_id: int,
        side: Side,
        qty: int,
        current_position: int = 0,
        open_orders: int = 0,
        resting_reducing: int = 0,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class OrderShape:
    side: Side
    qty_lots: int
    limit_price_ticks: int
    reduce_only: bool
    trigger: bool
    def __init__(
        self,
        side: Side,
        qty_lots: int,
        limit_price_ticks: int,
        reduce_only: bool = False,
        trigger: bool = False,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class NewOrderInput:
    instrument_id: int
    kind: InstrumentKind
    side: Side
    qty_lots: int
    limit_price_ticks: int
    lot_size: int
    contract_num: int
    contract_den: int
    mark_price_ticks: int
    index_price_ticks: int
    tick_size: int
    is_cancel: bool
    reduce_only: bool
    trigger: bool
    is_protective: bool
    def __init__(
        self,
        instrument_id: int,
        kind: InstrumentKind,
        side: Side,
        qty_lots: int,
        limit_price_ticks: int,
        lot_size: int = 1,
        contract_num: int = 1,
        contract_den: int = 1,
        mark_price_ticks: int = 0,
        index_price_ticks: int = 0,
        tick_size: int = 1,
        is_cancel: bool = False,
        reduce_only: bool = False,
        trigger: bool = False,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class PositionEntry:
    instrument_id: int
    kind: InstrumentKind
    position_lots: int
    basis_quanta: int
    mark_price_ticks: int
    index_price_ticks: int
    lot_size: int
    contract_num: int
    contract_den: int
    tick_size: int
    def __init__(
        self,
        instrument_id: int,
        kind: InstrumentKind,
        position_lots: int,
        basis_quanta: int,
        mark_price_ticks: int,
        index_price_ticks: int = 0,
        lot_size: int = 1,
        contract_num: int = 1,
        contract_den: int = 1,
        tick_size: int = 1,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class TimedPrice:
    price_ticks: int
    timestamp: int
    def __init__(self, price_ticks: int, timestamp: int) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class ReferenceQuote:
    index_ticks: int
    timestamp: int
    mark_ticks: Optional[int]
    best_bid_ticks: Optional[int]
    best_ask_ticks: Optional[int]
    oracle_price: Optional[TimedPrice]
    mark_price: Optional[TimedPrice]
    def __init__(
        self,
        index_ticks: int,
        timestamp: int,
        mark_ticks: Optional[int] = None,
        best_bid_ticks: Optional[int] = None,
        best_ask_ticks: Optional[int] = None,
        oracle_price: Optional[TimedPrice] = None,
        mark_price: Optional[TimedPrice] = None,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class OtrConfig:
    free_allowance: int
    max_ratio: int
    exempt_reduce_only: bool
    def __init__(
        self,
        free_allowance: int = 0,
        max_ratio: int = 1,
        exempt_reduce_only: bool = False,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class OpenOrderSchedule:
    base: int
    volume_step: int
    cap: int
    def __init__(self, base: int, volume_step: int, cap: int) -> None: ...
    def limit_at(self, traded_volume: int) -> int: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class OpenOrderLimit:
    limit: int
    protective_threshold: Optional[int]
    reserved_slots: int
    def __init__(
        self,
        limit: int,
        protective_threshold: Optional[int] = None,
        reserved_slots: int = 0,
    ) -> None: ...
    def ordinary_limit(self) -> int: ...
    def protective_limit(self) -> int: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class ScopeAggregateThresholds:
    max_open_orders: Optional[int]
    max_position_abs: Optional[int]
    max_gross_notional: Optional[int]
    max_net_notional: Optional[int]
    max_leverage_bps: Optional[int]
    open_order_limit: Optional[OpenOrderLimit]
    def __init__(
        self,
        max_open_orders: Optional[int] = None,
        max_position_abs: Optional[int] = None,
        max_gross_notional: Optional[int] = None,
        max_net_notional: Optional[int] = None,
        max_leverage_bps: Optional[int] = None,
        open_order_limit: Optional[OpenOrderLimit] = None,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class PriceBand:
    adverse_bps: Optional[int]
    passive_bps: Optional[int]
    def __init__(
        self,
        adverse_bps: Optional[int] = None,
        passive_bps: Optional[int] = None,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class ReferencePriceLimits:
    oracle_band: PriceBand
    mark_band: PriceBand
    mark_oracle_band_bps: Optional[int]
    max_oracle_age_ns: Optional[int]
    max_mark_age_ns: Optional[int]
    def __init__(
        self,
        oracle_band: Optional[PriceBand] = None,
        mark_band: Optional[PriceBand] = None,
        mark_oracle_band_bps: Optional[int] = None,
        max_oracle_age_ns: Optional[int] = None,
        max_mark_age_ns: Optional[int] = None,
    ) -> None: ...
    def is_active(self) -> bool: ...
    def validate(self) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class ScopeLimits:
    """Limits of one scope.

    ``min_liquidation_distance_bps`` is the minimum distance from the mark to the liquidation
    price. Only ``AdmissionGate`` can check it, with the ``liquidation_price`` of the account
    exposure; without one, orders that add risk are rejected.
    """

    def __init__(
        self,
        kill_switch: KillSwitchMode = KillSwitchMode.Active,
        max_order_qty: Optional[int] = None,
        max_order_notional: Optional[int] = None,
        price_band_bps: Optional[int] = None,
        max_md_age_ns: Optional[int] = None,
        aggregates: Optional[ScopeAggregateThresholds] = None,
        otr: Optional[OtrConfig] = None,
        restricted: bool = False,
        reference_prices: Optional[ReferencePriceLimits] = None,
        min_liquidation_distance_bps: Optional[int] = None,
    ) -> None: ...
    def validate(self) -> None: ...
    def has_aggregates(self) -> bool: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class CompiledScopeRule:
    epoch: int
    def __eq__(self, other: object) -> bool: ...

class CollateralPool:
    """Independent margin bucket of every account. Pool ``0`` is the default pool."""

    pool_id: int
    asset_id: int
    cash_quantum: int
    def __init__(self, pool_id: int, asset_id: int = 0, cash_quantum: int = 1) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class MarginBucket:
    """What backs a position: the cross margin of a pool or its own isolated collateral."""

    is_isolated: bool
    id: int
    @staticmethod
    def pool(pool_id: int) -> MarginBucket: ...
    @staticmethod
    def isolated(instrument_id: int) -> MarginBucket: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class IsolatedMargin:
    """Balance of an isolated position, with its unrealized profit and loss, and the position."""

    collateral_quanta: int
    position: Optional[PositionEntry]
    def __init__(
        self, collateral_quanta: int = 0, position: Optional[PositionEntry] = None
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class LiquidationPrice:
    """Answer about the liquidation price of a position."""

    price_ticks: Optional[int]
    is_not_liquidatable: bool
    is_unknown: bool
    @staticmethod
    def at(price_ticks: int) -> LiquidationPrice:
        """The position is liquidated at this price, rounded toward the mark."""
        ...
    @staticmethod
    def not_liquidatable() -> LiquidationPrice:
        """No price of the instrument liquidates the position."""
        ...
    @staticmethod
    def unknown() -> LiquidationPrice:
        """The host does not know the price now."""
        ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class LiquidationQuery:
    """State whose liquidation price is asked for: one bucket and one of its positions.

    ``collateral_quanta`` is the equity at the marks of ``positions``, after the fills that the
    state assumes and their cost, ``order_cost_quanta``. ``basis_quanta`` is zero in every
    position. Only the price of ``target_position`` moves.
    """

    account: int
    bucket: MarginBucket
    pool: CollateralPool
    collateral_quanta: int
    order_cost_quanta: int
    fee_treatment: FeeTreatment
    positions: list[PositionEntry]
    target: int
    target_position: PositionEntry
    resting_orders: list[RestingOrderExposure]
    leverages: list[tuple[int, Leverage]]

class BucketMargin:
    """Collateral and margin of one bucket, in cash quanta of its pool."""

    bucket: MarginBucket
    pool_id: int
    collateral_quanta: int
    reserved_quanta: int
    free_quanta: int
    margin: MarginResult
    def __eq__(self, other: object) -> bool: ...

class IsolatedFill:
    """A fill on an isolated instrument, with the host figures from just before it."""

    def __init__(
        self,
        instrument_id: int,
        side: Side,
        qty_lots: int,
        price_ticks: int,
        mark_price_ticks: int,
        position_lots: int = 0,
        margin_quanta: int = 0,
        realized_pnl_quanta: int = 0,
        fee_quanta: int = 0,
        lot_size: int = 1,
        contract_num: int = 1,
        contract_den: int = 1,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class IsolatedSettlement:
    """Transfers that a fill causes between an isolated position and its pool."""

    closed_lots: int
    opened_lots: int
    from_pool_quanta: int
    to_pool_quanta: int
    margin_quanta: int
    shortfall_quanta: int
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class AccountSnapshot:
    """Figures and positions of one collateral pool of the account, ``pool_id``.

    ``isolated`` maps every instrument in an isolated margin mode to its own figures, which the
    others must not include.

    ``liquidation_price`` answers for ``min_liquidation_distance_bps``. An exception in it goes to
    ``sys.unraisablehook`` and counts as an unknown price. A callback account exposure can have a
    method with the same name.
    """

    cash_quanta: int
    collateral_quanta: int
    pool_id: int
    def __init__(
        self,
        cash_quanta: int = 0,
        collateral_quanta: int = 0,
        positions: Optional[Sequence[PositionEntry]] = None,
        base_balances: Optional[Mapping[int, int]] = None,
        pool_id: int = 0,
        isolated: Optional[Mapping[int, IsolatedMargin]] = None,
        liquidation_price: Optional[Callable[[LiquidationQuery], LiquidationPrice]] = None,
    ) -> None: ...
    def set_base_balance(self, asset_id: int, amount: int) -> None: ...
    def set_positions(self, positions: Sequence[PositionEntry]) -> None: ...
    def set_isolated_margin(
        self, instrument_id: int, margin: Optional[IsolatedMargin]
    ) -> None: ...
    def set_liquidation_price(
        self, callable: Optional[Callable[[LiquidationQuery], LiquidationPrice]]
    ) -> None: ...

class ScopeExposureSnapshot:
    def __init__(
        self,
        positions: Optional[
            Union[
                Mapping[tuple[ScopeKey, int], int],
                Sequence[tuple[tuple[ScopeKey, int], int]],
            ]
        ] = None,
        gross_notionals: Optional[
            Union[Mapping[ScopeKey, int], Sequence[tuple[ScopeKey, int]]]
        ] = None,
        net_notionals: Optional[
            Union[Mapping[ScopeKey, int], Sequence[tuple[ScopeKey, int]]]
        ] = None,
        equities: Optional[
            Union[
                Mapping[ScopeKey, Optional[int]],
                Sequence[tuple[ScopeKey, Optional[int]]],
            ]
        ] = None,
    ) -> None: ...
    def set_position(self, scope: ScopeKey, instrument_id: int, lots: int) -> None: ...
    def set_gross_notional(self, scope: ScopeKey, gross_notional: int) -> None: ...
    def set_net_notional(self, scope: ScopeKey, net_notional: int) -> None: ...
    def set_equity(self, scope: ScopeKey, equity: Optional[int]) -> None: ...

class StaticPriceSource:
    def __init__(
        self, quotes: Optional[Mapping[int, ReferenceQuote]] = None
    ) -> None: ...
    def set_quote(self, instrument_id: int, quote: ReferenceQuote) -> None: ...
    def get_quote(self, instrument_id: int) -> Optional[ReferenceQuote]: ...

class ZeroFeeModel:
    def __init__(self) -> None: ...
    def max_fee_order(
        self,
        instrument_id: int,
        side: Side,
        price_ticks: int,
        qty_lots: int,
        index_ticks: int,
    ) -> int: ...
    def sell_fee_bound(self, instrument_id: int) -> SellFeeBound: ...

class ProportionalFeeModel:
    def __init__(
        self,
        max_rate_bps: int,
        flat_per_fill_quanta: int = 0,
        lot_size: int = 1,
        contract_num: int = 1,
        contract_den: int = 1,
        cash_quantum: int = 1,
        truncate_whole_order: bool = False,
    ) -> None: ...
    def max_fee_order(
        self,
        instrument_id: int,
        side: Side,
        price_ticks: int,
        qty_lots: int,
        index_ticks: int,
    ) -> int: ...
    def max_fee_per_lot_index_independent(
        self, instrument_id: int, side: Side, price_ticks: int
    ) -> int: ...
    def max_fee_per_lot_at_index(
        self, instrument_id: int, side: Side, price_ticks: int, index_ticks: int
    ) -> int: ...
    def sell_fee_bound(self, instrument_id: int) -> SellFeeBound: ...

class UnderlyingCappedFeeModel:
    def __init__(
        self,
        rate_bps: int,
        cap_bps: int,
        flat_per_fill_quanta: int = 0,
        lot_size: int = 1,
        contract_num: int = 1,
        contract_den: int = 1,
        cash_quantum: int = 1,
        truncate_whole_order: bool = False,
    ) -> None: ...
    def max_fee_order(
        self,
        instrument_id: int,
        side: Side,
        price_ticks: int,
        qty_lots: int,
        index_ticks: int,
    ) -> int: ...
    def max_fee_per_lot_index_independent(
        self, instrument_id: int, side: Side, price_ticks: int
    ) -> int: ...
    def max_fee_per_lot_at_index(
        self, instrument_id: int, side: Side, price_ticks: int, index_ticks: int
    ) -> int: ...
    def sell_fee_bound(self, instrument_id: int) -> SellFeeBound: ...

class RestingOrderExposure:
    instrument_id: int
    kind: InstrumentKind
    side: Side
    qty_lots: int
    limit_price_ticks: int
    mark_price_ticks: int
    index_price_ticks: int
    def __init__(
        self,
        instrument_id: int,
        kind: InstrumentKind,
        side: Side,
        qty_lots: int,
        limit_price_ticks: int,
        mark_price_ticks: int,
        index_price_ticks: int,
        lot_size: int = 1,
        contract_num: int = 1,
        contract_den: int = 1,
        tick_size: int = 1,
        frag_loss_quanta: int = 0,
        raw_loss_quanta: int = 0,
        res_excluded: bool = False,
        res_quanta: int = 0,
    ) -> None: ...

class MarginResult:
    initial_margin_positions_only: int
    maintenance_margin: int
    required_with_orders: int
    def __init__(
        self,
        initial_margin_positions_only: int,
        maintenance_margin: int,
        required_with_orders: int,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...

class PreTradeGate:
    global_mode: KillSwitchMode
    def __init__(self) -> None: ...
    def set_global_mode(self, mode: KillSwitchMode) -> None: ...
    def set_instrument_mode(self, instrument_id: int, mode: KillSwitchMode) -> None: ...
    def set_limits(self, instrument_id: int, limits: OrderLimits) -> None: ...
    def evaluate(self, input: OrderCheckInput) -> RiskVerdict: ...

class ScopeOrderLedger:
    def __init__(self) -> None: ...
    @staticmethod
    def with_capacity(sparse_scopes: int, inst_exposures: int) -> ScopeOrderLedger: ...
    def open_orders(self, scope: ScopeKey) -> int: ...
    def otr_stats(self, scope: ScopeKey) -> tuple[int, int]: ...
    def resting_lots(self, scope: ScopeKey, instrument_id: int) -> tuple[int, int]: ...
    def resting_notionals(
        self, scope: ScopeKey, instrument_id: int
    ) -> tuple[int, int]: ...
    def scope_resting_notionals(self, scope: ScopeKey) -> tuple[int, int]: ...
    def scope_resting_gross_notional(self, scope: ScopeKey) -> int: ...
    def scope_resting_net_notional(self, scope: ScopeKey) -> int: ...
    def record_commit(self, chain: Sequence[ScopeKey]) -> None: ...
    def record_commit_order(
        self,
        chain: Sequence[ScopeKey],
        instrument_id: int,
        side: Side,
        qty_lots: int,
        notional: int,
    ) -> None: ...
    def record_message(self, chain: Sequence[ScopeKey]) -> None: ...
    def record_fill(self, chain: Sequence[ScopeKey]) -> None: ...
    def record_fill_order(
        self,
        chain: Sequence[ScopeKey],
        instrument_id: int,
        side: Side,
        filled_lots: int,
        filled_notional: int,
    ) -> None: ...
    def record_release(self, chain: Sequence[ScopeKey]) -> None: ...
    def record_release_order(
        self,
        chain: Sequence[ScopeKey],
        instrument_id: int,
        side: Side,
        remaining_lots: int,
        remaining_notional: int,
    ) -> None: ...
    def reconcile_scope_orders(
        self, host_counts: Sequence[tuple[ScopeKey, int]]
    ) -> None: ...

class HierarchicalGate:
    def __init__(self) -> None: ...
    @staticmethod
    def with_sparse_capacities(
        venues: int,
        accounts: int,
        strategies: int,
        underlyings: int,
        instruments: int,
    ) -> HierarchicalGate: ...
    def config_epoch(self) -> int: ...
    def set_scope_limits(self, scope: ScopeKey, limits: ScopeLimits) -> None: ...
    def set_reduce_only_cause(
        self, instrument_id: int, cause: ReduceOnlyCause
    ) -> bool: ...
    def clear_reduce_only_cause(
        self, instrument_id: int, cause: ReduceOnlyCause
    ) -> bool: ...
    def set_market_rules_expiry(
        self, instrument_id: int, expires_at: Optional[int]
    ) -> bool: ...
    def reduce_only_causes(
        self, instrument_id: int, now: int
    ) -> list[ReduceOnlyCause]: ...
    def compile_rule(self, ctx: RiskContext) -> CompiledScopeRule: ...
    def evaluate(
        self,
        ctx: RiskContext,
        order: NewOrderInput,
        current_instrument_position: int,
        resting_reducing: int,
        scope_exposure: Any,
        scope_orders: ScopeOrderLedger,
        quote: Optional[ReferenceQuote] = None,
        now: int = 0,
    ) -> RiskVerdict: ...
    def evaluate_compiled(
        self,
        rule: CompiledScopeRule,
        ctx: RiskContext,
        order: NewOrderInput,
        current_instrument_position: int,
        resting_reducing: int,
        scope_exposure: Any,
        scope_orders: ScopeOrderLedger,
        quote: Optional[ReferenceQuote] = None,
        now: int = 0,
        replaces_existing: bool = False,
    ) -> RiskVerdict: ...

class RiskMonitorConfig:
    def __init__(
        self,
        scope: Optional[ScopeKey] = None,
        max_intraday_drawdown_quanta: Optional[int] = None,
        max_daily_loss_quanta: Optional[int] = None,
        max_consecutive_losses: Optional[int] = None,
        reject_burst_limit: Optional[int] = None,
        reject_burst_window_ns: int = 60_000_000_000,
        deadman_timeout_ns: Optional[int] = None,
        loss_trip_mode: KillSwitchMode = KillSwitchMode.ReduceOnly,
        cancel_increasing_on_loss_trip: bool = True,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class RiskAction:
    kind: str
    scope: ScopeKey
    mode: Optional[KillSwitchMode]
    filter: Optional[KillSwitchActionFilter]
    code: Optional[str]
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class RiskMonitor:
    def __init__(
        self, config: RiskMonitorConfig, initial_equity: int, now: int = 0
    ) -> None: ...
    @staticmethod
    def with_preallocated_reject_window(
        config: RiskMonitorConfig,
        initial_equity: int,
        now: int,
        max_prealloc_runs: int,
    ) -> RiskMonitor: ...
    def reserve_reject_window(self, additional: int) -> None: ...
    def current_mode(self) -> KillSwitchMode: ...
    def on_equity_update(self, equity: int) -> list[RiskAction]: ...
    def on_trade_pnl(self, realized_pnl: int) -> list[RiskAction]: ...
    def on_reject(self, now: int) -> list[RiskAction]: ...
    def on_heartbeat(self, now: int) -> None: ...
    def check_deadman(self, now: int) -> list[RiskAction]: ...
    def start_session(self, equity: int) -> None:
        """Start a session at `equity`. The mode is kept until `rearm`."""

    def rearm(self) -> Optional[RiskAction]:
        """Return to `Active`. The result is `None` if the monitor was already active."""

    def apply_cash_flow(self, amount: int) -> None:
        """Record a deposit (`amount > 0`) or a withdrawal (`amount < 0`)."""

class ScaledTokenBucket:
    def __init__(
        self,
        capacity: int,
        rate_per_sec: int,
        initial_ts: int = 0,
        exempt_cancels: bool = True,
    ) -> None: ...
    def refill(self, now: int) -> None: ...
    def try_consume(
        self, now: int, cost: int = 1, is_cancel: bool = False
    ) -> bool: ...
    def scaled_tokens(self) -> int: ...
    def whole_tokens(self) -> int: ...

class RingSlidingWindow:
    def __init__(
        self, max_commands: int, window_ns: int, exempt_cancels: bool = True
    ) -> None: ...
    def check_and_record(self, now: int, is_cancel: bool = False) -> bool: ...
    def current_count(self) -> int: ...

class BucketedSlidingWindow:
    def __init__(
        self,
        max_commands: int,
        window_ns: int,
        num_buckets: int,
        exempt_cancels: bool = True,
    ) -> None: ...
    def check_and_record(self, now: int, is_cancel: bool = False) -> bool: ...

class QuotaActionClass(IntEnum):
    Ordinary = 0
    RiskReducing = 1
    Cancel = 2

class ActionQuotaStatus:
    used: int
    limit: int
    remaining_ordinary: int
    remaining_risk_reducing: int
    remaining_cancel: int
    recovery_at: Optional[int]
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class ActionQuota:
    def __init__(
        self,
        initial_allowance: int,
        credit_actions: int,
        credit_notional: int,
        *,
        cancel_extra: int = 0,
        cancel_multiplier: int = 1,
        reserve: int = 0,
        report_lag_ns: int = 0,
        recovery_interval_ns: Optional[int] = None,
        initial_ts: int = 0,
    ) -> None: ...
    def check(
        self, now: int, actions: Sequence[tuple[QuotaActionClass, int]]
    ) -> RiskVerdict: ...
    def try_consume(
        self, now: int, actions: Sequence[tuple[QuotaActionClass, int]]
    ) -> RiskVerdict: ...
    def record_fill(self, now: int, fill_ts: int, notional: int) -> bool: ...
    def resync(
        self,
        now: int,
        timestamp: int,
        used: int,
        *,
        traded_notional: Optional[int] = None,
        limit: Optional[int] = None,
    ) -> bool: ...
    def remaining(self, action_class: QuotaActionClass) -> int: ...
    def status(self) -> ActionQuotaStatus: ...

class AdlFormula(IntEnum):
    MarkToEntry = 0
    ProfitToEntry = 1

class AdlIndicatorKind(IntEnum):
    Flat = 0
    ZeroEntryPrice = 1
    NotDefined = 2
    NotInProfit = 3
    NonPositiveAccountValue = 4
    Index = 5

class AdlIndicator:
    kind: AdlIndicatorKind
    price_factor: Optional[tuple[int, int]]
    leverage_factor: Optional[tuple[int, int]]
    def to_fraction(self) -> Optional[tuple[int, int]]: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class AdlThresholds:
    raise_at: tuple[int, int]
    clear_at: tuple[int, int]
    def __init__(
        self, raise_at: tuple[int, int], clear_at: tuple[int, int]
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class AdlRaisedPosition:
    account: int
    instrument: int
    side: Side
    pool: int
    def __init__(
        self, account: int, instrument: int, side: Side, pool: int = 0
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class AdlUpdate:
    indicator: AdlIndicator
    raised: bool
    alert: Optional[AdlRaisedPosition]
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class AdlMonitor:
    def __init__(
        self, formula: AdlFormula, thresholds: AdlThresholds, max_raised: int
    ) -> None: ...
    def observe(
        self,
        account: int,
        position: PositionEntry,
        account_value: int,
        *,
        pool: int = 0,
        thresholds: Optional[AdlThresholds] = None,
    ) -> AdlUpdate: ...
    def is_raised(self, account: int, instrument: int, pool: int = 0) -> bool: ...
    def reset(self, account: int, instrument: int, pool: int = 0) -> bool: ...
    def raised(self) -> list[AdlRaisedPosition]: ...
    def restore(self, position: AdlRaisedPosition) -> None: ...

def adl_indicator(
    formula: AdlFormula, position: PositionEntry, account_value: int
) -> AdlIndicator: ...

class BorrowTracker:
    def __init__(self) -> None: ...
    def set_allocated_borrow(self, account: int, asset: int, qty: int) -> None: ...
    def allocated_borrow(self, account: int, asset: int) -> int: ...
    def check_short_locate(
        self,
        account: int,
        asset: int,
        current_position: int,
        resting_short_sells: int,
        sell_qty: int,
    ) -> RiskVerdict: ...

class LuldBreaker:
    def __init__(
        self,
        threshold_bps: int,
        window_ns: int,
        cooldown_ns: int,
        initial_price_ticks: int,
        now: int = 0,
    ) -> None: ...
    def is_halted(self, now: int) -> bool: ...
    def observe_price(self, price_ticks: int, now: int) -> RiskVerdict: ...

def check_otr(
    order_messages: int,
    fills: int,
    cfg: OtrConfig,
    is_cancel: bool = False,
    is_reduce_only: bool = False,
) -> bool: ...

def is_risk_reducing_input(input: OrderCheckInput) -> bool: ...

def is_per_instrument_reducing(
    kind: InstrumentKind,
    side: Side,
    qty_lots: int,
    current_position: int,
    resting_reducing: int,
) -> bool: ...

def compute_order_notional(order: NewOrderInput) -> int: ...

def check_price_band_and_freshness(
    side: Side,
    limit_price_ticks: int,
    quote: ReferenceQuote,
    now: int,
    max_md_age_ns: Optional[int] = None,
    price_band_bps: Optional[int] = None,
) -> RiskVerdict: ...

def check_reference_prices(
    side: Side,
    limit_price_ticks: int,
    quote: Optional[ReferenceQuote],
    now: int,
    limits: ReferencePriceLimits,
    max_md_age_ns: Optional[int] = None,
) -> RiskVerdict: ...

def check_account_position_limit(
    account_exposure: Any,
    account: int,
    instrument_id: int,
    side: Side,
    qty_lots: int,
    max_position_abs: int,
) -> RiskVerdict: ...

# ---------------------------------------------------------------------------
# Transactional Admission
# ---------------------------------------------------------------------------

class LinearMarginTier:
    floor_notional: int
    im_bps: int
    mm_bps: int
    def __init__(self, floor_notional: int, im_bps: int, mm_bps: int) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class MarginRate:
    num: int
    den: int
    def __init__(self, num: int, den: int) -> None: ...
    @staticmethod
    def from_bps(bps: int) -> MarginRate: ...
    def as_bps(self) -> Optional[int]: ...
    def __eq__(self, other: object) -> bool: ...
    def __lt__(self, other: MarginRate) -> bool: ...
    def __le__(self, other: MarginRate) -> bool: ...
    def __gt__(self, other: MarginRate) -> bool: ...
    def __ge__(self, other: MarginRate) -> bool: ...
    def __hash__(self) -> int: ...

class Leverage:
    num: int
    den: int
    def __init__(self, num: int, den: int = 1) -> None: ...
    def initial_rate(self) -> MarginRate: ...
    def __eq__(self, other: object) -> bool: ...
    def __lt__(self, other: Leverage) -> bool: ...
    def __le__(self, other: Leverage) -> bool: ...
    def __gt__(self, other: Leverage) -> bool: ...
    def __ge__(self, other: Leverage) -> bool: ...
    def __hash__(self) -> int: ...

class RationalMarginTier:
    floor_notional: int
    initial_rate: MarginRate
    maintenance_rate: MarginRate
    def __init__(
        self, floor_notional: int, initial_rate: MarginRate, maintenance_rate: MarginRate
    ) -> None: ...
    @staticmethod
    def from_max_leverage(
        floor_notional: int, max_leverage: Leverage, maintenance_fraction: MarginRate
    ) -> RationalMarginTier: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class LinearTierTable:
    def __init__(
        self, tiers: Sequence[LinearMarginTier], cash_quantum: int = 1
    ) -> None: ...
    @staticmethod
    def from_rational(
        tiers: Sequence[RationalMarginTier], cash_quantum: int = 1
    ) -> LinearTierTable: ...
    @staticmethod
    def flat(im_bps: int, mm_bps: int, cash_quantum: int = 1) -> LinearTierTable: ...
    def cash_quantum(self) -> int: ...
    def tiers(self) -> list[LinearMarginTier]: ...
    def rational_tiers(self) -> list[RationalMarginTier]: ...
    def rate_denominator(self) -> int: ...
    def margin_for_lots(
        self,
        lots: int,
        mark_ticks: int,
        lot_size: int,
        contract_num: int,
        contract_den: int,
    ) -> tuple[int, int]: ...
    def margin_for_lots_at(
        self,
        leverage: Optional[Leverage],
        lots: int,
        mark_ticks: int,
        lot_size: int,
        contract_num: int,
        contract_den: int,
    ) -> tuple[int, int]: ...
    def max_leverage_for_lots(
        self,
        lots: int,
        mark_ticks: int,
        lot_size: int,
        contract_num: int,
        contract_den: int,
    ) -> Leverage: ...
    def im_for_lots(
        self,
        lots: int,
        mark_ticks: int,
        lot_size: int,
        contract_num: int,
        contract_den: int,
    ) -> int: ...
    def __eq__(self, other: object) -> bool: ...

class AdmissionGateConfig:
    fill_subset_semantics: FillSubsetSemantics
    fee_treatment: FeeTreatment
    cash_quantum: int
    enable_privileged_cap: bool
    initial_order_capacity: int
    logical_gate_id: Optional[int]
    def __init__(
        self,
        fill_subset_semantics: FillSubsetSemantics = FillSubsetSemantics.WorstCaseFillSubset,
        fee_treatment: FeeTreatment = FeeTreatment.RestingFeesIncluded,
        option_buyback_policy: Optional[OptionBuybackPolicy] = None,
        cash_quantum: int = 1,
        enable_privileged_cap: bool = True,
        initial_order_capacity: int = 256,
        logical_gate_id: Optional[int] = None,
    ) -> None: ...
    def validate(self) -> None: ...
    def __eq__(self, other: object) -> bool: ...

class HoldToken:
    gate_id: int
    raw_token: int
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class ReplayToken:
    logical_gate_id: Optional[int]
    raw_token: int
    def __init__(
        self, logical_gate_id: Optional[int], raw_token: int
    ) -> None: ...
    @staticmethod
    def from_parts(
        logical_gate_id: Optional[int], raw_token: int
    ) -> ReplayToken: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class PrivilegedCap:
    gate_id: int
    def __copy__(self) -> NoReturn: ...
    def __deepcopy__(self, memo: Any) -> NoReturn: ...
    def __reduce__(self) -> NoReturn: ...

class Hold:
    token: HoldToken
    replay_token: ReplayToken
    raw_token: int
    gate_id: int
    instrument_id: int
    pool_id: int
    reserved_cash: int
    reserved_base: int
    is_resize: bool
    approved: bool
    reason: Optional[RejectReason]
    is_settled: bool
    def is_approved(self) -> bool: ...
    def commit(self, order_id: int) -> CommitOutcome: ...
    def rollback(self) -> None: ...
    def __enter__(self) -> Hold: ...
    def __exit__(
        self,
        exc_type: Optional[type[BaseException]] = None,
        exc_val: Optional[BaseException] = None,
        exc_tb: Optional[TracebackType] = None,
    ) -> bool: ...
    def __copy__(self) -> NoReturn: ...
    def __deepcopy__(self, memo: Any) -> NoReturn: ...

class ExposureAddingOrder:
    order_id: int
    account: int
    side: Side
    remaining_lots: int
    pending_cancel: bool
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class OpenInterestUnit(IntEnum):
    Lots = 0
    Notional = 1

class OpenInterestSource(IntEnum):
    ConservativeEstimate = 0
    AccountCapacity = 1

class OpenInterestConfig:
    unit: OpenInterestUnit
    source: OpenInterestSource
    max_data_age_ns: int
    def __init__(
        self,
        max_data_age_ns: int,
        unit: OpenInterestUnit = OpenInterestUnit.Lots,
        source: OpenInterestSource = OpenInterestSource.ConservativeEstimate,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class OpenInterestUsage:
    """Estimated capacity in use, in lots."""

    resting_lots: int
    unconfirmed_fill_lots: int
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class FundingRate:
    """Exact signed rate of one payment; longs pay when it is positive."""

    num: int
    den: int
    def __init__(self, num: int, den: int) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class FundingPaidMode(IntEnum):
    Net = 0
    Gross = 1

class FundingPaidLimit:
    max_quanta: int
    mode: FundingPaidMode
    def __init__(
        self, max_quanta: int, mode: FundingPaidMode = FundingPaidMode.Net
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class FundingConfig:
    """Funding reserve and limits of an instrument; ``0`` payments means no reserve."""

    reserve_payments: int
    payment_interval_ns: int
    max_rate: Optional[FundingRate]
    max_paid: Optional[FundingPaidLimit]
    max_rate_age_ns: int
    max_index_age_ns: int
    def __init__(
        self,
        reserve_payments: int = 0,
        payment_interval_ns: int = 0,
        max_rate: Optional[FundingRate] = None,
        max_paid: Optional[FundingPaidLimit] = None,
        max_rate_age_ns: int = 0,
        max_index_age_ns: int = 0,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class FundingData:
    rate: FundingRate
    timestamp: int
    next_payment: int
    index_price: TimedPrice
    def __init__(
        self, rate: FundingRate, timestamp: int, next_payment: int, index_price: TimedPrice
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class FundingPayment:
    """Payment already in the balance; ``amount_quanta`` is negative when received."""

    id: int
    timestamp: int
    position_lots: int
    amount_quanta: int
    def __init__(
        self, id: int, timestamp: int, position_lots: int, amount_quanta: int
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class FundingPaid:
    """Funding of a position since it was opened."""

    paid_quanta: int
    received_quanta: int
    last_payment_id: Optional[int]
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class FundingTerms:
    """Terms of the reserve now; ``payments`` counts those not reported yet."""

    rate: FundingRate
    payments: int
    index_price_ticks: int
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class AdmissionGate:
    """Transactional admission gate with RAII-style ``Hold`` reservations.

    Note: ``pending_holds`` in :meth:`create` is capped at ``1_048_576`` (``2**20``,
    ``MAX_PENDING_HOLDS``) in the Python bindings — stricter than ``risk-core``'s
    ``2**24 - 1`` slot limit — to bound per-gate preallocation; larger values raise
    ``ValueError``.
    """

    gate_id: int
    pending_hold_capacity: int
    pending_hold_count: int
    is_closed: bool
    @staticmethod
    def create(
        config: AdmissionGateConfig,
        tier_table: LinearTierTable,
        pending_holds: int = 256,
        accounts: int = 16,
        lines: int = 16,
        orders: Optional[int] = None,
    ) -> tuple[AdmissionGate, Optional[PrivilegedCap]]:
        """Create a new ``AdmissionGate`` and optional ``PrivilegedCap``.

        ``pending_holds`` must be in ``1..=1_048_576`` (``2**20``, ``MAX_PENDING_HOLDS``);
        this binding cap is stricter than ``risk-core``'s ``2**24 - 1`` slot limit and
        raises ``ValueError`` if exceeded.
        """
        ...
    def close(self) -> None: ...
    def hierarchy_set_scope_limits(
        self, scope: ScopeKey, limits: ScopeLimits
    ) -> None: ...
    def hierarchy_set_reduce_only_cause(
        self, instrument_id: int, cause: ReduceOnlyCause
    ) -> bool: ...
    def hierarchy_clear_reduce_only_cause(
        self, instrument_id: int, cause: ReduceOnlyCause
    ) -> bool: ...
    def hierarchy_set_market_rules_expiry(
        self, instrument_id: int, expires_at: Optional[int]
    ) -> bool: ...
    def hierarchy_reduce_only_causes(
        self, instrument_id: int, now: int
    ) -> list[ReduceOnlyCause]: ...
    def exposure_adding_orders(
        self, instrument_id: int, positions: Mapping[int, int]
    ) -> list[ExposureAddingOrder]: ...
    def pre_register(self, account: int, scope_chain: Sequence[ScopeKey]) -> None: ...
    def pre_register_account_line(self, account: int, instrument_id: int) -> None: ...
    def pre_register_instruments(
        self, account: int, instrument_ids: Sequence[int]
    ) -> None: ...
    def update_mark(
        self, instrument_id: int, mark_price_ticks: int, index_price_ticks: int
    ) -> None: ...
    def refresh_mark(self, instrument_id: int, price_source: Any) -> bool: ...
    def refresh_marks(
        self, instrument_ids: Sequence[int], price_source: Any
    ) -> None: ...
    def reserve(
        self,
        ctx: RiskContext,
        order: NewOrderInput,
        account_exposure: Any,
        scope_exposure: Any,
        fee_model: Any,
        oracle: Optional[Any] = None,
        quote: Optional[ReferenceQuote] = None,
        now: int = 0,
        positions_version: Optional[int] = None,
    ) -> Union[Hold, RiskVerdict]: ...
    def resize(
        self,
        ctx: RiskContext,
        order_id: int,
        old_shape: OrderShape,
        new_shape: OrderShape,
        account_exposure: Any,
        scope_exposure: Any,
        fee_model: Any,
        oracle: Optional[Any] = None,
        quote: Optional[ReferenceQuote] = None,
        now: int = 0,
        positions_version: Optional[int] = None,
    ) -> Union[Hold, RiskVerdict]: ...
    def evaluate_privileged(
        self,
        cap: PrivilegedCap,
        origin: PrivilegedOrigin,
        ctx: RiskContext,
        order: NewOrderInput,
        account_exposure: Any,
        fee_model: Any,
    ) -> Union[Hold, RiskVerdict]: ...
    def rollback_token(self, token: HoldToken) -> bool: ...
    def rollback_replay_token(self, token: ReplayToken) -> bool: ...
    def rollback_replayed_token(self, raw_token: int) -> bool: ...
    def rebind_token(self, raw_token: int) -> Optional[HoldToken]: ...
    def rebind_replay_token(self, token: ReplayToken) -> Optional[HoldToken]: ...
    def mark_pending_cancel(self, order_id: int) -> None: ...
    def on_fill(
        self,
        order_id: int,
        filled_lots: int,
        fill_cash_quanta: int,
        fee_quanta: int,
    ) -> None: ...
    def on_fill_at(
        self,
        order_id: int,
        filled_lots: int,
        fill_cash_quanta: int,
        fee_quanta: int,
        fill_time: int,
    ) -> None: ...
    def set_open_interest_limit(
        self, instrument_id: int, config: Optional[OpenInterestConfig]
    ) -> None: ...
    def update_open_interest(
        self, instrument_id: int, open_interest: int, cap: int, timestamp: int
    ) -> bool: ...
    def update_account_open_interest_capacity(
        self, account: int, instrument_id: int, available: int, timestamp: int
    ) -> bool: ...
    def clear_open_interest_data(self, instrument_id: int) -> None: ...
    def acknowledge_untimed_open_interest_fills(self, instrument_id: int) -> None: ...
    def open_interest_usage(
        self, instrument_id: int, account: Optional[int] = None
    ) -> Optional[OpenInterestUsage]: ...
    def set_funding(
        self, instrument_id: int, config: FundingConfig, data: FundingData
    ) -> None: ...
    def clear_funding(self, instrument_id: int) -> bool: ...
    def update_funding(self, instrument_id: int, data: FundingData) -> bool: ...
    def record_funding_payment(
        self, account: int, instrument_id: int, payment: FundingPayment
    ) -> bool: ...
    def restart_funding_counters(self, account: int, instrument_id: int) -> bool: ...
    def funding_paid(self, account: int, instrument_id: int) -> FundingPaid: ...
    def funding_terms(self, account: int, instrument_id: int) -> Optional[FundingTerms]: ...
    def release(self, order_id: int) -> None: ...
    def reconcile_scope_orders(
        self, host_counts: Sequence[tuple[ScopeKey, int]]
    ) -> None: ...
    def set_leverage(
        self,
        account: int,
        instrument_id: int,
        leverage: Optional[Leverage],
        account_exposure: Any,
        fee_model: Any,
        oracle: Optional[Any] = None,
    ) -> RiskVerdict:
        """Choose the leverage of an account on an instrument (``None``: tier table).

        A rejected change keeps the previous leverage. Once a leverage is chosen, a Python
        ``oracle`` receives it in the ``leverages`` keyword of ``evaluate_margin``.
        """
        ...
    def restore_leverage(
        self, account: int, instrument_id: int, leverage: Optional[Leverage]
    ) -> None:
        """Set a leverage without checks, only to restore saved state or replay a change."""
        ...
    def leverage(self, account: int, instrument_id: int) -> Optional[Leverage]: ...
    def leverages(self) -> list[tuple[int, int, Leverage]]: ...
    def account_reserved(self, account: int) -> tuple[int, int]: ...
    def register_collateral_pool(
        self, pool: CollateralPool, tier_table: LinearTierTable
    ) -> None:
        """Register a pool. From then on, every instrument needs a pool."""
        ...
    def set_default_pool_asset(self, asset_id: int) -> None: ...
    def assign_instrument_pool(self, instrument_id: int, pool_id: int) -> None: ...
    def change_instrument_pool(
        self, instrument_id: int, pool_id: int, positions: Mapping[int, int]
    ) -> None:
        """Move an instrument that is not in use. ``positions`` maps every account to its lots."""
        ...
    def set_pool_valuation(
        self, pool_id: int, numerator: int, denominator: int
    ) -> None:
        """Value of one cash unit of the pool in cash units of the default pool."""
        ...
    def clear_pool_valuation(self, pool_id: int) -> None: ...
    def collateral_pools(
        self,
    ) -> list[tuple[CollateralPool, Optional[tuple[int, int]]]]: ...
    def instrument_pools(self) -> dict[int, int]: ...
    def instrument_pool(self, instrument_id: int) -> Optional[int]: ...
    def order_pool(self, order_id: int) -> Optional[int]: ...
    def pool_reserved(self, account: int, pool_id: int) -> tuple[int, int]: ...
    def set_margin_mode(
        self, account: int, instrument_id: int, mode: MarginMode, account_exposure: Any
    ) -> RiskVerdict:
        """Change the margin mode of an instrument that is not in use.

        A callback ``account_exposure`` needs ``isolated_margin(account, instrument)``, which
        returns an ``IsolatedMargin``, for every instrument in an isolated mode.
        """
        ...
    def restore_margin_mode(
        self, account: int, instrument_id: int, mode: MarginMode
    ) -> RiskVerdict:
        """Set a margin mode without the host figures, only to restore saved state or replay."""
        ...
    def margin_mode(self, account: int, instrument_id: int) -> MarginMode: ...
    def margin_modes(self) -> list[tuple[int, int, MarginMode]]: ...
    def margin_bucket(self, account: int, instrument_id: int) -> Optional[MarginBucket]: ...
    def isolated_reserved(self, account: int, instrument_id: int) -> tuple[int, int]: ...
    def bucket_margin(
        self,
        account: int,
        bucket: MarginBucket,
        account_exposure: Any,
        fee_model: Any,
        oracle: Optional[Any] = None,
    ) -> Union[BucketMargin, RiskVerdict]: ...
    def account_margins(
        self,
        account: int,
        pool_id: int,
        account_exposure: Any,
        fee_model: Any,
        oracle: Optional[Any] = None,
    ) -> Union[list[BucketMargin], RiskVerdict]:
        """Margins of the isolated instruments of the pool and, last, of its cross bucket."""
        ...
    def check_isolated_deposit(
        self,
        account: int,
        instrument_id: int,
        amount_quanta: int,
        account_exposure: Any,
        fee_model: Any,
        oracle: Optional[Any] = None,
    ) -> RiskVerdict: ...
    def check_isolated_withdrawal(
        self,
        account: int,
        instrument_id: int,
        amount_quanta: int,
        transfer_requirement_quanta: int,
        account_exposure: Any,
        fee_model: Any,
        oracle: Optional[Any] = None,
    ) -> RiskVerdict: ...
    def settle_isolated_fill(
        self, account: int, fill: IsolatedFill
    ) -> Union[IsolatedSettlement, RiskVerdict]:
        """Transfers of a fill. The host applies them, updates the position and calls ``on_fill``."""
        ...
    def order_booking_stats(
        self, order_id: int
    ) -> Optional[tuple[int, int, int, int]]: ...
    def open_orders(self, scope: ScopeKey) -> int: ...
    def closes_position(
        self, account: int, order: NewOrderInput, account_exposure: Any
    ) -> bool: ...
    def clone_with_cap(
        self, cap: PrivilegedCap
    ) -> tuple[AdmissionGate, PrivilegedCap]: ...
    def check_portfolio_xm3_13b(
        self, order: NewOrderInput, b_before: int, b_after: int, fee_model: Any
    ) -> RiskVerdict: ...

# ---------------------------------------------------------------------------
# Portfolio (Decimal Greeks, Stress, Concentration, MarginRsOracle)
# ---------------------------------------------------------------------------

class ExpiryBucket(IntEnum):
    ZeroToOneDay = 0
    OneToSevenDays = 1
    SevenToThirtyDays = 2
    ThirtyToNinetyDays = 3
    OverNinetyDays = 4
    @staticmethod
    def from_days(days_to_expiry: int) -> ExpiryBucket: ...

class UnitGreeks:
    delta: Decimal
    gamma: Decimal
    vega: Decimal
    theta: Decimal
    rho: Decimal
    vanna: Decimal
    volga: Decimal
    def __init__(
        self,
        delta: Optional[Decimal] = None,
        gamma: Optional[Decimal] = None,
        vega: Optional[Decimal] = None,
        theta: Optional[Decimal] = None,
        rho: Optional[Decimal] = None,
        vanna: Optional[Decimal] = None,
        volga: Optional[Decimal] = None,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class GreeksPosition:
    instrument_id: int
    underlying_id: int
    bucket: ExpiryBucket
    def __init__(
        self,
        instrument_id: int,
        underlying_id: int,
        bucket: ExpiryBucket,
        contracts: Decimal,
        multiplier: Decimal,
        underlying_price: Decimal,
        beta: Optional[Decimal] = None,
        unit_greeks: Optional[UnitGreeks] = None,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class GreeksTotals:
    net_delta: Decimal
    dollar_delta: Decimal
    beta_weighted_dollar_delta: Decimal
    net_gamma: Decimal
    one_pct_dollar_gamma: Decimal
    vega: Decimal
    theta: Decimal
    rho: Decimal
    vanna: Decimal
    volga: Decimal
    @staticmethod
    def from_scaled(
        scale: Decimal,
        underlying_price: Decimal,
        beta: Decimal,
        unit_greeks: UnitGreeks,
    ) -> GreeksTotals: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class GreeksLimits:
    def __init__(
        self,
        max_abs_delta: Optional[Decimal] = None,
        max_abs_dollar_delta: Optional[Decimal] = None,
        max_abs_beta_dollar_delta: Optional[Decimal] = None,
        max_abs_gamma: Optional[Decimal] = None,
        max_abs_dollar_gamma: Optional[Decimal] = None,
        max_abs_vega: Optional[Decimal] = None,
        max_abs_theta: Optional[Decimal] = None,
        bucket_limits: Optional[
            Mapping[ExpiryBucket, tuple[Optional[Decimal], Optional[Decimal]]]
        ] = None,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...

class PortfolioGreeks:
    totals: GreeksTotals
    by_bucket: dict[ExpiryBucket, GreeksTotals]
    by_underlying_bucket: dict[tuple[int, ExpiryBucket], GreeksTotals]
    def __init__(self) -> None: ...
    @staticmethod
    def from_positions(positions: Sequence[GreeksPosition]) -> PortfolioGreeks: ...
    def apply_fill(
        self, underlying_id: int, bucket: ExpiryBucket, delta: GreeksTotals
    ) -> None: ...
    def evaluate_with_greeks(
        self,
        limits: GreeksLimits,
        underlying_id: int,
        bucket: ExpiryBucket,
        side: Side,
        qty_contracts: Decimal,
        multiplier: Decimal,
        underlying_price: Decimal,
        beta: Decimal,
        unit_greeks: UnitGreeks,
    ) -> RiskVerdict: ...
    def underlying_totals(self, underlying_id: int) -> GreeksTotals: ...
    def evaluate_with_underlying_limits(
        self,
        limits: GreeksLimits,
        underlying_limits: PerUnderlyingGreeksLimits,
        underlying_id: int,
        bucket: ExpiryBucket,
        side: Side,
        qty_contracts: Decimal,
        multiplier: Decimal,
        underlying_price: Decimal,
        beta: Decimal,
        unit_greeks: UnitGreeks,
    ) -> RiskVerdict: ...
    def __eq__(self, other: object) -> bool: ...

class UnderlyingGreeksLimits:
    max_abs_delta: Optional[Decimal]
    max_abs_dollar_delta: Optional[Decimal]
    max_abs_gamma: Optional[Decimal]
    max_abs_dollar_gamma: Optional[Decimal]
    max_abs_vega: Optional[Decimal]
    max_abs_theta: Optional[Decimal]
    max_short_gamma: Optional[Decimal]
    max_short_dollar_gamma: Optional[Decimal]
    max_short_vega: Optional[Decimal]
    def __init__(
        self,
        max_abs_delta: Optional[Decimal] = None,
        max_abs_dollar_delta: Optional[Decimal] = None,
        max_abs_gamma: Optional[Decimal] = None,
        max_abs_dollar_gamma: Optional[Decimal] = None,
        max_abs_vega: Optional[Decimal] = None,
        max_abs_theta: Optional[Decimal] = None,
        max_short_gamma: Optional[Decimal] = None,
        max_short_dollar_gamma: Optional[Decimal] = None,
        max_short_vega: Optional[Decimal] = None,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class PerUnderlyingGreeksLimits:
    default_limits: Optional[UnderlyingGreeksLimits]
    by_underlying: dict[int, UnderlyingGreeksLimits]
    def __init__(
        self,
        default_limits: Optional[UnderlyingGreeksLimits] = None,
        by_underlying: Optional[Mapping[int, UnderlyingGreeksLimits]] = None,
    ) -> None: ...
    def limits_for(self, underlying_id: int) -> Optional[UnderlyingGreeksLimits]: ...
    def __eq__(self, other: object) -> bool: ...

class UnderlyingShock:
    spot_return: Decimal
    vol_point_shift: Decimal
    def __init__(
        self, spot_return: Decimal, vol_point_shift: Optional[Decimal] = None
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class StressScenario:
    scenario_id: int
    underlying_shocks: dict[int, UnderlyingShock]
    full_repriced_values: dict[int, Decimal]
    def __init__(
        self,
        scenario_id: int,
        underlying_shocks: Optional[Mapping[int, UnderlyingShock]] = None,
        full_repriced_values: Optional[Mapping[int, Decimal]] = None,
    ) -> None: ...
    @staticmethod
    def joint_spot_vol_grid(
        first_scenario_id: int,
        underlyings: Sequence[int],
        spot_returns: Sequence[Decimal],
        vol_point_shifts: Sequence[Decimal],
    ) -> list[StressScenario]: ...
    def __eq__(self, other: object) -> bool: ...

class StressPosition:
    def __init__(
        self,
        instrument_id: int,
        underlying_id: int,
        contracts: Decimal,
        multiplier: Decimal,
        current_value: Decimal,
        spot_price: Decimal,
        unit_greeks: Optional[UnitGreeks] = None,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class StressReport:
    worst_case_loss: Decimal
    worst_scenario_id: Optional[int]
    scenario_pnls: dict[int, Decimal]
    worst_scenario_by_underlying: dict[int, Decimal]
    def __eq__(self, other: object) -> bool: ...

class StressMode(IntEnum):
    Permissive = 0
    RequireShocks = 1
    Strict = 2

class MissingStressInput:
    kind: Literal["Shock", "RepricedValue"]
    scenario_id: int
    underlying_id: Optional[int]
    instrument_id: Optional[int]
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class StressBudgetApproval:
    report: StressReport
    reduced_from: Optional[Decimal]
    def __eq__(self, other: object) -> bool: ...

class StressEngine:
    mode: StressMode
    def __init__(self, scenarios: Sequence[StressScenario]) -> None: ...
    def evaluate(self, positions: Sequence[StressPosition]) -> StressReport: ...
    def check_stress_budget(
        self, positions_with_candidate: Sequence[StressPosition], stress_budget: Decimal
    ) -> tuple[RiskVerdict, Optional[StressReport]]: ...
    def with_mode(self, mode: StressMode) -> StressEngine:
        """Return a copy of the engine that evaluates under `mode`."""

    def missing_inputs(
        self, positions: Sequence[StressPosition]
    ) -> list[MissingStressInput]: ...
    def check_stress_budget_allowing_reduction(
        self,
        current_positions: Sequence[StressPosition],
        positions_with_candidate: Sequence[StressPosition],
        stress_budget: Decimal,
    ) -> tuple[RiskVerdict, Optional[StressBudgetApproval]]: ...

class QuantityGrid:
    min: Decimal
    step: Decimal
    max: Decimal
    def __init__(self, min: Decimal, step: Decimal, max: Decimal) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class SizingBudget:
    name: str
    limit: Decimal
    def __init__(
        self, name: str, limit: Decimal, usage: Callable[[Decimal], Decimal]
    ) -> None: ...

class BudgetUsage:
    index: int
    name: str
    usage: Decimal
    limit: Decimal
    def __eq__(self, other: object) -> bool: ...

class SizingBinding:
    kind: Literal["MaxQuantity", "BelowMinQuantity", "Budgets"]
    at_quantity: Optional[Decimal]
    exceeded: list[BudgetUsage]
    def __eq__(self, other: object) -> bool: ...

class SizingDecision:
    quantity: Decimal
    usages: list[BudgetUsage]
    binding: SizingBinding
    def __eq__(self, other: object) -> bool: ...

def largest_tradable_quantity(
    grid: QuantityGrid, budgets: Sequence[SizingBudget], max_candidates: int
) -> SizingDecision:
    """Largest quantity at which every budget holds.

    An exception raised by a `usage` callable is propagated unchanged.
    """

class VenueExposure:
    venue: int
    net_equity: Decimal
    margin_posted: Decimal
    gross_notional: Decimal
    def __init__(
        self,
        venue: int,
        net_equity: Decimal,
        margin_posted: Decimal,
        gross_notional: Decimal,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class VenueExposureLimits:
    max_net_equity: Optional[Decimal]
    max_margin_posted: Optional[Decimal]
    max_gross_notional: Optional[Decimal]
    def __init__(
        self,
        max_net_equity: Optional[Decimal] = None,
        max_margin_posted: Optional[Decimal] = None,
        max_gross_notional: Optional[Decimal] = None,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class MarginRsOracle:
    def __init__(
        self,
        tiers: Sequence[LinearMarginTier],
        cash_dp: int = 0,
        semantics: FillSubsetSemantics = FillSubsetSemantics.WorstCaseFillSubset,
        cash_quantum: Optional[int] = None,
        pool: Optional[CollateralPool] = None,
        asset_code: str = "USDC",
    ) -> None: ...
    pool: CollateralPool
    @staticmethod
    def from_tier_table(
        table: LinearTierTable,
        cash_dp: int = 0,
        semantics: FillSubsetSemantics = FillSubsetSemantics.WorstCaseFillSubset,
        pool: Optional[CollateralPool] = None,
        asset_code: str = "USDC",
    ) -> MarginRsOracle: ...
    def fill_subset_semantics(self) -> FillSubsetSemantics: ...
    def evaluate_margin(
        self,
        account: int,
        collateral_quanta: int,
        fee_treatment: FeeTreatment,
        positions: Sequence[PositionEntry],
        resting_orders: Sequence[RestingOrderExposure],
        candidate: Optional[NewOrderInput] = None,
        leverages: Optional[Sequence[tuple[int, Leverage]]] = None,
        pool: Optional[CollateralPool] = None,
    ) -> MarginResult: ...

def check_oi_concentration(
    projected_abs_position: Decimal, open_interest: Decimal, max_oi_share: Decimal
) -> RiskVerdict: ...

def check_days_to_liquidate(
    abs_position: Decimal, adv: Decimal, participation_cap: Decimal, max_dtl: Decimal
) -> RiskVerdict: ...

def check_venue_exposure(
    exposure: VenueExposure, limits: VenueExposureLimits
) -> RiskVerdict: ...

# ---------------------------------------------------------------------------
# Analytics
# ---------------------------------------------------------------------------

class CovarianceMatrix:
    dim: int
    data: list[float]
    def __init__(self, rows: Sequence[Sequence[float]]) -> None: ...
    @staticmethod
    def from_flat(dim: int, data: Sequence[float]) -> CovarianceMatrix: ...
    @staticmethod
    def from_rows(rows: Sequence[Sequence[float]]) -> CovarianceMatrix: ...
    def to_rows(self) -> list[list[float]]: ...
    def get(self, i: int, j: int) -> float: ...
    def portfolio_variance(self, weights: Sequence[float]) -> float: ...
    def __eq__(self, other: object) -> bool: ...

class ParametricVarReport:
    var: float
    expected_shortfall: float
    portfolio_mean: float
    portfolio_vol: float
    marginal_var: list[float]
    component_var: list[float]
    incremental_var: list[float]
    def __eq__(self, other: object) -> bool: ...

class EmpiricalTailReport:
    var: float
    expected_shortfall: float
    empirical_component_es: list[float]
    empirical_marginal_var_fd: list[float]
    def __eq__(self, other: object) -> bool: ...

class GpdFit:
    xi: float
    beta: float
    threshold: float
    exceedance_prob: float
    def __init__(
        self, xi: float, beta: float, threshold: float, exceedance_prob: float
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...

class DrawdownMetrics:
    max_drawdown: float
    max_drawdown_duration: int
    ulcer_index: float
    calmar_ratio: Optional[float]
    sterling_ratio: Optional[float]
    def __eq__(self, other: object) -> bool: ...

def norm_pdf(z: float) -> float: ...
def norm_inv_cdf(p: float) -> float: ...

def parametric_var_es(
    mean_returns: Sequence[float],
    cov: CovarianceMatrix,
    weights: Sequence[float],
    alpha: float,
) -> ParametricVarReport: ...

def cornish_fisher_var(
    mean: float,
    std_dev: float,
    skew: float,
    excess_kurtosis: float,
    alpha: float,
) -> float: ...

ReturnsPanel = Union[Sequence[Sequence[float]], Sequence[float]]

def historical_var_es(
    returns: ReturnsPanel,
    weights: Sequence[float],
    alpha: float,
    fd_eps: float = 1e-4,
    *,
    t_obs: Optional[int] = None,
    n_assets: Optional[int] = None,
) -> EmpiricalTailReport: ...

def filtered_historical_var_es(
    returns: ReturnsPanel,
    weights: Sequence[float],
    alpha: float,
    decay_lambda: float,
    fd_eps: float = 1e-4,
    *,
    t_obs: Optional[int] = None,
    n_assets: Optional[int] = None,
) -> EmpiricalTailReport: ...

def filtered_historical_returns(
    returns: ReturnsPanel,
    decay_lambda: float,
    warmup_obs: int,
    *,
    t_obs: Optional[int] = None,
    n_assets: Optional[int] = None,
) -> list[list[float]]:
    """Filtered rows after the first `warmup_obs`, usable as `returns` elsewhere."""

def filtered_historical_var_es_with_warmup(
    returns: ReturnsPanel,
    weights: Sequence[float],
    alpha: float,
    decay_lambda: float,
    warmup_obs: int,
    fd_eps: float = 1e-4,
    *,
    t_obs: Optional[int] = None,
    n_assets: Optional[int] = None,
) -> EmpiricalTailReport: ...

class RevalPosition:
    quantity: float
    multiplier: float
    current_value: float
    value_floor: Optional[float]
    def __init__(
        self,
        quantity: float,
        multiplier: float,
        current_value: float,
        value_floor: Optional[float] = None,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...

class RevalPortfolio:
    """Positions repriced by `unit_value(position_index, returns)`.

    An exception raised by `unit_value` is propagated unchanged.
    """

    positions: list[RevalPosition]
    def __init__(
        self,
        positions: Sequence[RevalPosition],
        unit_value: Callable[[int, list[float]], float],
    ) -> None: ...
    def position_losses(self, returns: Sequence[float]) -> list[float]: ...
    def scenario_loss(self, returns: Sequence[float]) -> float: ...

class FullRevalTailReport:
    var: float
    expected_shortfall: float
    component_es: list[float]
    tail_rows: list[int]
    def __eq__(self, other: object) -> bool: ...

class _ScenarioPricer(Protocol):
    def scenario_loss(self, returns: list[float], /) -> float: ...

_RevalPricer = Union[RevalPortfolio, Callable[[list[float]], float], _ScenarioPricer]

def historical_full_reval_var_es(
    returns: ReturnsPanel,
    pricer: _RevalPricer,
    alpha: float,
    *,
    t_obs: Optional[int] = None,
    n_factors: Optional[int] = None,
) -> FullRevalTailReport:
    """Full-repricing VaR, ES, and component ES.

    A callable or an object with `scenario_loss` is treated as one position.
    """

def filtered_historical_full_reval_var_es(
    returns: ReturnsPanel,
    pricer: _RevalPricer,
    alpha: float,
    decay_lambda: float,
    warmup_obs: int,
    *,
    t_obs: Optional[int] = None,
    n_factors: Optional[int] = None,
) -> FullRevalTailReport: ...

def monte_carlo_var_es(
    mean_returns: Sequence[float],
    cov: CovarianceMatrix,
    weights: Sequence[float],
    num_paths: int,
    alpha: float,
    seed: int,
    pricer: Optional[Union[Callable[[list[float]], float], Any]] = None,
) -> EmpiricalTailReport: ...

def sample_covariance(
    returns: ReturnsPanel,
    unbiased: bool = True,
    *,
    t_obs: Optional[int] = None,
    n_assets: Optional[int] = None,
) -> CovarianceMatrix: ...

def ewma_covariance(
    returns: ReturnsPanel,
    decay_lambda: float,
    *,
    t_obs: Optional[int] = None,
    n_assets: Optional[int] = None,
) -> CovarianceMatrix: ...

def ledoit_wolf_scaled_identity(
    returns: ReturnsPanel,
    *,
    t_obs: Optional[int] = None,
    n_assets: Optional[int] = None,
) -> tuple[CovarianceMatrix, float]: ...

def ledoit_wolf_constant_correlation(
    returns: ReturnsPanel,
    *,
    t_obs: Optional[int] = None,
    n_assets: Optional[int] = None,
) -> tuple[CovarianceMatrix, float, bool]: ...

def project_psd_jacobi(
    mat: CovarianceMatrix, floor_eig: float = 0.0
) -> CovarianceMatrix: ...

def cholesky_lower(mat: CovarianceMatrix) -> list[float]: ...

def kelly_weights(
    expected_returns: Sequence[float],
    cov: CovarianceMatrix,
    fraction: float = 1.0,
) -> list[float]: ...

def risk_parity_weights(
    cov: CovarianceMatrix, max_iters: int = 1000, tol: float = 1e-10
) -> list[float]: ...

def volatility_target_scale(
    realized_vol: float, target_vol: float, max_scale: float
) -> float: ...

def fit_gpd_pot(losses: Sequence[float], threshold: float) -> GpdFit: ...
def evt_var_es(fit: GpdFit, alpha: float) -> tuple[float, float]: ...

def compute_drawdown_metrics(
    equity_curve: Sequence[float], periods_per_year: float = 252.0
) -> DrawdownMetrics: ...
