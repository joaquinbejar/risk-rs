# Contributing to `risk-rs`

Thank you for your interest in contributing to `risk-rs`!

## Ground Rules

- Review [`rules/global_rules.md`](rules/global_rules.md) before making architectural or API changes.
- Keep `unsafe_code = "forbid"` and `missing_docs = "deny"` satisfied across all library crates, and `[lints.clippy] float_arithmetic = "deny"` on all integer-only crates (`risk-core`, `risk-portfolio`, `risk-rs`).
- Never introduce ambient I/O, wall-clock reads, `f64::mul_add` (FMA), or heap allocations on hot evaluation paths.
- Preserve deterministic reproducibility across platforms and keep public APIs cleanly documented (including `# Errors` sections on fallible functions).

## Verification Before Opening a PR

Run the full pre-push suite locally:

```sh
make pre-push
```

And for release-mode performance guards and full workspace checks:

```sh
cargo test --release --all-features --workspace --no-fail-fast --locked
cargo test -p risk-examples --all-features
```

## Crates.io Publish Order

When publishing the workspace crates to crates.io, publish in strict topological dependency order (wait for index visibility between tiers):

1. `risk-core`
2. `risk-portfolio` and `risk-analytics`
3. `risk-rs`

Verify crate tarballs beforehand with `make package-check` (ensures `LICENSE` is bundled and no private directories are included).

The Go module has its own tags (`risk-go/vX.Y.Z`). After that tag is published, update the version in the Go section of `README.md` and run `make go-version-check`, which compares it with the remote tags.

## Licensing & DCO

By submitting a pull request, you agree that your contributions will be licensed under the project's [MIT License](LICENSE) and conform to the Developer Certificate of Origin (DCO — sign commits with `git commit -s` when appropriate).
