# risk-rs (Python Bindings)

Deterministic, sans-I/O pre-trade, transactional admission, portfolio Greeks/stress, and quantitative tail-risk analytics for Python, backed directly by the `risk-rs` Rust crates (`risk-core`, `risk-portfolio`, `risk-analytics`) via PyO3 + maturin.

## Installation (from source)

```bash
cd risk-py
maturin develop --release
```

## Quick Example

```python
import risk_rs as risk

gate = risk.PreTradeGate()
gate.set_limits(1, risk.OrderLimits(max_order_qty=10, max_position_abs=20))
verdict = gate.evaluate(
    risk.OrderCheckInput(instrument_id=1, side=risk.Side.Buy, qty=5, current_position=0)
)
assert verdict.is_approved()
```
