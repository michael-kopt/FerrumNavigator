//! Embeds `fn.exe.manifest` (common controls v6, per-monitor v2 DPI awareness,
//! long paths) into the executable.
//!
//! The MSVC linker embeds it directly. Other toolchains (such as GNU, used only
//! as a temporary development fallback) get no manifest; `main` then falls back
//! to setting DPI awareness at runtime and warns that common controls v6 is
//! missing.

use std::env;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=fn.exe.manifest");
    println!("cargo:rerun-if-changed=build.rs");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    if target_env == "msvc" {
        let manifest =
            PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("fn.exe.manifest");
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
            manifest.display()
        );
        // Our manifest already declares trustInfo; stop the linker adding a second one.
        println!("cargo:rustc-link-arg-bins=/MANIFESTUAC:NO");
    } else {
        println!(
            "cargo:warning=No application manifest embedded for target_env={target_env}; \
             use the MSVC toolchain for release builds."
        );
    }
}
