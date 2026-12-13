from concurrent.futures import ThreadPoolExecutor
import math

import pytest
import risk_rs as risk


def test_parametric_and_cornish_fisher_var() -> None:
    cov = risk.CovarianceMatrix([[0.04, 0.01], [0.01, 0.09]])
    report = risk.parametric_var_es([0.001, 0.002], cov, [0.5, 0.5], 0.99)
    assert report.var > 0.0
    assert report.expected_shortfall >= report.var
    assert math.isclose(sum(report.component_var), report.var, rel_tol=1e-12, abs_tol=1e-12)

    cf = risk.cornish_fisher_var(0.0, 0.02, -0.2, 0.5, 0.99)
    assert cf > 0.0

    with pytest.raises(risk.NonMonotoneExpansionError):
        risk.cornish_fisher_var(0.0, 0.02, 2.5, 0.0, 0.99)


def test_covariance_shrinkage_psd_and_cholesky() -> None:
    panel = [
        [0.01, 0.02, -0.01],
        [-0.02, -0.01, 0.01],
        [0.015, 0.01, 0.005],
        [-0.005, 0.002, -0.004],
        [0.008, -0.003, 0.012],
    ]
    sample = risk.sample_covariance(panel)
    ewma = risk.ewma_covariance(panel, 0.94)
    lw_id, delta_id = risk.ledoit_wolf_scaled_identity(panel)
    lw_cc, delta_cc, _ = risk.ledoit_wolf_constant_correlation(panel)

    assert sample.dim == 3
    assert ewma.dim == 3
    assert 0.0 <= delta_id <= 1.0
    assert 0.0 <= delta_cc <= 1.0

    lower = risk.cholesky_lower(lw_id)
    assert len(lower) == 9

    indef = risk.CovarianceMatrix.from_flat(2, [1.0, 2.0, 2.0, 1.0])
    with pytest.raises(risk.NotPositiveDefiniteError):
        risk.cholesky_lower(indef)
    psd = risk.project_psd_jacobi(indef, floor_eig=1e-6)
    assert len(risk.cholesky_lower(psd)) == 4


def test_historical_fhs_mc_and_pricer() -> None:
    panel = [
        [-0.05, -0.02],
        [0.01, 0.02],
        [-0.03, -0.01],
        [0.02, 0.01],
        [-0.01, -0.04],
        [0.015, 0.005],
    ]
    h_rep = risk.historical_var_es(panel, [0.6, 0.4], 0.80)
    fhs_rep = risk.filtered_historical_var_es(panel, [0.6, 0.4], 0.80, 0.94)
    assert h_rep.expected_shortfall >= h_rep.var
    assert fhs_rep.expected_shortfall >= fhs_rep.var

    # Flat panel parity
    flat = [x for row in panel for x in row]
    h_flat = risk.historical_var_es(flat, [0.6, 0.4], 0.80, t_obs=6, n_assets=2)
    assert h_flat == h_rep

    cov = risk.CovarianceMatrix([[0.04, 0.01], [0.01, 0.04]])
    mc1 = risk.monte_carlo_var_es([0.0, 0.0], cov, [0.5, 0.5], 500, 0.95, seed=42)
    mc2 = risk.monte_carlo_var_es([0.0, 0.0], cov, [0.5, 0.5], 500, 0.95, seed=42)
    assert mc1 == mc2

    mc_nl = risk.monte_carlo_var_es(
        [0.0, 0.0],
        cov,
        [0.5, 0.5],
        200,
        0.95,
        seed=7,
        pricer=lambda r: -(0.5 * r[0] + 0.5 * r[1]) + 0.1 * (r[0] ** 2),
    )
    assert mc_nl.expected_shortfall >= mc_nl.var


def test_sizing_evt_drawdown_and_multithreaded_gil_release() -> None:
    cov = risk.CovarianceMatrix([[0.04, 0.01], [0.01, 0.09]])
    kw = risk.kelly_weights([0.05, 0.08], cov, fraction=0.5)
    assert len(kw) == 2

    rp = risk.risk_parity_weights(cov)
    assert math.isclose(sum(rp), 1.0, rel_tol=1e-9)
    assert all(w > 0.0 for w in rp)

    assert math.isclose(risk.volatility_target_scale(0.2, 0.1, 2.0), 0.5)

    losses = [0.01 * i for i in range(1, 31)]
    fit = risk.fit_gpd_pot(losses, threshold=0.20)
    var, es = risk.evt_var_es(fit, 0.99)
    assert es >= var

    dd = risk.compute_drawdown_metrics([100.0, 110.0, 99.0, 105.0, 120.0], periods_per_year=252.0)
    assert math.isclose(dd.max_drawdown, 0.10, rel_tol=1e-12)
    assert dd.max_drawdown_duration == 2

    with ThreadPoolExecutor(max_workers=4) as pool:
        futs = [
            pool.submit(risk.monte_carlo_var_es, [0.0, 0.0], cov, [0.5, 0.5], 1000, 0.95, 123)
            for _ in range(4)
        ]
        results = [f.result() for f in futs]
    assert all(r == results[0] for r in results)
