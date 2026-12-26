//! Links libghostty-vt for the terminal kernel.
//!
//! libghostty-vt is the only terminal kernel. A missing native library is a
//! build error, not a fallback: a successful build must report the library it
//! linked.

use std::path::PathBuf;

const VERSION: &str = "1.0.1";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=COBDECK_GHOSTTY_LIB_DIR");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();

    // An explicit directory wins, so a Zig-built library (Linux/macOS) or a
    // developer build can be pointed at without touching the vendored tree.
    let lib_dir = match std::env::var_os("COBDECK_GHOSTTY_LIB_DIR") {
        Some(dir) => PathBuf::from(dir),
        None if target_os == "windows" && target_env == "gnu" && target_arch == "x86_64" => {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../vendor/libghostty-vt")
                .join(VERSION)
                .join("x86_64-windows-gnu")
                .join("lib")
        }
        None => {
            panic!(
                "libghostty-vt {VERSION} is the terminal backend but is only \
                 vendored for x86_64-pc-windows-gnu. The requested target is \
                 {target_arch}-{target_os}-{target_env}. Point COBDECK_GHOSTTY_LIB_DIR \
                 at a compatible lib directory."
            );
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
    println!(
        "cargo:warning=terminal backend: libghostty-vt {VERSION} ({})",
        lib_dir.display()
    );

    // rustc's rlib metadata check looks for GNU-style `lib<name>.a`; the
    // official package ships the archive as `<name>.lib`, which only the final
    // linker would find. Stage a GNU-named hard link (or copy) in OUT_DIR so
    // every crate type resolves it.
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR is set"));
    let source = lib_dir.join(if target_os == "windows" {
        "ghostty-vt-static.lib"
    } else {
        "libghostty-vt.a"
    });
    println!("cargo:rerun-if-changed={}", source.display());
    if !source.is_file() {
        panic!(
            "libghostty-vt static archive not found: {}",
            source.display()
        );
    }
    let staged = out_dir.join("libghostty-vt-static.a");
    if staged.exists() {
        std::fs::remove_file(&staged).expect("remove stale libghostty-vt link");
    }
    if std::fs::hard_link(&source, &staged).is_err() {
        std::fs::copy(&source, &staged).expect("stage libghostty-vt-static.a");
    }
    println!("cargo:rustc-link-search=native={}", out_dir.display());
    // Zig's static compiler runtime can export fallback calloc/free symbols.
    // Resolve allocation through musl before loading the Ghostty archive.
    if target_os == "linux" && target_env == "musl" {
        println!("cargo:rustc-link-lib=static:-bundle=c");
        println!("cargo:rustc-link-lib=static:-bundle=ghostty-vt-static");
    } else {
        println!("cargo:rustc-link-lib=static=ghostty-vt-static");
    }
    // The Zig static library references the NT native API directly.
    if target_os == "windows" {
        println!("cargo:rustc-link-lib=ntdll");
    }
}
