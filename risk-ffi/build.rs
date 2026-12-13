//! Emits versioned SONAME / `install_name` linker flags for `librisk_ffi` (ABI `0.1`).

fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let panic_strategy = std::env::var("CARGO_CFG_PANIC").unwrap_or_default();

    // Pre-1.0 ABI 0.1: minor bumps are breaking, so SONAME / install_name encodes `<major>.<minor>`.
    let abi_tag = "0.1";

    if target_os == "linux" {
        println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,librisk_ffi.so.{abi_tag}");
    } else if target_os == "macos" {
        println!(
            "cargo:rustc-cdylib-link-arg=-Wl,-install_name,@rpath/librisk_ffi.{abi_tag}.dylib"
        );
    }

    if panic_strategy == "abort" {
        println!(
            "cargo:warning=risk-ffi must be built with panic=unwind so catch_unwind guards extern \"C\" boundaries"
        );
    }

    println!("cargo:rerun-if-changed=build.rs");
}
