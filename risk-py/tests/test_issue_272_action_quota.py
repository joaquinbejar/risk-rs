"""Issue #272: action quota that grows with traded volume."""

import pytest

import risk_rs as risk
from risk_rs import QuotaActionClass as Class


def make_quota(**kwargs: int) -> risk.ActionQuota:
    return risk.ActionQuota(100, 1, 10, cancel_extra=50, cancel_multiplier=2, **kwargs)


def test_ceilings_and_whole_batches() -> None:
    quota = make_quota(reserve=10)
    over = [(Class.Ordinary, 90), (Class.RiskReducing, 10), (Class.Cancel, 51)]
    verdict = quota.try_consume(1, over)
    assert verdict.reason == risk.RejectReason.ActionQuotaExceeded
    assert risk.RejectReason.ActionQuotaExceeded == 35
    assert quota.status().used == 0

    exact = [(Class.Ordinary, 90), (Class.RiskReducing, 10), (Class.Cancel, 50)]
    assert quota.check(1, exact).is_approved()
    assert quota.try_consume(1, exact).is_approved()
    assert [quota.remaining(c) for c in (Class.Ordinary, Class.RiskReducing, Class.Cancel)] == [
        0,
        0,
        0,
    ]


def test_credit_and_resync() -> None:
    quota = make_quota()
    for ts in range(1, 11):
        assert quota.record_fill(ts, ts, 1)
    assert quota.status().limit == 101
    assert quota.resync(20, 15, 40, traded_notional=200)
    assert not quota.resync(20, 15, 99, traded_notional=999)
    assert not quota.record_fill(21, 15, 10)
    assert (quota.status().used, quota.status().limit) == (40, 120)
    assert quota.resync(30, 30, 1, limit=500)
    assert quota.status().limit == 500
    with pytest.raises(ValueError):
        quota.resync(40, 40, 1)


def test_invalid_input_and_recovery() -> None:
    with pytest.raises(risk.InvalidConfigError):
        risk.ActionQuota(1, 1, 0)
    quota = make_quota(recovery_interval_ns=100)
    with pytest.raises(risk.InvalidInputError):
        quota.try_consume(1, [])
    assert quota.try_consume(1, [(Class.Ordinary, 100)]).is_approved()
    assert quota.status().recovery_at == 101
    assert not quota.try_consume(100, [(Class.Ordinary, 1)]).is_approved()
    assert quota.try_consume(101, [(Class.Ordinary, 1)]).is_approved()
