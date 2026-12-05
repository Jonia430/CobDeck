//! Embeds every `themes/*.json` file so a built-in theme is a data-only
//! addition: drop a JSON file in and the catalog picks it up on the next build.

use std::path::PathBuf;
use std::{env, fs};

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let themes = manifest.join("themes");
    println!("cargo:rerun-if-changed={}", themes.display());

    let mut files: Vec<String> = fs::read_dir(&themes)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
                .filter_map(|entry| entry.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    assert!(
        !files.is_empty(),
        "apps/desktop-v1/themes must contain at least one JSON theme"
    );

    let mut generated = String::from("pub(crate) static BUILTIN_THEME_SOURCES: &[&str] = &[\n");
    for file in &files {
        generated.push_str(&format!(
            "    include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/themes/{file}\")),\n"
        ));
    }
    generated.push_str("];\n");

    let out = PathBuf::from(env::var("OUT_DIR").expect("out dir")).join("themes_generated.rs");
    fs::write(&out, generated).expect("write generated theme list");
}
