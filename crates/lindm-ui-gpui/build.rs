use std::path::Path;

fn main() {
    println!("cargo:rustc-check-cfg=cfg(has_brand_icon)");
    let icon_path = Path::new("assets/icons/rustdownload-256.png");
    println!("cargo:rerun-if-changed={}", icon_path.display());
    if icon_path.is_file() {
        println!("cargo:rustc-cfg=has_brand_icon");
    }
}
