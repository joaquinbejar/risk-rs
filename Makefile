MSRV ?= 1.90.0

.PHONY: fmt clippy msrv feature-matrix test release doc alloc-test hygiene bench throughput bench-check pre-push

fmt:
	cargo fmt --all -- --check

clippy:
	cargo clippy --all-targets --workspace -- -D warnings
	cargo clippy --all-targets --all-features --workspace -- -D warnings

msrv:
	@if ! rustup toolchain list | grep -q "^$(MSRV)"; then \
		echo "Rust $(MSRV) toolchain not installed; install with: rustup toolchain install $(MSRV)" >&2; \
		exit 1; \
	fi
	cargo +$(MSRV) check --workspace --locked
	cargo +$(MSRV) check --workspace --all-features --locked

feature-matrix:
	cargo check -p risk-core --no-default-features --locked
	cargo check -p risk-core --features serde --locked
	cargo check -p risk-portfolio --no-default-features --locked
	cargo check -p risk-portfolio --features serde --locked
	cargo check -p risk-portfolio --features margin --locked
	cargo check -p risk-portfolio --all-features --locked
	cargo check -p risk-analytics --no-default-features --locked
	cargo check -p risk-analytics --features serde --locked
	cargo check -p risk-rs --no-default-features --locked
	cargo check -p risk-rs --features serde --locked
	cargo check -p risk-rs --features decimal --locked
	cargo check -p risk-rs --features margin --locked
	cargo check -p risk-rs --features analytics --locked
	cargo check -p risk-rs --all-features --locked

test:
	cargo test --workspace --locked
	cargo test --all-features --workspace --locked

release:
	cargo test --release --all-features --workspace --no-fail-fast --locked

doc:
	RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps --locked

alloc-test:
	cd alloc-tests && cargo test --release --locked

hygiene:
	./scripts/check_public_hygiene.sh

bench:
	cargo bench -p risk-rs --all-features --bench core_bench

throughput:
	cargo bench -p risk-rs --all-features --bench throughput_bench

bench-check:
	cargo bench -p risk-rs --all-features --no-run --locked

pre-push: fmt clippy msrv feature-matrix test doc alloc-test hygiene bench-check
