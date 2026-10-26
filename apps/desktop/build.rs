//! Embed the Windows application icon so Explorer, the taskbar and the GPUI
//! window class all pick up the same mark.
//!
//! GPUI's Windows backend loads the process icon from resource id 1 with
//! `LoadImageW`, so the `.rc` below must keep the icon at that id.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=resources/hive-deck.rc");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "windows" {
        embed_resource::compile("resources/hive-deck.rc", embed_resource::NONE)
            .manifest_required()
            .expect("failed to embed the hive-deck icon resource");
    }
}
