#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

# cargo-deb asset paths and the dpkg-deb fallback read $repo_root/target/release.
unset CARGO_TARGET_DIR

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
# rustdownload-daemon's reqwest/rustls-tls and rustdownload-core/engine into rustdownload-ui.
cargo build --release --locked -p rustdownload-daemon --bin rustdownload-daemon
cargo build --release --locked -p rustdownload-ui --bin rustdownload
npm --prefix extension run build:all

chmod 0755 packaging/debian/postinst packaging/debian/postrm packaging/native-messaging/rustdownload-native-host

gecko_id="$(node -p 'require("./extension/manifest.firefox.json").browser_specific_settings.gecko.id')"
host_ids="$(node -p 'JSON.stringify(require("./packaging/native-messaging/com.rustdownload.host.firefox.json").allowed_extensions)')"
if [ "$host_ids" != "[\"${gecko_id}\"]" ]; then
    echo "error: com.rustdownload.host.firefox.json allowed_extensions ${host_ids} must equal [\"${gecko_id}\"]" >&2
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
    # --no-build reuses the binaries built above so both rustdownload-daemon and rustdownload are compiled.
    deb_path="$(cargo deb -p rustdownload-ui --no-build --deb-revision="" --output "$out_dir" | tail -n 1)"
else
    # Fallback when cargo-deb is not installed; mirrors [package.metadata.deb] in crates/rustdownload-ui/Cargo.toml.
    require_cmd strip

    stage_root="$(mktemp -d)"
    trap 'rm -rf "$stage_root"' EXIT
    pkg_dir="$stage_root/pkg"

    install -Dm0755 target/release/rustdownload-daemon "$pkg_dir/usr/bin/rustdownload-daemon"
    install -Dm0755 target/release/rustdownload "$pkg_dir/usr/bin/rustdownload"
    strip --strip-unneeded "$pkg_dir/usr/bin/rustdownload-daemon" "$pkg_dir/usr/bin/rustdownload"

    install -Dm0644 packaging/desktop/rustdownload.desktop "$pkg_dir/usr/share/applications/rustdownload.desktop"
    for size in 16x16 24x24 32x32 48x48 64x64 128x128 256x256 512x512; do
        install -Dm0644 "packaging/icons/hicolor/${size}/apps/rustdownload.png" \
            "$pkg_dir/usr/share/icons/hicolor/${size}/apps/rustdownload.png"
    done
    install -Dm0644 packaging/rustdownload.service "$pkg_dir/usr/lib/systemd/user/rustdownload.service"
    install -Dm0755 packaging/native-messaging/rustdownload-native-host \
        "$pkg_dir/usr/lib/rustdownload/rustdownload-native-host"
    install -Dm0644 packaging/native-messaging/com.rustdownload.host.firefox.json \
        "$pkg_dir/usr/lib/mozilla/native-messaging-hosts/com.rustdownload.host.json"

    for browser in chrome firefox; do
        install -d "$pkg_dir/usr/share/rustdownload/extensions/${browser}/icons"
        for f in "extension/dist/${browser}"/*; do
            [ -f "$f" ] && install -m0644 "$f" "$pkg_dir/usr/share/rustdownload/extensions/${browser}/"
        done
        install -m0644 "extension/dist/${browser}/icons/"*.png \
            "$pkg_dir/usr/share/rustdownload/extensions/${browser}/icons/"
    done

    runtime_deps="libvulkan1, libxkbcommon0, libxkbcommon-x11-0, libxcb1, libwayland-client0, libfontconfig1"
    depends="libc6, ${runtime_deps}"
    if command -v dpkg-shlibdeps >/dev/null 2>&1; then
        mkdir -p "$stage_root/shlibs/debian"
        cat > "$stage_root/shlibs/debian/control" <<'EOF'
Source: rustdownload

Package: rustdownload
Architecture: any
EOF
        computed="$(cd "$stage_root/shlibs" && dpkg-shlibdeps -O \
            "$pkg_dir/usr/bin/rustdownload-daemon" "$pkg_dir/usr/bin/rustdownload" \
            | sed -n 's/^shlibs:Depends=//p')"
        if [ -n "$computed" ]; then
            depends="${computed}, ${runtime_deps}"
        fi
    fi

    installed_size="$(du -sk "$pkg_dir" | awk '{print $1}')"
    install -d "$pkg_dir/DEBIAN"
    cat > "$pkg_dir/DEBIAN/control" <<EOF
Package: rustdownload
Version: ${version}
Architecture: ${arch}
Maintainer: rustdownload contributors <maintainers@rustdownload.local>
Installed-Size: ${installed_size}
Section: net
Priority: optional
Depends: ${depends}
Recommends: xdg-utils
Description: Pure-Rust cross-platform download manager
 Pure-Rust cross-platform download manager consisting of the rustdownload-daemon
 background service and rustdownload GPUI desktop client.
EOF
    install -m0755 packaging/debian/postinst "$pkg_dir/DEBIAN/postinst"
    install -m0755 packaging/debian/postrm "$pkg_dir/DEBIAN/postrm"

    deb_path="$out_dir/rustdownload_${version}_${arch}.deb"
    dpkg-deb --root-owner-group --build "$pkg_dir" "$deb_path" >/dev/null
fi

expected_deb="$out_dir/rustdownload_${version}_${arch}.deb"
if [ "$deb_path" != "$expected_deb" ]; then
    echo "error: expected .deb filename $expected_deb, got $deb_path" >&2
    exit 1
fi
if [ ! -f "$deb_path" ]; then
    echo "error: expected .deb at $deb_path" >&2
    exit 1
fi

# Verify all required payload paths are present in the built package.
contents="$(dpkg-deb --contents "$deb_path")"
for expected in \
    "./usr/bin/rustdownload-daemon" \
    "./usr/bin/rustdownload" \
    "./usr/share/applications/rustdownload.desktop" \
    "./usr/share/icons/hicolor/16x16/apps/rustdownload.png" \
    "./usr/share/icons/hicolor/24x24/apps/rustdownload.png" \
    "./usr/share/icons/hicolor/32x32/apps/rustdownload.png" \
    "./usr/share/icons/hicolor/48x48/apps/rustdownload.png" \
    "./usr/share/icons/hicolor/64x64/apps/rustdownload.png" \
    "./usr/share/icons/hicolor/128x128/apps/rustdownload.png" \
    "./usr/share/icons/hicolor/256x256/apps/rustdownload.png" \
    "./usr/share/icons/hicolor/512x512/apps/rustdownload.png" \
    "./usr/lib/systemd/user/rustdownload.service" \
    "./usr/lib/rustdownload/rustdownload-native-host" \
    "./usr/lib/mozilla/native-messaging-hosts/com.rustdownload.host.json" \
    "./usr/share/rustdownload/extensions/chrome/manifest.json" \
    "./usr/share/rustdownload/extensions/chrome/icons/icon-16.png" \
    "./usr/share/rustdownload/extensions/firefox/manifest.json" \
    "./usr/share/rustdownload/extensions/firefox/icons/icon-16.png"; do
    if ! printf '%s\n' "$contents" | grep -Fq "$expected"; then
        echo "error: built package is missing $expected" >&2
        exit 1
    fi
done

echo "Built Debian package: $deb_path"
