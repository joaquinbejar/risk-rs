//! Linear admission hold, process-local `HoldToken`, durable `ReplayToken`, and `PrivilegedCap`.

#[cfg(doc)]
use super::{AdmissionGate, AdmissionGateConfig};
use crate::types::{
    AccountId, InstrumentId, NewOrderInput, OrderId, PoolId, ScopeKey, SellFeeBound,
};

/// Process-local, gate-bound recovery token returned by [`AdmissionHold::token`],
/// [`AdmissionGate::rebind_token`], or [`AdmissionGate::rebind_replay_token`].
///
/// Pairs the issuing process-local [`AdmissionGate::gate_id`] with a pure history-only
/// `raw_token` encoding `(slot_gen << 24) | pslot`. Keeping `gate_id` in its own
/// 64-bit field prevents cross-gate token collisions across any gate IDs or mint
/// counts (#92).
///
/// `HoldToken` fields are private, `HoldToken` does not implement `Deserialize`, and
/// `HoldToken::from_parts` is `pub(crate)` so external callers cannot construct a raw
/// `HoldToken` directly and can only obtain one from an [`AdmissionHold`] or an
/// [`AdmissionGate`] rebind method ([`AdmissionGate::rebind_token`] or
/// [`AdmissionGate::rebind_replay_token`]).
///
/// However, [`ReplayToken::from_parts`] (and [`ReplayToken`]'s `Deserialize` impl under
/// the `serde` feature) is intentionally public so hosts can persist and reconstruct
/// durable journal entries. Therefore [`AdmissionGateConfig::logical_gate_id`] binding
/// guards against misrouted journal entries and accidental cross-gate replays rather than
/// adversarial callers that deliberately construct or relabel a [`ReplayToken`] (#110).
///
/// ```compile_fail
/// use risk_core::HoldToken;
/// let _forged = HoldToken::from_parts(1, 0x100_0000);
/// ```
///
/// ```compile_fail
/// use risk_core::HoldToken;
/// let _forged = HoldToken { gate_id: 1, raw_token: 0x100_0000 };
/// ```
///
/// `HoldToken` is strictly process-local and non-persistent (`gate_id` is assigned from
/// a process-global counter); for durable journals and cross-process replay, use
/// [`ReplayToken`] returned by [`AdmissionHold::replay_token`] (#110).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HoldToken {
    pub(super) gate_id: u64,
    pub(super) raw_token: u64,
}

impl HoldToken {
    /// Constructs a [`HoldToken`] from its issuing gate identifier and raw slot-generation token.
    #[must_use]
    pub(crate) const fn from_parts(gate_id: u64, raw_token: u64) -> Self {
        Self { gate_id, raw_token }
    }

    /// Identifier of the [`AdmissionGate`] instance that minted this token.
    #[must_use]
    pub const fn gate_id(self) -> u64 {
        self.gate_id
    }

    /// Pure history-only `(slot_gen << 24) | pslot` raw token without `gate_id` mixing.
    #[must_use]
    pub const fn raw_token(self) -> u64 {
        self.raw_token
    }
}

/// Durable, deterministically replayable recovery token returned by
/// [`AdmissionHold::replay_token`].
///
/// Pairs an optional host-supplied [`AdmissionGateConfig::logical_gate_id`] with the
/// pure history-only `raw_token` encoding `(slot_gen << 24) | pslot`. Unlike
/// process-local [`HoldToken`], `ReplayToken` carries no process-global counter and
/// supports serialization for deterministic cross-process journal replay via
/// [`AdmissionGate::rollback_replay_token`] and
/// [`AdmissionGate::rebind_replay_token`] (#110).
///
/// # Logical Gate Binding
///
/// Without [`AdmissionGateConfig::logical_gate_id`] (`None`), every unbound gate accepts
/// every other unbound gate's `ReplayToken` and raw token (matching on `None == None`
/// and slot generation). Setting `logical_gate_id: Some(id)` enforces logical gate
/// binding across all rollback and rebind APIs
/// ([`AdmissionGate::rollback_replay_token`], [`AdmissionGate::rebind_replay_token`],
/// [`AdmissionGate::rollback_replayed_token`], and [`AdmissionGate::rebind_token`]).
///
/// [`ReplayToken::from_parts`] (and `ReplayToken`'s `Deserialize` impl under the `serde`
/// feature) is intentionally public so hosts can persist and reconstruct durable journal
/// entries, whereas `HoldToken::from_parts` is `pub(crate)` so external callers cannot
/// construct a raw [`HoldToken`] directly. Therefore
/// [`AdmissionGateConfig::logical_gate_id`] binding guards against misrouted journal
/// entries and accidental cross-gate replays rather than adversarial callers that
/// deliberately construct or relabel a `ReplayToken`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ReplayToken {
    pub(super) logical_gate_id: Option<u64>,
    pub(super) raw_token: u64,
}

impl ReplayToken {
    /// Constructs a [`ReplayToken`] from an optional logical gate identifier and raw
    /// slot-generation token.
    #[must_use]
    pub const fn from_parts(logical_gate_id: Option<u64>, raw_token: u64) -> Self {
        Self {
            logical_gate_id,
            raw_token,
        }
    }

    /// Optional deterministic logical gate identifier configured on the issuing
    /// [`AdmissionGate`].
    #[must_use]
    pub const fn logical_gate_id(self) -> Option<u64> {
        self.logical_gate_id
    }

    /// Pure history-only `(slot_gen << 24) | pslot` raw token without process-local
    /// `gate_id` mixing.
    #[must_use]
    pub const fn raw_token(self) -> u64 {
        self.raw_token
    }
}

/// Move-only linear reservation token returned by `reserve`, `resize`, or
/// `evaluate_privileged`.
///
/// Implements neither `Copy` nor `Clone`. Must be settled exactly once via
/// `commit`, `try_commit`, or `rollback`; in debug builds, dropping an unsettled
/// hold outside an active stack unwind panics immediately (**I3**).
#[must_use = "AdmissionHold must be settled via commit(), try_commit(), or rollback()"]
#[derive(Debug)]
pub struct AdmissionHold {
    pub(super) gate_id: u64,
    pub(super) logical_gate_id: Option<u64>,
    pub(super) token: u64,
    pub(super) pending_slot: usize,
    pub(super) account: AccountId,
    pub(super) acct_slot: usize,
    pub(super) instrument: InstrumentId,
    pub(super) line_slot: usize,
    pub(super) scope_chain: [ScopeKey; 6],
    pub(super) order: NewOrderInput,
    pub(super) reserved_cash: i128,
    pub(super) reserved_base: u128,
    pub(super) res_excluded: bool,
    pub(super) per_lot_reserved_cash: i128,
    pub(super) per_lot_fee_slack: i128,
    pub(super) sell_fee_bound: SellFeeBound,
    pub(super) fee_reserve_ceiling: i128,
    pub(super) order_notional: u128,
    pub(super) buyback_reserved_cash: i128,
    pub(super) is_resize: bool,
    pub(super) replaces_order: Option<OrderId>,
    pub(super) pool: PoolId,
    pub(super) unvalued: bool,
}

impl AdmissionHold {
    /// Identifier of the [`AdmissionGate`] instance that issued this hold.
    #[must_use]
    pub const fn gate_id(&self) -> u64 {
        self.gate_id
    }

    /// Target instrument identifier covered by this hold.
    #[must_use]
    pub const fn instrument(&self) -> InstrumentId {
        self.instrument
    }

    /// Collateral pool charged by this hold.
    #[must_use]
    pub const fn pool(&self) -> PoolId {
        self.pool
    }

    /// Reserved quote cash quanta covered by this hold.
    #[must_use]
    pub const fn reserved_cash(&self) -> i128 {
        self.reserved_cash
    }

    /// Reserved base inventory quanta covered by this hold.
    #[must_use]
    pub const fn reserved_base(&self) -> u128 {
        self.reserved_base
    }

    /// Returns `true` if this hold was produced by `resize`.
    #[must_use]
    pub const fn is_resize(&self) -> bool {
        self.is_resize
    }

    /// Gate-bound process-local recovery token identifier for [`AdmissionGate::rollback_token`].
    #[must_use]
    pub const fn token(&self) -> HoldToken {
        HoldToken {
            gate_id: self.gate_id,
            raw_token: self.token,
        }
    }

    /// Durable, deterministically replayable recovery token for
    /// [`AdmissionGate::rollback_replay_token`] (#110).
    #[must_use]
    pub const fn replay_token(&self) -> ReplayToken {
        ReplayToken {
            logical_gate_id: self.logical_gate_id,
            raw_token: self.token,
        }
    }

    /// Pure history-only `(slot_gen << 24) | pslot` raw token for unbound single-gate
    /// replica replay via [`AdmissionGate::rollback_replayed_token`] or
    /// [`AdmissionGate::rebind_token`].
    ///
    /// Multi-gate hosts should configure [`AdmissionGateConfig::logical_gate_id`] and
    /// use [`AdmissionHold::replay_token`] instead (#110).
    #[must_use]
    pub const fn raw_token(&self) -> u64 {
        self.token
    }
}

#[cfg(debug_assertions)]
impl Drop for AdmissionHold {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            panic!(
                "AdmissionHold(token={}) dropped without calling commit() or rollback()",
                self.token
            );
        }
    }
}

/// Non-forgeable capability token authorizing host-privileged risk bypasses
/// (`evaluate_privileged`), bound to the [`AdmissionGate`] instance that minted it.
///
/// Has no public constructor, implements neither `Copy` nor `Clone`, and is minted
/// strictly by [`AdmissionGate::new`] (or transferred to a clone via
/// [`AdmissionGate::clone_with_cap`], Claude R3-2, ADR 0004 §2).
#[must_use]
#[derive(Debug)]
pub struct PrivilegedCap {
    pub(super) gate_id: u64,
}
