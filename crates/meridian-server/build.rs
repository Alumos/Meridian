//! Build script detecting prebuilt static frontend assets for optional single-binary embedding.

use std::path::Path;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(meridian_embed_ui)");
    println!("cargo::rerun-if-changed=../../frontend/dist");

    let dist_index = Path::new("../../frontend/dist/index.html");
    if dist_index.is_file() {
        println!("cargo::rustc-cfg=meridian_embed_ui");
    }
}
