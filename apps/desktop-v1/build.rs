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

    // Keep the 0.1 product mark for Explorer, the taskbar and the GPUI window
    // class. Resource id 1 is the id GPUI's Windows backend loads.
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=resources/cobdeck-v1.rc");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("resources/cobdeck-v1.rc", embed_resource::NONE)
            .manifest_required()
            .unwrap_or_else(|error| {
                panic!(
                    "failed to embed the {} icon resource: {error}",
                    cob_brand::NAME
                )
            });
    }
}
