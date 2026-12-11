.PHONY: fmt clippy test doc bench throughput alloc-test pre-push

fmt:
	cargo fmt --check

clippy:
	cargo clippy --all-targets -- -D warnings

test:
	cargo test

doc:
	cargo doc --no-deps

bench:
	cargo bench --bench core_bench

throughput:
	cargo bench --bench throughput_bench

alloc-test:
	cargo test --manifest-path alloc-tests/Cargo.toml --release

pre-push: fmt clippy test doc alloc-test
	cargo bench --no-run
