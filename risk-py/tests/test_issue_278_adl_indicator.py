"""Issue #278: auto-deleveraging exposure indicator and alert."""

from fractions import Fraction

import pytest

import risk_rs as risk
from risk_rs import AdlFormula, AdlIndicatorKind, Side

THRESHOLDS = risk.AdlThresholds((4, 1), (2, 1))


def position(instrument: int = 7, lots: int = 10, basis: int = 1_000, mark: int = 200) -> risk.PositionEntry:
    return risk.PositionEntry(
        instrument, risk.InstrumentKind.LinearFutureOrPerp, lots, basis, mark
    )


def make_monitor(formula: AdlFormula = AdlFormula.MarkToEntry) -> risk.AdlMonitor:
    return risk.AdlMonitor(formula, THRESHOLDS, 4)


def test_exact_values() -> None:
    long = position(mark=120)
    published = risk.adl_indicator(AdlFormula.MarkToEntry, long, 600)
    assert published.kind == AdlIndicatorKind.Index
    assert published.to_fraction() == (12, 5)
    assert published.price_factor is not None and published.leverage_factor is not None
    assert Fraction(*published.price_factor) * Fraction(*published.leverage_factor) == Fraction(12, 5)
    assert risk.adl_indicator(AdlFormula.ProfitToEntry, long, 600).to_fraction() == (2, 5)

    short = position(lots=-10, mark=80)
    assert risk.adl_indicator(AdlFormula.ProfitToEntry, short, 400).to_fraction() == (2, 5)


@pytest.mark.parametrize(
    ("entry", "account_value", "kind"),
    [
        (position(lots=0), 600, AdlIndicatorKind.Flat),
        (position(basis=0), 600, AdlIndicatorKind.ZeroEntryPrice),
        (position(lots=-10), 600, AdlIndicatorKind.NotDefined),
        (position(mark=100), 600, AdlIndicatorKind.NotInProfit),
        (position(), 0, AdlIndicatorKind.NonPositiveAccountValue),
        (position(), -1, AdlIndicatorKind.NonPositiveAccountValue),
    ],
)
def test_explicit_results(
    entry: risk.PositionEntry, account_value: int, kind: AdlIndicatorKind
) -> None:
    result = risk.adl_indicator(AdlFormula.MarkToEntry, entry, account_value)
    assert result.kind == kind
    assert result.price_factor is None
    assert result.leverage_factor is None
    assert result.to_fraction() is None


def test_alert_with_hysteresis_and_reset() -> None:
    monitor = make_monitor()
    first = monitor.observe(1, position(), 1_000)
    assert first.raised
    assert first.alert == risk.AdlRaisedPosition(1, 7, Side.Buy)
    assert monitor.observe(1, position(), 1_333).alert is None
    assert monitor.is_raised(1, 7)
    assert not monitor.is_raised(1, 8)
    assert not monitor.observe(1, position(8), 1_333).raised
    assert not monitor.observe(1, position(), 2_000).raised
    assert monitor.observe(1, position(), 1_000).alert is not None
    assert not monitor.observe(1, position(lots=0), 1_000).raised
    assert monitor.observe(1, position(), 1_000, pool=3).alert == risk.AdlRaisedPosition(
        1, 7, Side.Buy, pool=3
    )
    assert monitor.reset(1, 7, 3)
    assert not monitor.reset(1, 7, 3)


def test_flip_is_a_new_alert() -> None:
    monitor = make_monitor(AdlFormula.ProfitToEntry)
    assert monitor.observe(1, position(), 500).alert is not None
    update = monitor.observe(1, position(lots=-10, basis=2_000, mark=100), 125)
    assert update.alert == risk.AdlRaisedPosition(1, 7, Side.Sell)


def test_own_thresholds_and_restore() -> None:
    monitor = make_monitor()
    wide = risk.AdlThresholds((40, 1), (20, 1))
    assert not monitor.observe(1, position(), 1_000, thresholds=wide).raised
    monitor.observe(1, position(), 1_000)
    restored = make_monitor()
    for entry in monitor.raised():
        restored.restore(entry)
    assert restored.raised() == monitor.raised()
    assert restored.observe(1, position(), 1_000).alert is None


def test_errors() -> None:
    with pytest.raises(risk.InvalidConfigError):
        risk.AdlThresholds((2, 1), (2, 1))
    with pytest.raises(risk.InvalidConfigError):
        risk.AdlMonitor(AdlFormula.MarkToEntry, THRESHOLDS, 0)
    with pytest.raises(risk.InvalidInputError):
        risk.adl_indicator(AdlFormula.MarkToEntry, position(mark=0), 1)
