use std::path::Path;
use std::process::Command;

const WIN_ICON_REL: &str = "../../packaging/windows/rustdownload.ico";
const MINGW_WINDRES: &str = "x86_64-w64-mingw32-windres";

fn main() {
    println!("cargo:rustc-check-cfg=cfg(has_brand_icon)");
    let icon_path = Path::new("assets/icons/rustdownload-256.png");
    println!("cargo:rerun-if-changed={}", icon_path.display());
    if icon_path.is_file() {
        println!("cargo:rustc-cfg=has_brand_icon");
    }

    println!("cargo:rerun-if-changed={WIN_ICON_REL}");
    println!("cargo:rerun-if-env-changed=CARGO_CFG_TARGET_OS");
    println!("cargo:rerun-if-env-changed=CARGO_CFG_TARGET_ENV");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = match std::env::var("CARGO_MANIFEST_DIR") {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("rustdownload-ui build.rs: CARGO_MANIFEST_DIR unavailable: {err}");
            std::process::exit(1);
        }
    };
    let ico_path = Path::new(&manifest_dir).join(WIN_ICON_REL);
    let Some(ico_str) = ico_path.to_str() else {
        eprintln!(
            "rustdownload-ui build.rs: non-UTF-8 icon path {}",
            ico_path.display()
        );
        std::process::exit(1);
    };

    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_env != "msvc" && !cfg!(windows) && !has_command(MINGW_WINDRES) {
        println!(
            "cargo:warning={MINGW_WINDRES} not found; skipping Windows PE icon resource embedding for cross-compile"
        );
        return;
    }

    let mut res = winresource::WindowsResource::new();
    res.set_icon(ico_str);
    if let Err(err) = res.compile() {
        eprintln!("rustdownload-ui build.rs: failed to compile Windows icon resource: {err}");
        std::process::exit(1);
    }
}

fn has_command(program: &str) -> bool {
    Command::new(program)
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
}
