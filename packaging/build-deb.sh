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
require_cmd npm
require_cmd node

# Build each package separately so Cargo feature unification does not pull
# lindm-daemon's reqwest/rustls-tls and lindm-core/engine into lindm-ui.
cargo build --release -p lindm-daemon --bin lindm-daemon
cargo build --release -p lindm-ui --bin lindm-ui
npm --prefix extension run build:all

chmod 0755 packaging/debian/postinst packaging/debian/postrm packaging/native-messaging/lindm-native-host

gecko_id="$(node -p 'require("./extension/manifest.firefox.json").browser_specific_settings.gecko.id')"
host_ids="$(node -p 'JSON.stringify(require("./packaging/native-messaging/com.lindm.host.firefox.json").allowed_extensions)')"
if [ "$host_ids" != "[\"${gecko_id}\"]" ]; then
    echo "error: com.lindm.host.firefox.json allowed_extensions ${host_ids} must equal [\"${gecko_id}\"]" >&2
    exit 1
fi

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

    install -Dm0644 packaging/desktop/lindm.desktop "$pkg_dir/usr/share/applications/io.github.lindm.ui.desktop"
    for size in 16x16 24x24 32x32 48x48 64x64 128x128 256x256; do
        install -Dm0644 "packaging/icons/hicolor/${size}/apps/lindm.png" \
            "$pkg_dir/usr/share/icons/hicolor/${size}/apps/lindm.png"
    done
    install -Dm0644 packaging/icons/hicolor/scalable/apps/lindm.svg \
        "$pkg_dir/usr/share/icons/hicolor/scalable/apps/lindm.svg"
    install -Dm0644 packaging/lindm.service "$pkg_dir/usr/lib/systemd/user/lindm.service"
    install -Dm0755 packaging/native-messaging/lindm-native-host "$pkg_dir/usr/lib/lindm/lindm-native-host"
    install -Dm0644 packaging/native-messaging/com.lindm.host.firefox.json \
        "$pkg_dir/usr/lib/mozilla/native-messaging-hosts/com.lindm.host.json"

    for browser in chrome firefox; do
        install -d "$pkg_dir/usr/share/lindm/extensions/${browser}/icons"
        for f in "extension/dist/${browser}"/*; do
            [ -f "$f" ] && install -m0644 "$f" "$pkg_dir/usr/share/lindm/extensions/${browser}/"
        done
        install -m0644 "extension/dist/${browser}/icons/"*.png \
            "$pkg_dir/usr/share/lindm/extensions/${browser}/icons/"
    done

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
    install -m0755 packaging/debian/postrm "$pkg_dir/DEBIAN/postrm"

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
    "./usr/share/applications/io.github.lindm.ui.desktop" \
    "./usr/share/icons/hicolor/16x16/apps/lindm.png" \
    "./usr/share/icons/hicolor/24x24/apps/lindm.png" \
    "./usr/share/icons/hicolor/32x32/apps/lindm.png" \
    "./usr/share/icons/hicolor/48x48/apps/lindm.png" \
    "./usr/share/icons/hicolor/64x64/apps/lindm.png" \
    "./usr/share/icons/hicolor/128x128/apps/lindm.png" \
    "./usr/share/icons/hicolor/256x256/apps/lindm.png" \
    "./usr/share/icons/hicolor/scalable/apps/lindm.svg" \
    "./usr/lib/systemd/user/lindm.service" \
    "./usr/lib/lindm/lindm-native-host" \
    "./usr/lib/mozilla/native-messaging-hosts/com.lindm.host.json" \
    "./usr/share/lindm/extensions/chrome/manifest.json" \
    "./usr/share/lindm/extensions/chrome/icons/icon-16.png" \
    "./usr/share/lindm/extensions/firefox/manifest.json" \
    "./usr/share/lindm/extensions/firefox/icons/icon-16.png"; do
    if ! printf '%s\n' "$contents" | grep -Fq "$expected"; then
        echo "error: built package is missing $expected" >&2
        exit 1
    fi
done

echo "$deb_path"
