//! Links the vendored libghostty-vt static library when `vt-ghostty` is on.
//!
//! The feature requests the Ghostty backend; this script decides whether the
//! target can actually link it and emits `cfg(vt_ghostty_backend)` only when it
//! can. That keeps `default` builds working on targets without a vendored
//! library (MSVC, Linux, macOS) by falling back to alacritty_terminal with a
//! build warning instead of failing the build.

use std::path::PathBuf;

const VERSION: &str = "1.0.1";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-check-cfg=cfg(vt_ghostty_backend)");
    if std::env::var_os("CARGO_FEATURE_VT_GHOSTTY").is_none() {
        return;
    }

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    println!("cargo:rerun-if-env-changed=COBDECK_GHOSTTY_LIB_DIR");

    // An explicit directory wins, so a Zig-built library (Linux/macOS) or a
    // developer build can be pointed at without touching the vendored tree.
    let lib_dir = match std::env::var_os("COBDECK_GHOSTTY_LIB_DIR") {
        Some(dir) => PathBuf::from(dir),
        None if target_os == "windows" && target_env == "gnu" => {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../vendor/libghostty-vt")
                .join(VERSION)
                .join("x86_64-windows-gnu")
                .join("lib")
        }
        None => {
            // `default` enables the feature, so a developer on another target
            // must still get a working build. Say so loudly instead of failing
            // the whole workspace.
            println!(
                "cargo:warning=libghostty-vt {VERSION} is only vendored for \
                 x86_64-pc-windows-gnu; {target_os}/{target_env} builds with \
                 alacritty_terminal. Set COBDECK_GHOSTTY_LIB_DIR to a \
                 libghostty-vt directory to use the Ghostty backend here."
            );
            return;
        }
    };

    // Canonicalize: rust-lld on Windows refuses paths that mix `..` with
    // forward slashes.
    let lib_dir = std::fs::canonicalize(&lib_dir).unwrap_or(lib_dir);
    let lib_dir = lib_dir
        .to_string_lossy()
        .trim_start_matches("\\\\?\\")
        .to_string();
    let lib_dir = PathBuf::from(lib_dir);
    if !lib_dir.is_dir() {
        panic!(
            "libghostty-vt library directory not found: {}",
            lib_dir.display()
        );
    }

    // rustc's rlib metadata check looks for GNU-style `lib<name>.a`; the
    // official package ships the archive as `<name>.lib`, which only the final
    // linker would find. Stage a GNU-named hard link (or copy) in OUT_DIR so
    // every crate type resolves it.
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR is set"));
    let source = lib_dir.join("ghostty-vt-static.lib");
    if !source.is_file() {
        panic!(
            "libghostty-vt static archive not found: {}",
            source.display()
        );
    }
    let staged = out_dir.join("libghostty-vt-static.a");
    if !staged.is_file() && std::fs::hard_link(&source, &staged).is_err() {
        std::fs::copy(&source, &staged).expect("stage libghostty-vt-static.a");
    }
    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=ghostty-vt-static");
    // The Zig static library references the NT native API directly.
    if target_os == "windows" {
        println!("cargo:rustc-link-lib=ntdll");
    }
    // The crate selects the backend from this cfg, not from the feature: the
    // feature only expresses intent.
    println!("cargo:rustc-cfg=vt_ghostty_backend");
}
