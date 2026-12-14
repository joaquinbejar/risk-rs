# risk-go

Idiomatic, zero-allocation Go bindings (CGo over `risk_ffi` C11 ABI `0.1`) for the `risk-core` deterministic integer risk engine.

## Requirements

- Go `1.22+`
- `pkg-config` configured to resolve `risk_ffi` (`risk-ffi/risk_ffi.pc.in`)
- Built `librisk_ffi` shared or static library (`cargo build -p risk-ffi`)

## Quick Test & Benchmark

From the repository root:

```sh
make go-test
make go-bench
```

## Design Highlights

- **ABI `0.1` guard (`sync.Once`):** Verifies `major == 0 && minor == 1` once on first constructor or stateless helper call.
- **Copy-safe handles & idempotent `Close()`:** All handles share an unexported heap state pointer (`Close()` is safe on zero-value or copied handles). Callers must `defer h.Close()`.
- **Same-call TLS error capture:** Errors are captured on the same OS thread inside the FFI shim and copied immediately into immutable Go strings.
- **Zero Go heap allocations on hot paths:** Steady-state `PreTradeGate.Evaluate`, `RingWindow.Check`, `CheckOTR`, and `AdmissionGate.Reserve`/`Commit`/`Release` (with `AdmissionScratch`) allocate 0 Go heap objects (`GOEXPERIMENT=cgocheck2` and `-race` verified).
