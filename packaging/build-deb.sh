#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

if ! command -v cargo >/dev/null 2>&1 && [ -x "${HOME}/.cargo/bin/cargo" ]; then
    export PATH="${HOME}/.cargo/bin:${PATH}"
fi

require_cmd() {
    if ! command -v "$1" >/dev/null 2>&1; then
        echo "error: required command '$1' not found in PATH" >&2
        exit 1
    fi
}

require_cmd cargo
require_cmd dpkg-deb

cargo build --release --bin lindm-daemon --bin lindm-ui

if [ ! -f extension/dist/chrome/manifest.json ] || [ ! -f extension/dist/firefox/manifest.json ]; then
    require_cmd npm
    npm --prefix extension run build
fi

chmod 0755 packaging/debian/postinst

out_dir="$repo_root/target/debian"
mkdir -p "$out_dir"

version="$(sed -n '/^\[workspace\.package\]/,/^\[/ s/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -n 1)"
if [ -z "$version" ]; then
    echo "error: failed to read workspace version from Cargo.toml" >&2
    exit 1
fi

arch="$(dpkg --print-architecture)"
deb_path=""

if cargo deb --version >/dev/null 2>&1; then
    # --no-build reuses the binaries built above so both lindm-daemon and lindm-ui are compiled.
    deb_path="$(cargo deb -p lindm-ui --no-build --output "$out_dir" | tail -n 1)"
else
    # Fallback when cargo-deb is not installed; mirrors [package.metadata.deb] in crates/lindm-ui/Cargo.toml.
    require_cmd strip

    stage_root="$(mktemp -d)"
    trap 'rm -rf "$stage_root"' EXIT
    pkg_dir="$stage_root/pkg"

    install -Dm0755 target/release/lindm-daemon "$pkg_dir/usr/bin/lindm-daemon"
    install -Dm0755 target/release/lindm-ui "$pkg_dir/usr/bin/lindm-ui"
    strip --strip-unneeded "$pkg_dir/usr/bin/lindm-daemon" "$pkg_dir/usr/bin/lindm-ui"

    install -Dm0644 packaging/desktop/lindm.desktop "$pkg_dir/usr/share/applications/lindm.desktop"
    install -Dm0644 packaging/icons/hicolor/scalable/apps/lindm.svg \
        "$pkg_dir/usr/share/icons/hicolor/scalable/apps/lindm.svg"
    install -Dm0644 packaging/lindm.service "$pkg_dir/usr/lib/systemd/user/lindm.service"

    install -d "$pkg_dir/usr/share/lindm/extensions/chrome" "$pkg_dir/usr/share/lindm/extensions/firefox"
    install -m0644 extension/dist/chrome/* "$pkg_dir/usr/share/lindm/extensions/chrome/"
    install -m0644 extension/dist/firefox/* "$pkg_dir/usr/share/lindm/extensions/firefox/"

    depends="libc6, libgtk-4-1"
    if command -v dpkg-shlibdeps >/dev/null 2>&1; then
        mkdir -p "$stage_root/shlibs/debian"
        cat > "$stage_root/shlibs/debian/control" <<'EOF'
Source: lindm

Package: lindm
Architecture: any
EOF
        computed="$(cd "$stage_root/shlibs" && dpkg-shlibdeps -O \
            "$pkg_dir/usr/bin/lindm-daemon" "$pkg_dir/usr/bin/lindm-ui" \
            | sed -n 's/^shlibs:Depends=//p')"
        if [ -n "$computed" ]; then
            depends="$computed"
        fi
    fi

    installed_size="$(du -sk "$pkg_dir" | awk '{print $1}')"
    install -d "$pkg_dir/DEBIAN"
    cat > "$pkg_dir/DEBIAN/control" <<EOF
Package: lindm
Version: ${version}
Architecture: ${arch}
Maintainer: lindm contributors <maintainers@lindm.local>
Installed-Size: ${installed_size}
Section: net
Priority: optional
Depends: ${depends}
Recommends: libnotify-bin, xdg-utils
Description: Pure-Rust Linux download manager
 Pure-Rust Linux download manager consisting of the lindm-daemon background
 service and lindm-ui GTK4 desktop client, built with rustls for portability
 across Debian/Ubuntu derivatives such as Kali Linux and Zorin OS.
EOF
    install -m0755 packaging/debian/postinst "$pkg_dir/DEBIAN/postinst"

    deb_path="$out_dir/lindm_${version}_${arch}.deb"
    dpkg-deb --root-owner-group --build "$pkg_dir" "$deb_path" >/dev/null
fi

if [ ! -f "$deb_path" ]; then
    echo "error: expected .deb at $deb_path" >&2
    exit 1
fi

# Verify all required payload paths are present in the built package.
contents="$(dpkg-deb --contents "$deb_path")"
for expected in \
    "./usr/bin/lindm-daemon" \
    "./usr/bin/lindm-ui" \
    "./usr/share/applications/lindm.desktop" \
    "./usr/share/icons/hicolor/scalable/apps/lindm.svg" \
    "./usr/lib/systemd/user/lindm.service" \
    "./usr/share/lindm/extensions/chrome/manifest.json" \
    "./usr/share/lindm/extensions/firefox/manifest.json"; do
    if ! printf '%s\n' "$contents" | grep -Fq "$expected"; then
        echo "error: built package is missing $expected" >&2
        exit 1
    fi
done

echo "$deb_path"
