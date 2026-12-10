.PHONY: fmt clippy test doc bench throughput pre-push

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

pre-push: fmt clippy test doc
	cargo bench --no-run
