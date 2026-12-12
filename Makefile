MSRV ?= 1.90.0

.PHONY: fmt clippy msrv feature-matrix test release doc alloc-test hygiene package-check bench throughput bench-check pre-push

fmt:
	cargo fmt --all -- --check

clippy:
	cargo clippy -p risk-rs --all-targets --no-default-features -- -D warnings
	cargo clippy --all-targets --workspace --exclude risk-examples -- -D warnings
	cargo clippy --all-targets --all-features --workspace -- -D warnings

msrv:
	@if ! rustup toolchain list | grep -q "^$(MSRV)"; then \
		echo "Rust $(MSRV) toolchain not installed; install with: rustup toolchain install $(MSRV)" >&2; \
		exit 1; \
	fi
	cargo +$(MSRV) check --workspace --exclude risk-examples --locked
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
	cargo test -p risk-core --no-default-features --locked
	cargo test -p risk-rs --no-default-features --locked
	cargo test --workspace --exclude risk-examples --locked
	cargo test --all-features --workspace --locked

release:
	cargo test --release --all-features --workspace --no-fail-fast --locked

doc:
	RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps --locked

alloc-test:
	cd alloc-tests && cargo test --release --locked

hygiene:
	./scripts/check_public_hygiene.sh

package-check:
	@set -eu; for p in risk-core risk-portfolio risk-analytics risk-rs; do \
		echo "Checking cargo package --list for $$p..."; \
		list=$$(cargo package --list --allow-dirty -p "$$p"); \
		printf '%s\n' "$$list" | grep -qx "LICENSE" || { echo "ERROR: LICENSE missing from $$p tarball" >&2; exit 1; }; \
		if printf '%s\n' "$$list" | grep -qE '(\.do''cs/|\.do''c/|\.issu''es/)'; then \
			echo "ERROR: private directory entry leaked into $$p tarball" >&2; \
			exit 1; \
		fi; \
	done

bench:
	cargo bench -p risk-rs --all-features --bench core_bench

throughput:
	cargo bench -p risk-rs --all-features --bench throughput_bench

bench-check:
	cargo bench -p risk-rs --all-features --no-run --locked

pre-push: fmt clippy msrv feature-matrix test doc alloc-test hygiene package-check bench-check
