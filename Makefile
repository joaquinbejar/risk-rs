.PHONY: fmt clippy test doc bench throughput alloc-test msrv pre-push

MSRV ?= 1.88.0

fmt:
	cargo fmt --check

clippy:
	cargo clippy --all-targets -- -D warnings
	cargo clippy --all-targets --all-features -- -D warnings

test:
	cargo test
	cargo test --all-features

doc:
	RUSTDOCFLAGS="-D warnings" cargo doc --all-features --no-deps

bench:
	cargo bench --bench core_bench

throughput:
	cargo bench --bench throughput_bench

alloc-test:
	cargo test --manifest-path alloc-tests/Cargo.toml --release

msrv:
	cargo +$(MSRV) check --lib --locked
	cargo +$(MSRV) check --lib --all-features --locked

pre-push: fmt clippy msrv test doc alloc-test
	cargo bench --no-run
	cargo bench --all-features --no-run
