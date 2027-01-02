MSRV ?= 1.90.0
UNAME_S := $(shell uname -s)
CARGO ?= cargo
CBINDGEN ?= cbindgen
CC ?= clang
CXX ?= clang++

FFI_CRATE := risk-ffi
FFI_HEADER := $(FFI_CRATE)/include/risk.h
FFI_STATIC_LIB := target/debug/librisk_ffi.a
C_TEST_BIN := target/c_test_abi
CPP_TEST_BIN := target/cpp_test

ifeq ($(UNAME_S),Linux)
	FFI_LINK_FLAGS := -lpthread -ldl -lm
else
	FFI_LINK_FLAGS :=
endif

.PHONY: fmt clippy msrv feature-matrix test release doc alloc-test hygiene package-check go-version-check \
        bench throughput bench-check ffi-header ffi-header-check c-test cpp-test \
        py-fmt py-clippy py-test py-check go-test go-bench pre-push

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

# Needs network, so it is a release step and not part of pre-push.
go-version-check:
	./scripts/check_go_version.sh

package-check:
	@set -eu; for p in risk-core risk-portfolio risk-analytics risk-rs risk-ffi; do \
		echo "Checking cargo package --list for $$p..."; \
		list=$$(cargo package --list --allow-dirty -p "$$p"); \
		printf '%s\n' "$$list" | grep -qx "LICENSE" || { echo "ERROR: LICENSE missing from $$p tarball" >&2; exit 1; }; \
		if printf '%s\n' "$$list" | grep -qE '(\.do''cs/|\.do''c/|\.issu''es/)'; then \
			echo "ERROR: private directory entry leaked into $$p tarball" >&2; \
			exit 1; \
		fi; \
	done

ffi-header:
	$(CBINDGEN) --config $(FFI_CRATE)/cbindgen.toml --crate $(FFI_CRATE) --output $(FFI_HEADER)

ffi-header-check:
	@tmp=$$(mktemp); \
	trap 'rm -f "$$tmp"' EXIT; \
	$(CBINDGEN) --config $(FFI_CRATE)/cbindgen.toml --crate $(FFI_CRATE) --output "$$tmp"; \
	diff -u $(FFI_HEADER) "$$tmp"

c-test:
	$(CARGO) build -p $(FFI_CRATE)
	$(CC) -std=c11 -Wall -Wextra -Werror -fsanitize=address,undefined -fno-omit-frame-pointer \
		-I$(FFI_CRATE)/include \
		$(FFI_CRATE)/tests/c/test_abi.c \
		$(FFI_STATIC_LIB) $(FFI_LINK_FLAGS) -o $(C_TEST_BIN)_static
	$(C_TEST_BIN)_static
ifeq ($(UNAME_S),Darwin)
	ln -sf librisk_ffi.dylib target/debug/librisk_ffi.0.1.dylib
else ifeq ($(UNAME_S),Linux)
	ln -sf librisk_ffi.so target/debug/librisk_ffi.so.0.1
endif
	$(CC) -std=c11 -Wall -Wextra -Werror -fsanitize=address,undefined -fno-omit-frame-pointer \
		-I$(FFI_CRATE)/include \
		$(FFI_CRATE)/tests/c/test_abi.c \
		-Ltarget/debug -Wl,-rpath,target/debug -lrisk_ffi $(FFI_LINK_FLAGS) -o $(C_TEST_BIN)_shared
	$(C_TEST_BIN)_shared

cpp-test:
	$(CARGO) build -p $(FFI_CRATE)
	$(CXX) -std=c++20 -fno-exceptions -fno-rtti -Wall -Wextra -Wpedantic -Werror -fsanitize=address,undefined -fno-omit-frame-pointer \
		-I$(FFI_CRATE)/include -Irisk-cpp/include \
		risk-cpp/tests/test_cpp.cpp \
		$(FFI_STATIC_LIB) $(FFI_LINK_FLAGS) -o $(CPP_TEST_BIN)
	$(CPP_TEST_BIN)

go-test:
	$(CARGO) build --locked -p $(FFI_CRATE)
ifeq ($(UNAME_S),Darwin)
	ln -sf librisk_ffi.dylib target/debug/librisk_ffi.0.1.dylib
else ifeq ($(UNAME_S),Linux)
	ln -sf librisk_ffi.so target/debug/librisk_ffi.so.0.1
endif
	@set -eu; ver=$$($(CARGO) pkgid -p $(FFI_CRATE) | sed -E 's/.*[#@]//'); \
	test -n "$$ver"; \
	mkdir -p target/pkgconfig; \
	sed -e 's|@PREFIX@|$(CURDIR)|g' \
		-e 's|@LIBDIR@|$(CURDIR)/target/debug|g' \
		-e 's|@INCLUDEDIR@|$(CURDIR)/$(FFI_CRATE)/include|g' \
		-e "s|@VERSION@|$${ver}|g" \
		-e 's|@LIBS_PRIVATE@|$(FFI_LINK_FLAGS)|g' \
		$(FFI_CRATE)/risk_ffi.pc.in > target/pkgconfig/risk_ffi.pc
	cd risk-go && PKG_CONFIG_PATH="$(CURDIR)/target/pkgconfig" CGO_LDFLAGS="-Wl,-rpath,$(CURDIR)/target/debug" GOEXPERIMENT=cgocheck2 go test -v -race ./...

go-bench:
	$(CARGO) build --locked --release -p $(FFI_CRATE)
ifeq ($(UNAME_S),Darwin)
	ln -sf librisk_ffi.dylib target/release/librisk_ffi.0.1.dylib
else ifeq ($(UNAME_S),Linux)
	ln -sf librisk_ffi.so target/release/librisk_ffi.so.0.1
endif
	@set -eu; ver=$$($(CARGO) pkgid -p $(FFI_CRATE) | sed -E 's/.*[#@]//'); \
	test -n "$$ver"; \
	mkdir -p target/pkg-config-bench; \
	sed -e 's|@PREFIX@|$(CURDIR)|g' \
		-e 's|@LIBDIR@|$(CURDIR)/target/release|g' \
		-e 's|@INCLUDEDIR@|$(CURDIR)/$(FFI_CRATE)/include|g' \
		-e "s|@VERSION@|$${ver}|g" \
		-e 's|@LIBS_PRIVATE@|$(FFI_LINK_FLAGS)|g' \
		$(FFI_CRATE)/risk_ffi.pc.in > target/pkg-config-bench/risk_ffi.pc
	cd risk-go && PKG_CONFIG_PATH="$(CURDIR)/target/pkg-config-bench" CGO_LDFLAGS="-Wl,-rpath,$(CURDIR)/target/release" go test -bench=. -benchmem -run=^$$ ./...

bench:
	cargo bench -p risk-rs --all-features --bench core_bench

throughput:
	cargo bench -p risk-rs --all-features --bench throughput_bench

bench-check:
	cargo bench -p risk-rs --all-features --no-run --locked

py-fmt:
	cargo fmt --manifest-path risk-py/Cargo.toml -- --check

py-clippy:
	cargo clippy --manifest-path risk-py/Cargo.toml --all-targets --locked -- -D warnings

py-test:
	@set -eu; \
	if [ -n "$${VIRTUAL_ENV:-}" ]; then \
		VENV_DIR="$$VIRTUAL_ENV"; \
	else \
		VENV_DIR="$$(pwd)/risk-py/.venv"; \
		if [ ! -d "$$VENV_DIR" ]; then \
			uv venv "$$VENV_DIR" --python 3.12 && \
			uv pip install --python "$$VENV_DIR/bin/python" maturin pytest mypy; \
		fi; \
	fi; \
	(cd risk-py && VIRTUAL_ENV="$$VENV_DIR" "$$VENV_DIR/bin/maturin" develop --release); \
	"$$VENV_DIR/bin/pytest" -v risk-py/tests/; \
	if [ -x "$$VENV_DIR/bin/mypy" ]; then "$$VENV_DIR/bin/mypy" risk-py/python/risk_rs risk-py/tests; fi

py-check: py-fmt py-clippy py-test

pre-push: fmt clippy msrv feature-matrix test doc alloc-test hygiene package-check bench-check ffi-header-check c-test cpp-test py-check go-test
