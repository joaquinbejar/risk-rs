//! Issue #278: auto-deleveraging exposure indicator and alert.

use core::cmp::Ordering;

use risk_rs::{
    AccountExposureView, AccountId, AdlExposure, AdlFormula, AdlIndex, AdlIndicator, AdlMonitor,
    AdlMonitorConfig, AdlRaisedPosition, AdlThreshold, AdlThresholds, AdmissionGate,
    AdmissionGateConfig, InstrumentId, InstrumentKind, IsolatedMargin, LinearTierTable,
    MarginBucket, MarginMode, PoolId, PositionEntry, RiskError, Side, ZeroFeeModel, adl_indicator,
};

use AdlFormula::{MarkToEntry, ProfitToEntry};

const ACCT: AccountId = AccountId(1);
const POOL: PoolId = PoolId::DEFAULT;
const X: u64 = 1;
const Y: u64 = 2;

fn position(instrument: u64, lots: i64, basis: i128, mark: u128) -> PositionEntry {
    PositionEntry {
        instrument_id: InstrumentId(instrument),
        kind: InstrumentKind::LinearFutureOrPerp,
        position_lots: lots,
        basis_quanta: basis,
        mark_price_ticks: mark,
        index_price_ticks: mark,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
    }
}

fn index(formula: AdlFormula, position: &PositionEntry, account_value: i128) -> AdlIndex {
    match adl_indicator(formula, position, account_value).unwrap() {
        AdlIndicator::Index(index) => index,
        other => panic!("expected an index, got {other:?}"),
    }
}

fn fraction(formula: AdlFormula, position: &PositionEntry, account_value: i128) -> (u128, u128) {
    index(formula, position, account_value)
        .to_fraction()
        .unwrap()
}

fn thresholds(raise: u64, clear: u64) -> AdlThresholds {
    AdlThresholds::new(
        AdlThreshold::new(raise, 1).unwrap(),
        AdlThreshold::new(clear, 1).unwrap(),
    )
    .unwrap()
}

/// Raises at 4 and re-arms at 2.
fn monitor(formula: AdlFormula) -> AdlMonitor {
    let config = AdlMonitorConfig {
        formula,
        thresholds: thresholds(4, 2),
    };
    AdlMonitor::new(config, 8).unwrap()
}

/// A long bought at 100 and marked at 200: notional 2000 and price factor 2, so the published
/// index is `4000 / account_value`.
fn long(instrument: u64, account_value: i128) -> AdlExposure {
    AdlExposure {
        account: ACCT,
        pool: POOL,
        position: position(instrument, 10, 1_000, 200),
        account_value_quanta: account_value,
    }
}

const AT_RAISE: i128 = 1_000;
const BETWEEN: i128 = 1_333;
const AT_CLEAR: i128 = 2_000;

/// One cross long on `X` and one isolated long on `Y`.
struct Host {
    cross: Vec<PositionEntry>,
    isolated: IsolatedMargin,
}

impl AccountExposureView for Host {
    fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(600)
    }
    fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(600)
    }
    fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn position_lots(&self, _: AccountId, instrument: InstrumentId) -> Result<i64, RiskError> {
        Ok(if instrument == InstrumentId(Y) {
            self.isolated.position_lots()
        } else {
            self.cross.iter().map(|p| p.position_lots).sum()
        })
    }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> {
        Ok(&self.cross)
    }
    fn isolated_margin(&self, _: AccountId, _: InstrumentId) -> Result<IsolatedMargin, RiskError> {
        Ok(self.isolated)
    }
}

// --- Acceptance 1: values against a hand calculation ---

#[test]
fn cross_and_isolated_positions_match_the_hand_calculation() {
    let mut host = Host {
        cross: vec![],
        isolated: IsolatedMargin::default(),
    };
    let mut gate = AdmissionGate::new(
        AdmissionGateConfig::default(),
        LinearTierTable::flat(1_000, 500, 1).unwrap(),
    )
    .unwrap()
    .0;
    gate.set_margin_mode(ACCT, InstrumentId(Y), MarginMode::Isolated, &host)
        .unwrap();

    // Cross: 10 lots from 100 to 120, equity of the pool 600.
    // (120 / 100) * (1200 / 600) = 12/5; with the profit, (200 / 1000) * 2 = 2/5.
    host.cross = vec![position(X, 10, 1_000, 120)];
    // Isolated: 4 lots of 3/2 from 100 to 150, equity of the position 450.
    // (150 / 100) * (900 / 450) = 3; with the profit, (300 / 600) * 2 = 1.
    let mut isolated = position(Y, 4, 600, 150);
    (isolated.contract_num, isolated.contract_den) = (3, 2);
    host.isolated = IsolatedMargin {
        collateral_quanta: 450,
        position: Some(isolated),
    };

    for (position, bucket, published, by_profit) in [
        (host.cross[0], MarginBucket::Pool(POOL), (12, 5), (2, 5)),
        (
            isolated,
            MarginBucket::Isolated(InstrumentId(Y)),
            (3, 1),
            (1, 1),
        ),
    ] {
        assert_eq!(
            gate.margin_bucket(ACCT, position.instrument_id),
            Some(bucket)
        );
        let equity = gate
            .bucket_margin(ACCT, bucket, &host, &ZeroFeeModel, None)
            .unwrap()
            .collateral_quanta;
        assert_eq!(fraction(MarkToEntry, &position, equity), published);
        assert_eq!(fraction(ProfitToEntry, &position, equity), by_profit);
    }
}

#[test]
fn a_notional_that_is_not_whole_is_not_rounded() {
    // One lot of 1/3 marked at 10 with a basis of 3: (10/9) * ((10/3) / 2) = 50/27.
    let mut p = position(X, 1, 3, 10);
    p.contract_den = 3;
    assert_eq!(fraction(MarkToEntry, &p, 2), (50, 27));
    assert_eq!(fraction(ProfitToEntry, &p, 2), (5, 27));
    let index = index(MarkToEntry, &p, 2);
    assert_eq!(index.price_factor(), (10, 9));
    assert_eq!(index.leverage_factor(), (5, 3));
}

#[test]
fn a_short_needs_the_formula_with_the_profit() {
    // 10 lots sold at 100 and marked at 80: (200 / 1000) * (800 / 400) = 2/5.
    for basis in [1_000, -1_000] {
        let p = position(X, -10, basis, 80);
        assert_eq!(fraction(ProfitToEntry, &p, 400), (2, 5));
        assert_eq!(
            adl_indicator(MarkToEntry, &p, 400),
            Ok(AdlIndicator::NotDefined)
        );
    }
}

// --- Acceptance 2: explicit results instead of a division error ---

#[test]
fn every_case_without_an_index_is_explicit() {
    let winner = position(X, 10, 1_000, 120);
    let loser = position(X, 10, 1_000, 100);
    for formula in [MarkToEntry, ProfitToEntry] {
        for account_value in [0, -1, i128::MIN] {
            assert_eq!(
                adl_indicator(formula, &winner, account_value),
                Ok(AdlIndicator::NonPositiveAccountValue)
            );
        }
        assert_eq!(
            adl_indicator(formula, &position(X, 10, 0, 120), 600),
            Ok(AdlIndicator::ZeroEntryPrice)
        );
        assert_eq!(
            adl_indicator(formula, &loser, 600),
            Ok(AdlIndicator::NotInProfit)
        );
        assert_eq!(
            adl_indicator(formula, &position(X, 0, 0, 0), 0),
            Ok(AdlIndicator::Flat)
        );
    }
    assert_eq!(
        adl_indicator(ProfitToEntry, &position(X, -10, 1_000, 100), 600),
        Ok(AdlIndicator::NotInProfit)
    );
}

#[test]
fn invalid_inputs_are_errors() {
    let ok = position(X, 10, 1_000, 120);
    let mut cases = [ok; 5];
    cases[0].mark_price_ticks = 0;
    cases[1].lot_size = 0;
    cases[2].contract_num = 0;
    cases[3].contract_den = 0;
    cases[4].basis_quanta = -1_000;
    for case in cases {
        assert!(matches!(
            adl_indicator(MarkToEntry, &case, 600),
            Err(RiskError::InvalidInput(_))
        ));
    }
    let mut huge = ok;
    huge.mark_price_ticks = u128::MAX;
    assert_eq!(
        adl_indicator(MarkToEntry, &huge, 600),
        Err(RiskError::ArithmeticOverflow)
    );
}

#[test]
fn comparisons_stay_exact_when_the_fraction_does_not_fit() {
    // mark = 2^120 + 1 and basis = 2^120: the numerator needs more than 128 bits.
    let big = 1_u128 << 120;
    let index = index(MarkToEntry, &position(X, 1, 1 << 120, big + 1), 1 << 120);
    assert_eq!(index.to_fraction(), Err(RiskError::ArithmeticOverflow));
    let one = AdlThreshold::new(1, 1).unwrap();
    assert_eq!(index.cmp_threshold(one), Ordering::Greater);
    let above = AdlThreshold::new(u64::MAX, u64::MAX - 1).unwrap();
    assert_eq!(index.cmp_threshold(above), Ordering::Less);
}

// --- Acceptance 3: hysteresis ---

#[test]
fn the_alert_is_reported_once_until_it_is_armed_again() {
    let mut m = monitor(MarkToEntry);
    let mut step = |account_value| {
        let u = m.observe(&long(X, account_value)).unwrap();
        (u.alert.is_some(), u.raised)
    };
    assert_eq!(step(BETWEEN), (false, false), "not reached yet");
    assert_eq!(step(AT_RAISE), (true, true));
    for account_value in [BETWEEN, AT_RAISE, 1, BETWEEN, AT_CLEAR - 1] {
        assert_eq!(step(account_value), (false, true));
    }
    assert_eq!(step(AT_CLEAR), (false, false), "re-armed without a report");
    assert_eq!(step(BETWEEN), (false, false));
    assert_eq!(step(AT_RAISE), (true, true));
}

#[test]
fn the_alert_names_the_position_and_its_index() {
    let mut m = monitor(MarkToEntry);
    let update = m.observe(&long(X, AT_RAISE)).unwrap();
    let alert = update.alert.unwrap();
    assert_eq!(
        alert.position,
        AdlRaisedPosition {
            account: ACCT,
            pool: POOL,
            instrument: InstrumentId(X),
            side: Side::Buy,
        }
    );
    assert_eq!(alert.index.to_fraction(), Ok((4, 1)));
    assert_eq!(update.indicator, AdlIndicator::Index(alert.index));
}

#[test]
fn results_without_an_index() {
    let mut m = monitor(MarkToEntry);
    m.observe(&long(X, AT_RAISE)).unwrap();
    // The exposure is unknown: the alert neither repeats nor disappears.
    let mut no_entry = long(X, AT_RAISE);
    no_entry.position.basis_quanta = 0;
    for exposure in [long(X, 0), no_entry] {
        let update = m.observe(&exposure).unwrap();
        assert!(update.raised && update.alert.is_none());
    }
    // Without profit the position is not a candidate: the alert is armed again.
    let mut loss = long(X, AT_RAISE);
    loss.position.mark_price_ticks = 100;
    assert!(!m.observe(&loss).unwrap().raised);
    assert!(m.observe(&long(X, AT_RAISE)).unwrap().alert.is_some());
}

#[test]
fn a_position_can_have_its_own_thresholds() {
    let mut m = monitor(MarkToEntry);
    let wide = thresholds(40, 20);
    assert!(!m.observe_with(&long(X, AT_RAISE), wide).unwrap().raised);
    assert!(m.observe_with(&long(X, 100), wide).unwrap().raised);
    assert!(m.observe(&long(Y, AT_RAISE)).unwrap().raised);
    assert!(!m.observe_with(&long(X, 200), wide).unwrap().raised);
}

// --- Acceptance 4: independent state ---

#[test]
fn instruments_accounts_and_pools_do_not_share_state() {
    let mut m = monitor(MarkToEntry);
    assert!(m.observe(&long(X, AT_RAISE)).unwrap().alert.is_some());
    assert!(!m.is_raised(ACCT, POOL, InstrumentId(Y)));
    assert!(m.observe(&long(Y, AT_RAISE)).unwrap().alert.is_some());
    let other_account = AdlExposure {
        account: AccountId(2),
        ..long(X, AT_RAISE)
    };
    let other_pool = AdlExposure {
        pool: PoolId(7),
        ..long(X, AT_RAISE)
    };
    assert!(m.observe(&other_account).unwrap().alert.is_some());
    assert!(m.observe(&other_pool).unwrap().alert.is_some());

    m.observe(&long(X, AT_CLEAR)).unwrap();
    assert!(!m.is_raised(ACCT, POOL, InstrumentId(X)));
    assert!(m.is_raised(ACCT, POOL, InstrumentId(Y)));
    assert!(m.is_raised(AccountId(2), POOL, InstrumentId(X)));
    assert!(m.is_raised(ACCT, PoolId(7), InstrumentId(X)));
}

// --- Acceptance 5: close and flip ---

#[test]
fn a_close_resets_the_state() {
    let mut m = monitor(MarkToEntry);
    m.observe(&long(X, AT_RAISE)).unwrap();
    let mut closed = long(X, AT_RAISE);
    closed.position.position_lots = 0;
    let update = m.observe(&closed).unwrap();
    assert_eq!(update.indicator, AdlIndicator::Flat);
    assert!(!update.raised && m.raised().is_empty());
    // The new position starts armed: between the thresholds it is not raised.
    assert!(!m.observe(&long(X, BETWEEN)).unwrap().raised);

    m.observe(&long(X, AT_RAISE)).unwrap();
    assert!(m.reset(ACCT, POOL, InstrumentId(X)));
    assert!(!m.reset(ACCT, POOL, InstrumentId(X)));
    assert!(m.observe(&long(X, AT_RAISE)).unwrap().alert.is_some());
}

#[test]
fn a_flip_resets_the_state() {
    // A short from 200 to 100: (1000 / 2000) * (1000 / value) = 500 / value.
    let short = |account_value| AdlExposure {
        position: position(X, -10, 2_000, 100),
        ..long(X, account_value)
    };
    // A long from 100 to 200: (1000 / 1000) * (2000 / value) = 2000 / value.
    let mut m = monitor(ProfitToEntry);
    assert!(m.observe(&long(X, 500)).unwrap().alert.is_some());
    let between = m.observe(&short(166)).unwrap();
    assert!(
        !between.raised,
        "the alert of the long does not pass to the short"
    );
    assert!(m.raised().is_empty());

    // A flip straight into the alert zone is a new alert.
    assert!(m.observe(&long(X, 500)).unwrap().alert.is_some());
    let alert = m.observe(&short(125)).unwrap().alert.unwrap();
    assert_eq!(alert.position.side, Side::Sell);
    assert_eq!(m.raised(), [alert.position]);

    // Also when the formula does not cover the new side.
    let mut m = monitor(MarkToEntry);
    m.observe(&long(X, AT_RAISE)).unwrap();
    let update = m.observe(&short(125)).unwrap();
    assert_eq!(update.indicator, AdlIndicator::NotDefined);
    assert!(!update.raised && m.raised().is_empty());
}

// --- Constraints ---

#[test]
fn a_failed_observation_changes_nothing() {
    let config = *monitor(MarkToEntry).config();
    assert!(AdlMonitor::new(config, 0).is_err());
    let mut m = AdlMonitor::new(config, 1).unwrap();
    m.observe(&long(X, AT_RAISE)).unwrap();
    let before = m.clone();
    assert!(matches!(
        m.observe(&long(Y, AT_RAISE)),
        Err(RiskError::InvalidInput(_))
    ));
    let mut bad = long(X, AT_CLEAR);
    bad.position.lot_size = 0;
    assert!(m.observe(&bad).is_err());
    assert_eq!(m, before);
    // Only raised alerts use the capacity.
    assert!(!m.observe(&long(Y, BETWEEN)).unwrap().raised);
    m.observe(&long(X, AT_CLEAR)).unwrap();
    assert!(m.observe(&long(Y, AT_RAISE)).unwrap().raised);
}

#[test]
fn thresholds_need_a_gap() {
    let t = |n, d| AdlThreshold::new(n, d).unwrap();
    assert!(AdlThreshold::new(1, 0).is_err());
    assert!(AdlThresholds::new(t(4, 1), t(4, 1)).is_err());
    assert!(AdlThresholds::new(t(2, 1), t(4, 1)).is_err());
    assert!(AdlThresholds::new(t(1, 3), t(333, 1_000)).is_ok());
    assert_eq!((t(6, 4).num(), t(6, 4).den()), (3, 2));
}

/// Deterministic sequence of observations over two accounts, two instruments, and both sides.
fn sequence() -> Vec<AdlExposure> {
    let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    (0..4_000)
        .map(|_| {
            let lots = next(7) as i64 - 3;
            let basis = i128::from(lots.unsigned_abs()) * 100;
            AdlExposure {
                account: AccountId(next(2)),
                position: position(next(2), lots, basis, u128::from(50 + next(150))),
                ..long(X, i128::from(next(400)) - 20)
            }
        })
        .collect()
}

#[test]
fn the_monitor_agrees_with_the_full_evaluation() {
    let mut m = monitor(ProfitToEntry);
    let limits = m.config().thresholds;
    let mut model = std::collections::BTreeMap::new();
    let mut alerts = 0;
    for e in sequence() {
        let update = m.observe(&e).unwrap();
        let full = adl_indicator(ProfitToEntry, &e.position, e.account_value_quanta).unwrap();
        assert_eq!(update.indicator, full);

        let key = (e.account, e.position.instrument_id);
        let long = e.position.position_lots > 0;
        let was = model.get(&key) == Some(&long);
        let now = match full {
            AdlIndicator::Index(i) if was => i.cmp_threshold(limits.clear()).is_gt(),
            AdlIndicator::Index(i) => i.cmp_threshold(limits.raise()).is_ge(),
            AdlIndicator::Flat | AdlIndicator::NotInProfit => false,
            _ => was,
        };
        if now {
            model.insert(key, long);
        } else {
            model.remove(&key);
        }
        assert_eq!(update.raised, now);
        assert_eq!(update.alert.is_some(), now && !was);
        assert_eq!(m.is_raised(e.account, POOL, e.position.instrument_id), now);
        alerts += u32::from(update.alert.is_some());
    }
    assert!(alerts > 20, "the sequence must raise alerts, got {alerts}");
}

#[test]
fn saved_state_continues_like_the_original() {
    let steps = sequence();
    let mut original = monitor(ProfitToEntry);
    let mut saved_with_alerts = 0;
    for (i, e) in steps.iter().enumerate() {
        original.observe(e).unwrap();
        if i % 7 != 0 {
            continue;
        }
        saved_with_alerts += u32::from(!original.raised().is_empty());
        let mut restored = AdlMonitor::new(*original.config(), original.max_raised()).unwrap();
        for position in original.raised() {
            restored.restore(*position).unwrap();
        }
        let mut replayed = monitor(ProfitToEntry);
        for e in &steps[..=i] {
            replayed.observe(e).unwrap();
        }
        assert_eq!(restored, original);
        assert_eq!(replayed, original);
        let mut expected = original.clone();
        for e in steps[i + 1..].iter().take(50) {
            let update = expected.observe(e);
            assert_eq!(restored.observe(e), update);
            assert_eq!(replayed.observe(e), update);
        }
    }
    assert!(saved_with_alerts > 20, "got {saved_with_alerts}");
}

#[cfg(feature = "serde")]
#[test]
fn serde_round_trip_and_checks() {
    let mut m = monitor(MarkToEntry);
    m.observe(&long(Y, AT_RAISE)).unwrap();
    let update = m.observe(&long(X, AT_RAISE)).unwrap();
    let json = serde_json::to_string(&m).unwrap();
    let restored: AdlMonitor = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, m);

    let parse = |v: &serde_json::Value| serde_json::from_value::<AdlMonitor>(v.clone());
    let good: serde_json::Value = serde_json::from_str(&json).unwrap();
    let mut unsorted = good.clone();
    unsorted["raised"].as_array_mut().unwrap().reverse();
    assert!(parse(&unsorted).is_err());
    let mut full = good.clone();
    full["max_raised"] = 1.into();
    assert!(parse(&full).is_err());
    let mut no_gap = good.clone();
    no_gap["config"]["thresholds"]["clear"]["num"] = 9.into();
    assert!(parse(&no_gap).is_err());
    let mut no_den = good;
    no_den["config"]["thresholds"]["raise"]["den"] = 0.into();
    assert!(parse(&no_den).is_err());

    let text = serde_json::to_string(&update.indicator).unwrap();
    assert_eq!(
        serde_json::from_str::<AdlIndicator>(&text).unwrap(),
        update.indicator
    );
    let zero = text.replace("\"price_den\":1", "\"price_den\":0");
    assert_ne!(zero, text);
    assert!(serde_json::from_str::<AdlIndicator>(&zero).is_err());
}
