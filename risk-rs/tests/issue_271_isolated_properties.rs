//! Issue #271: random sequences of orders, fills and changes of margin mode.

use std::collections::BTreeMap;

use proptest::prelude::*;
use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    AdmissionHold, InstrumentId, InstrumentKind, IsolatedFill, IsolatedMargin, LinearTierTable,
    MarginBucket, MarginMode, NewOrderInput, OrderId, OrderShape, PoolId, PositionEntry,
    RejectReason, RiskContext, RiskError, ScopeExposureView, ScopeKey, Side, StrategyId,
    TimestampNs, UnderlyingId, VenueId, ZeroFeeModel, is_per_instrument_reducing,
};

const ACCT: AccountId = AccountId(1);
const POOL: PoolId = PoolId::DEFAULT;

fn ctx(account: AccountId, instrument: u64) -> RiskContext {
    RiskContext {
        venue: VenueId(1),
        account,
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument: InstrumentId(instrument),
    }
}

fn order(instrument: u64, side: Side, qty: u64, price: u128) -> NewOrderInput {
    NewOrderInput {
        instrument_id: InstrumentId(instrument),
        kind: InstrumentKind::LinearFutureOrPerp,
        side,
        qty_lots: qty,
        limit_price_ticks: price,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks: 1_000,
        index_price_ticks: 1_000,
        tick_size: 1,
        is_cancel: false,
        reduce_only: false,
        trigger: false,
    }
}

fn position(instrument: u64, lots: i64, mark: u128) -> PositionEntry {
    PositionEntry {
        instrument_id: InstrumentId(instrument),
        kind: InstrumentKind::LinearFutureOrPerp,
        position_lots: lots,
        basis_quanta: 0,
        mark_price_ticks: mark,
        index_price_ticks: mark,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
    }
}

const INSTRUMENTS: u64 = 3;

/// One instrument at the host. `margin` is only used while it is isolated.
#[derive(Debug, Clone, Copy, Default)]
struct Book {
    mode: MarginMode,
    lots: i64,
    cost: i128,
    margin: i128,
    mark: u128,
}

impl Book {
    fn unrealized(&self) -> i128 {
        i128::from(self.lots) * self.mark as i128 - self.cost
    }
}

#[derive(Debug, Clone, Copy)]
struct Live {
    id: u64,
    order: NewOrderInput,
    left: u64,
}

/// Host ledger and, apart from the gate, the rules that the gate has to follow.
#[derive(Default)]
struct Host {
    cash: i128,
    books: Vec<Book>,
    live: Vec<Live>,
    // Figures shown to the gate, rebuilt by `publish`.
    collateral: i128,
    cross: Vec<PositionEntry>,
    isolated: BTreeMap<u64, IsolatedMargin>,
}

impl AccountExposureView for Host {
    fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(self.collateral)
    }
    fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(self.collateral)
    }
    fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn position_lots(&self, _: AccountId, instrument: InstrumentId) -> Result<i64, RiskError> {
        let isolated = self.isolated.get(&instrument.0).map(|m| m.position_lots());
        Ok(isolated.filter(|&lots| lots != 0).unwrap_or_else(|| {
            self.cross
                .iter()
                .filter(|p| p.instrument_id == instrument)
                .map(|p| p.position_lots)
                .sum()
        }))
    }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> {
        Ok(&self.cross)
    }
    fn isolated_margin(
        &self,
        _: AccountId,
        instrument: InstrumentId,
    ) -> Result<IsolatedMargin, RiskError> {
        self.isolated
            .get(&instrument.0)
            .copied()
            .ok_or(RiskError::InvalidInput("no isolated figures"))
    }
}

impl ScopeExposureView for Host {
    fn scope_position_lots(&self, _: ScopeKey, i: InstrumentId) -> Result<i64, RiskError> {
        self.position_lots(ACCT, i)
    }
    fn scope_gross_notional(&self, _: ScopeKey) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn scope_net_notional(&self, _: ScopeKey) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn scope_equity_quanta(&self, _: ScopeKey) -> Result<Option<i128>, RiskError> {
        Ok(None)
    }
}

/// Ten per cent, rounded up, as the table of the gate.
fn margin_of(lots: i128, mark: u128) -> i128 {
    (lots.abs() * mark as i128 * 1_000 + 9_999) / 10_000
}

#[derive(Debug, Clone, Copy, Default)]
struct Line {
    position: i128,
    required: i128,
    opens: bool,
    flips: bool,
}

impl Line {
    fn reserve(&self) -> i128 {
        match (self.flips, self.opens) {
            (true, _) => self.required,
            (false, true) => self.required - self.position,
            (false, false) => 0,
        }
    }
}

impl Host {
    fn new(cash: i128) -> Self {
        let mut host = Self {
            cash,
            books: vec![
                Book {
                    mark: 1_000,
                    ..Book::default()
                };
                INSTRUMENTS as usize
            ],
            ..Self::default()
        };
        host.publish();
        host
    }

    fn publish(&mut self) {
        self.collateral = self.cash;
        self.cross.clear();
        self.isolated.clear();
        for (i, book) in self.books.iter().enumerate() {
            let entry = position(i as u64, book.lots, book.mark);
            if book.mode.is_isolated() {
                self.isolated.insert(
                    i as u64,
                    IsolatedMargin {
                        collateral_quanta: book.margin + book.unrealized(),
                        position: (book.lots != 0).then_some(entry),
                    },
                );
            } else {
                self.collateral += book.unrealized();
                if book.lots != 0 {
                    self.cross.push(entry);
                }
            }
        }
    }

    /// Requirement of one instrument from its orders, each one evaluated again.
    fn line(&self, instrument: u64, extra: Option<&NewOrderInput>, skip: Option<u64>) -> Line {
        let book = &self.books[instrument as usize];
        let (mut buys, mut sells, mut loss) = (0_i128, 0_i128, 0_i128);
        let live = self
            .live
            .iter()
            .filter(|o| o.order.instrument_id.0 == instrument && Some(o.id) != skip)
            .map(|o| (o.order.side, o.left, o.order.limit_price_ticks));
        let extra = extra.map(|o| (o.side, o.qty_lots, o.limit_price_ticks));
        for (side, qty, price) in live.chain(extra) {
            let distance = price as i128 - book.mark as i128;
            match side {
                Side::Buy => {
                    buys += i128::from(qty);
                    loss += i128::from(qty) * distance.max(0);
                }
                Side::Sell => {
                    sells += i128::from(qty);
                    loss += i128::from(qty) * (-distance).max(0);
                }
            }
        }
        let q = i128::from(book.lots);
        let position = margin_of(q, book.mark);
        let worst = position
            .max(margin_of(q + buys, book.mark))
            .max(margin_of(q - sells, book.mark));
        let flips = (q >= 0 && sells > q) || (q <= 0 && buys > -q);
        Line {
            position,
            required: worst + loss,
            opens: flips || (q > 0 && buys > 0) || (q < 0 && sells > 0),
            flips,
        }
    }

    /// Free collateral of the pool without the instrument `skip`.
    fn pool_free(&self, skip: Option<u64>) -> i128 {
        (0..INSTRUMENTS)
            .filter(|&i| Some(i) != skip)
            .fold(self.collateral, |free, i| {
                let line = self.line(i, None, None);
                if self.books[i as usize].mode.is_isolated() {
                    free - line.reserve()
                } else {
                    free - line.required
                }
            })
    }

    fn expected(&self, ord: &NewOrderInput, replaces: Option<u64>) -> Result<(), RejectReason> {
        let i = ord.instrument_id.0;
        let book = &self.books[i as usize];
        let closing = if book.lots > 0 { Side::Sell } else { Side::Buy };
        let resting = self
            .live
            .iter()
            .filter(|o| {
                o.order.instrument_id.0 == i && o.order.side == closing && Some(o.id) != replaces
            })
            .map(|o| o.left)
            .sum();
        if is_per_instrument_reducing(
            ord.kind,
            ord.side,
            ord.qty_lots,
            i128::from(book.lots),
            resting,
        ) {
            return Ok(());
        }
        let line = self.line(i, Some(ord), replaces);
        let needed = if book.mode.is_isolated() {
            if book.margin + book.unrealized() < line.position {
                return Err(RejectReason::IsolatedMarginInsufficient);
            }
            line.reserve()
        } else {
            line.required
        };
        if self.pool_free(Some(i)) < needed {
            return Err(RejectReason::InsufficientCollateral);
        }
        Ok(())
    }

    /// Everything the host holds.
    fn total(&self) -> i128 {
        self.cash + self.books.iter().map(|b| b.margin).sum::<i128>()
    }

    /// Applies a fill and returns `(realized result, loss beyond the margin)`.
    fn fill(
        &mut self,
        gate: &AdmissionGate,
        instrument: u64,
        side: Side,
        qty: u64,
        price: u128,
        fee: i128,
    ) -> (i128, i128, i128) {
        let book = self.books[instrument as usize];
        let signed = match side {
            Side::Buy => i64::try_from(qty).unwrap(),
            Side::Sell => -i64::try_from(qty).unwrap(),
        };
        let closed = if book.lots.signum() == -signed.signum() {
            book.lots.unsigned_abs().min(qty)
        } else {
            0
        };
        // Cost of the closed part: all of it with the last lot.
        let cost = if closed == 0 {
            0
        } else {
            book.cost * i128::from(closed) / i128::from(book.lots.unsigned_abs())
        };
        let closed_signed = i128::from(closed) * i128::from(book.lots.signum());
        let realized = closed_signed * price as i128 - cost;
        let opened = i128::from(signed) + closed_signed;
        let mut next = Book {
            lots: book.lots + signed,
            cost: book.cost - cost + opened * price as i128,
            ..book
        };
        let (mut taken, mut shortfall) = (0, 0);
        if book.mode.is_isolated() {
            let out = gate
                .settle_isolated_fill(
                    ACCT,
                    &IsolatedFill {
                        instrument_id: InstrumentId(instrument),
                        side,
                        qty_lots: qty,
                        price_ticks: price,
                        mark_price_ticks: book.mark,
                        lot_size: 1,
                        contract_num: 1,
                        contract_den: 1,
                        position_lots: book.lots,
                        margin_quanta: book.margin,
                        realized_pnl_quanta: realized,
                        fee_quanta: fee,
                    },
                )
                .unwrap();
            assert!(out.from_pool_quanta >= 0 && out.to_pool_quanta >= 0);
            assert_eq!(out.closed_lots, closed);
            self.cash += out.to_pool_quanta - out.from_pool_quanta;
            next.margin = out.margin_quanta;
            (taken, shortfall) = (out.from_pool_quanta, out.shortfall_quanta);
            if next.lots == 0 {
                assert_eq!(next.margin, 0, "residue after a full close");
            }
        } else {
            self.cash += realized - fee;
        }
        self.books[instrument as usize] = next;
        (realized, taken, shortfall)
    }
}

fn mode_of(k: u8) -> MarginMode {
    match k % 3 {
        0 => MarginMode::Cross,
        1 => MarginMode::Isolated,
        _ => MarginMode::IsolatedNoWithdrawal,
    }
}

fn side_of(buy: bool) -> Side {
    if buy { Side::Buy } else { Side::Sell }
}

#[derive(Debug, Clone)]
enum Op {
    Reserve(u64, bool, u64, u128),
    Resize(usize, u64),
    Fill(usize, u64),
    PendingCancel(usize),
    Release(usize),
    Mark(u64, u128),
    Mode(u64, u8),
    Deposit(u64, i128),
}

fn ops() -> impl Strategy<Value = Vec<(Op, bool)>> {
    let inst = 0..INSTRUMENTS;
    let op = prop_oneof![
        6 => (inst.clone(), any::<bool>(), 1_u64..25, 950_u128..1_050)
            .prop_map(|(i, b, q, p)| Op::Reserve(i, b, q, p)),
        2 => (any::<usize>(), 1_u64..25).prop_map(|(i, q)| Op::Resize(i, q)),
        5 => (any::<usize>(), 1_u64..25).prop_map(|(i, q)| Op::Fill(i, q)),
        1 => any::<usize>().prop_map(Op::PendingCancel),
        2 => any::<usize>().prop_map(Op::Release),
        2 => (inst.clone(), 930_u128..1_070).prop_map(|(i, m)| Op::Mark(i, m)),
        3 => (inst.clone(), any::<u8>()).prop_map(|(i, k)| Op::Mode(i, k)),
        1 => (inst, 1_i128..2_000).prop_map(|(i, a)| Op::Deposit(i, a)),
    ];
    prop::collection::vec((op, any::<bool>()), 1..60)
}

fn new_gate() -> AdmissionGate {
    AdmissionGate::new(
        AdmissionGateConfig::default(),
        LinearTierTable::flat(1_000, 500, 1).unwrap(),
    )
    .unwrap()
    .0
}

fn reserve(
    gate: &mut AdmissionGate,
    account: AccountId,
    host: &Host,
    ord: &NewOrderInput,
) -> Result<AdmissionHold, RejectReason> {
    gate.reserve(
        &ctx(account, ord.instrument_id.0),
        ord,
        host,
        host,
        &ZeroFeeModel,
        None,
        None,
        TimestampNs(1),
    )
}

fn resize(
    gate: &mut AdmissionGate,
    account: AccountId,
    host: &Host,
    live: &Live,
    qty: u64,
) -> Result<AdmissionHold, RejectReason> {
    let shape = |qty_lots| OrderShape {
        side: live.order.side,
        qty_lots,
        limit_price_ticks: live.order.limit_price_ticks,
        reduce_only: false,
        trigger: false,
    };
    gate.resize(
        &ctx(account, live.order.instrument_id.0),
        OrderId(live.id),
        &shape(live.left),
        &shape(qty),
        host,
        host,
        &ZeroFeeModel,
        None,
        None,
        TimestampNs(1),
    )
}

/// Amount of a hold that is rolled back.
fn settle(gate: &mut AdmissionGate, hold: AdmissionHold) -> i128 {
    let amount = hold.reserved_cash();
    gate.rollback(hold);
    amount
}

/// Every figure of the gate equals the one computed from the list of orders.
fn compare(gate: &mut AdmissionGate, host: &Host) {
    let mut isolated = BTreeMap::new();
    let pool = gate
        .account_margins(ACCT, POOL, host, &ZeroFeeModel, None, &mut |b| {
            if let MarginBucket::Isolated(i) = b.bucket {
                isolated.insert(i.0, *b);
            }
        })
        .unwrap();
    assert_eq!(pool.free_quanta, host.pool_free(None));
    for i in 0..INSTRUMENTS {
        let book = &host.books[i as usize];
        assert_eq!(gate.margin_mode(ACCT, InstrumentId(i)), book.mode);
        assert_eq!(isolated.contains_key(&i), book.mode.is_isolated());
        if let Some(found) = isolated.get(&i) {
            let line = host.line(i, None, None);
            assert_eq!(found.reserved_quanta, line.reserve());
            assert_eq!(found.margin.required_with_orders, line.required);
            assert_eq!(found.margin.initial_margin_positions_only, line.position);
            assert_eq!(found.collateral_quanta, book.margin + book.unrealized());
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    // Acceptance 3, 4, 5, 6 and 7 over sequences that mix the three modes.
    #[test]
    fn decisions_and_collateral_over_random_sequences(ops in ops(), cash in 0_i128..8_000) {
        let mut gate = new_gate();
        let mut host = Host::new(cash);
        let mut next_id = 1_u64;
        for (op, commit) in ops {
            match op {
                Op::Reserve(i, buy, qty, price) => {
                    let mark = host.books[i as usize].mark;
                    let ord = NewOrderInput {
                        mark_price_ticks: mark,
                        index_price_ticks: mark,
                        ..order(i, side_of(buy), qty, price)
                    };
                    let expected = host.expected(&ord, None);
                    // A clone drops cached totals: its evaluation starts from zero.
                    let mut copy = gate.clone();
                    let full = reserve(&mut copy, ACCT, &host, &ord).map(|h| settle(&mut copy, h));
                    let hold = reserve(&mut gate, ACCT, &host, &ord);
                    prop_assert_eq!(hold.as_ref().map(AdmissionHold::reserved_cash).map_err(|e| *e), full);
                    prop_assert_eq!(hold.as_ref().map(|_| ()).map_err(|e| *e), expected);
                    if let Ok(hold) = hold {
                        if commit {
                            gate.commit(hold, OrderId(next_id));
                            host.live.push(Live { id: next_id, order: ord, left: qty });
                            next_id += 1;
                        } else {
                            gate.rollback(hold);
                        }
                    }
                }
                Op::Resize(k, qty) if !host.live.is_empty() => {
                    let k = k % host.live.len();
                    let live = host.live[k];
                    let mark = host.books[live.order.instrument_id.0 as usize].mark;
                    let ord = NewOrderInput {
                        qty_lots: qty,
                        mark_price_ticks: mark,
                        index_price_ticks: mark,
                        ..live.order
                    };
                    let expected = host.expected(&ord, Some(live.id));
                    let mut copy = gate.clone();
                    let full = resize(&mut copy, ACCT, &host, &live, qty).map(|h| settle(&mut copy, h));
                    let hold = resize(&mut gate, ACCT, &host, &live, qty);
                    prop_assert_eq!(hold.as_ref().map(AdmissionHold::reserved_cash).map_err(|e| *e), full);
                    prop_assert_eq!(hold.as_ref().map(|_| ()).map_err(|e| *e), expected);
                    if let Ok(hold) = hold {
                        if commit {
                            gate.commit(hold, OrderId(live.id));
                            host.live[k].left = qty;
                            host.live[k].order = ord;
                        } else {
                            gate.rollback(hold);
                        }
                    }
                }
                Op::Fill(k, qty) if !host.live.is_empty() => {
                    let k = k % host.live.len();
                    let live = host.live[k];
                    let i = live.order.instrument_id.0;
                    let qty = qty.min(live.left);
                    let covered = host.line(i, None, None).reserve();
                    let before = host.total();
                    let (realized, taken, shortfall) = host.fill(
                        &gate, i, live.order.side, qty, live.order.limit_price_ticks, 0,
                    );
                    prop_assert!(taken <= covered, "{} above the reserve {}", taken, covered);
                    prop_assert_eq!(host.total(), before + realized + shortfall);
                    gate.on_fill(OrderId(live.id), qty, 0, 0);
                    host.live[k].left -= qty;
                    if host.live[k].left == 0 {
                        gate.release(OrderId(live.id));
                        host.live.remove(k);
                    }
                }
                Op::PendingCancel(k) if !host.live.is_empty() => {
                    let id = host.live[k % host.live.len()].id;
                    gate.mark_pending_cancel(OrderId(id)).unwrap();
                }
                Op::Release(k) if !host.live.is_empty() => {
                    let live = host.live.remove(k % host.live.len());
                    gate.release(OrderId(live.id));
                }
                Op::Mark(i, mark) => {
                    host.books[i as usize].mark = mark;
                    gate.update_mark(InstrumentId(i), mark, mark);
                }
                Op::Mode(i, k) => {
                    let book = host.books[i as usize];
                    let in_use = book.lots != 0
                        || host.live.iter().any(|o| o.order.instrument_id.0 == i);
                    let expected = if in_use && book.mode != mode_of(k) {
                        Err(RejectReason::MarginModeInUse)
                    } else {
                        host.books[i as usize].mode = mode_of(k);
                        Ok(())
                    };
                    prop_assert_eq!(
                        gate.set_margin_mode(ACCT, InstrumentId(i), mode_of(k), &host),
                        expected
                    );
                }
                Op::Deposit(i, amount) => {
                    let book = host.books[i as usize];
                    let allowed = gate.check_isolated_deposit(
                        ACCT, InstrumentId(i), amount, &host, &ZeroFeeModel, None,
                    );
                    let fits = book.mode.is_isolated()
                        && book.lots != 0
                        && host.pool_free(None) >= amount;
                    prop_assert_eq!(allowed.is_ok(), fits);
                    if fits {
                        host.cash -= amount;
                        host.books[i as usize].margin += amount;
                    }
                }
                _ => {}
            }
            host.publish();
            compare(&mut gate, &host);
            compare(&mut gate.clone(), &host);
        }
    }

    // Acceptance 5 and 6: every unit is somewhere after any fill, and nothing stays at the end.
    #[test]
    fn collateral_is_conserved(
        fills in prop::collection::vec(
            (any::<bool>(), 1_u64..40, 500_u128..1_500, -50_i128..50, 800_u128..1_200),
            1..40,
        ),
        strict in any::<bool>(),
    ) {
        let mut gate = new_gate();
        let mut host = Host::new(1_000_000);
        host.books[1].mode = if strict { MarginMode::IsolatedNoWithdrawal } else { MarginMode::Isolated };
        host.publish();
        gate.set_margin_mode(ACCT, InstrumentId(1), host.books[1].mode, &host).unwrap();
        for (buy, qty, price, fee, mark) in fills {
            host.books[1].mark = mark;
            let before = host.total();
            let (realized, _, shortfall) = host.fill(&gate, 1, side_of(buy), qty, price, fee);
            prop_assert!(shortfall >= 0);
            prop_assert_eq!(host.total(), before + realized - fee + shortfall);
        }
        // Close in two steps.
        while host.books[1].lots != 0 {
            let lots = host.books[1].lots;
            let before = host.total();
            let qty = lots.unsigned_abs().div_ceil(2);
            let (realized, taken, shortfall) =
                host.fill(&gate, 1, side_of(lots < 0), qty, 1_000, 3);
            prop_assert_eq!(taken, 0);
            prop_assert_eq!(host.total(), before + realized - 3 + shortfall);
        }
        prop_assert_eq!((host.books[1].margin, host.books[1].cost), (0, 0));
        prop_assert_eq!(host.total(), host.cash);
    }

    // Acceptance 1: isolated positions of one account change nothing in a cross-only account.
    #[test]
    fn cross_only_accounts_do_not_change(ops in ops(), cash in 0_i128..8_000) {
        const OTHER: AccountId = AccountId(2);
        let mut plain = new_gate();
        let mut mixed = new_gate();
        let mut noise = Host::new(1_000_000);
        for i in 0..INSTRUMENTS {
            noise.books[i as usize].mode = MarginMode::Isolated;
            mixed.restore_margin_mode(OTHER, InstrumentId(i), MarginMode::Isolated).unwrap();
        }
        noise.publish();
        let mut host = Host::new(cash);
        let mut next_id = 1_u64;
        for (op, commit) in ops {
            if let Op::Reserve(i, buy, qty, price) = op {
                let mark = host.books[i as usize].mark;
                let ord = NewOrderInput {
                    mark_price_ticks: mark,
                    index_price_ticks: mark,
                    ..order(i, side_of(buy), qty, price)
                };
                let other = reserve(&mut mixed, OTHER, &noise, &ord).unwrap();
                mixed.commit(other, OrderId(1_000_000 + next_id));
                match (reserve(&mut plain, ACCT, &host, &ord), reserve(&mut mixed, ACCT, &host, &ord)) {
                    (Ok(a), Ok(b)) => {
                        prop_assert_eq!(a.reserved_cash(), b.reserved_cash());
                        if commit {
                            plain.commit(a, OrderId(next_id));
                            mixed.commit(b, OrderId(next_id));
                            host.live.push(Live { id: next_id, order: ord, left: qty });
                            next_id += 1;
                        } else {
                            plain.rollback(a);
                            mixed.rollback(b);
                        }
                    }
                    (a, b) => prop_assert_eq!(a.err(), b.err()),
                }
            } else if let Op::Fill(k, qty) = op && !host.live.is_empty() {
                let k = k % host.live.len();
                let live = host.live[k];
                let qty = qty.min(live.left);
                host.fill(&plain, live.order.instrument_id.0, live.order.side, qty,
                    live.order.limit_price_ticks, 0);
                plain.on_fill(OrderId(live.id), qty, 0, 0);
                mixed.on_fill(OrderId(live.id), qty, 0, 0);
                host.live[k].left -= qty;
                if host.live[k].left == 0 {
                    plain.release(OrderId(live.id));
                    mixed.release(OrderId(live.id));
                    host.live.remove(k);
                }
            } else if let Op::Mark(i, mark) = op {
                host.books[i as usize].mark = mark;
                plain.update_mark(InstrumentId(i), mark, mark);
                mixed.update_mark(InstrumentId(i), mark, mark);
            }
            host.publish();
            prop_assert_eq!(plain.account_reserved(ACCT), mixed.account_reserved(ACCT));
            prop_assert_eq!(plain.pool_requirement(ACCT, POOL), mixed.pool_requirement(ACCT, POOL));
        }
    }
}

#[cfg(feature = "margin")]
mod oracle {
    use super::*;
    use risk_rs::{FillSubsetSemantics, LinearMarginTier, MarginOracle, MarginRsOracle};

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(128))]

        // Acceptance 4: the incremental evaluator and the full margin oracle decide the same.
        #[test]
        fn oracle_and_incremental_path_agree(ops in ops(), cash in 0_i128..8_000) {
            let table = [LinearMarginTier { floor_notional: 0, im_bps: 1_000, mm_bps: 500 }];
            let oracle =
                MarginRsOracle::new(&table, 0, FillSubsetSemantics::WorstCaseFillSubset).unwrap();
            let oracle: &dyn MarginOracle = &oracle;
            let mut gate = new_gate();
            let mut host = Host::new(cash);
            let mut next_id = 1_u64;
            for (op, _) in ops {
                match op {
                    Op::Reserve(i, buy, qty, price) => {
                        let mark = host.books[i as usize].mark;
                        let ord = NewOrderInput {
                            mark_price_ticks: mark,
                            index_price_ticks: mark,
                            ..order(i, side_of(buy), qty, price)
                        };
                        let expected = host.expected(&ord, None);
                        let closing = host.books[i as usize].lots.signum()
                            == if buy { -1 } else { 1 };
                        let mut copy = gate.clone();
                        let full = copy
                            .reserve(
                                &ctx(ACCT, i), &ord, &host, &host, &ZeroFeeModel, Some(oracle),
                                None, TimestampNs(1),
                            )
                            .map(|hold| copy.rollback(hold));
                        // With an oracle, a reduction also has to lower the requirement.
                        if !closing {
                            prop_assert_eq!(full, expected);
                        }
                        if let Ok(hold) = reserve(&mut gate, ACCT, &host, &ord) {
                            gate.commit(hold, OrderId(next_id));
                            host.live.push(Live { id: next_id, order: ord, left: qty });
                            next_id += 1;
                        }
                    }
                    Op::Fill(k, qty) if !host.live.is_empty() => {
                        let k = k % host.live.len();
                        let live = host.live[k];
                        let qty = qty.min(live.left);
                        host.fill(&gate, live.order.instrument_id.0, live.order.side, qty,
                            live.order.limit_price_ticks, 0);
                        gate.on_fill(OrderId(live.id), qty, 0, 0);
                        host.live[k].left -= qty;
                        if host.live[k].left == 0 {
                            gate.release(OrderId(live.id));
                            host.live.remove(k);
                        }
                    }
                    Op::Mark(i, mark) => {
                        host.books[i as usize].mark = mark;
                        gate.update_mark(InstrumentId(i), mark, mark);
                    }
                    Op::Mode(i, k) => {
                        let accepted = gate
                            .set_margin_mode(ACCT, InstrumentId(i), mode_of(k), &host)
                            .is_ok();
                        if accepted {
                            host.books[i as usize].mode = mode_of(k);
                        }
                    }
                    _ => {}
                }
                host.publish();
                let buckets = (0..INSTRUMENTS)
                    .filter(|&i| host.books[i as usize].mode.is_isolated())
                    .map(|i| MarginBucket::Isolated(InstrumentId(i)))
                    .chain([MarginBucket::Pool(POOL)]);
                for bucket in buckets {
                    let fast = gate.bucket_margin(ACCT, bucket, &host, &ZeroFeeModel, None);
                    let full = gate.clone()
                        .bucket_margin(ACCT, bucket, &host, &ZeroFeeModel, Some(oracle));
                    prop_assert_eq!(fast, full);
                }
            }
        }
    }
}
