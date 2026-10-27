//! Embed the Windows application icon so Explorer, the taskbar and the GPUI
//! window class all pick up the same mark.
//!
//! GPUI's Windows backend loads the process icon from resource id 1 with
//! `LoadImageW`, so the `.rc` below must keep the icon at that id.

fn main() {
    let resource = format!("resources/{}.rc", cob_brand::SLUG);
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed={resource}");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "windows" {
        embed_resource::compile(&resource, embed_resource::NONE)
            .manifest_required()
            .unwrap_or_else(|error| {
                panic!(
                    "failed to embed the {} icon resource: {error}",
                    cob_brand::NAME
                )
            });
    }
}
