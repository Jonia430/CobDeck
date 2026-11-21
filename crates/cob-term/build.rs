//! Links the vendored libghostty-vt static library when `vt-ghostty` is on.

use std::path::PathBuf;

const VERSION: &str = "1.0.1";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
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
        None => {
            if target_os != "windows" || target_env != "gnu" {
                panic!(
                    "cob-term feature `vt-ghostty` needs a libghostty-vt {VERSION} library for \
                     {target_os}/{target_env}. Only the x86_64-windows-gnu static package is \
                     vendored; set COBDECK_GHOSTTY_LIB_DIR to a directory containing \
                     `ghostty-vt-static` for other targets."
                );
            }
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../vendor/libghostty-vt")
                .join(VERSION)
                .join("x86_64-windows-gnu")
                .join("lib")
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
}
