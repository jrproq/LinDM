#!/usr/bin/env bash
set -euo pipefail

REPO="jrproq/rustdownload"
LATEST_URL="https://github.com/${REPO}/releases/latest"
DOWNLOAD_PREFIX="https://github.com/${REPO}/releases/download/"

require_cmd() {
    if ! command -v "$1" >/dev/null 2>&1; then
        echo "error: required command '$1' not found in PATH" >&2
        exit 1
    fi
}

require_cmd curl
require_cmd grep
require_cmd sed
require_cmd awk
require_cmd dpkg
require_cmd mktemp
require_cmd sha256sum
require_cmd sudo
require_cmd apt-get

INSTALL_DIR="$(mktemp -d "${TMPDIR:-/tmp}/rustdownload-install.XXXXXX")"
cleanup() {
    rm -rf "$INSTALL_DIR"
}
trap cleanup EXIT
chmod 0755 "$INSTALL_DIR"

echo "Fetching latest rustdownload release from ${REPO}..."
effective_url="$(curl -fsSLI -o /dev/null -w '%{url_effective}' "$LATEST_URL")"
case "$effective_url" in
    "https://github.com/${REPO}/releases/tag/"*) ;;
    *)
        echo "error: no published GitHub release found for ${REPO} (resolved to ${effective_url})." >&2
        echo "Maintainer: push a v* tag first (e.g. git tag v1.0.0 && git push origin v1.0.0) to trigger a release." >&2
        exit 1
        ;;
esac

TAG="${effective_url%/}"
TAG="${TAG##*/}"
if [ -z "$TAG" ] || [ "$TAG" = "latest" ]; then
    echo "error: could not extract latest release tag from ${effective_url}." >&2
    exit 1
fi

arch="$(dpkg --print-architecture)"
sums_url="${DOWNLOAD_PREFIX}${TAG}/SHA256SUMS.txt"
sums_path="${INSTALL_DIR}/SHA256SUMS.txt"

curl -fsSL -o "$sums_path" "$sums_url"

deb_file="$(awk '{ f = $2; sub(/^\*/, "", f); print f }' "$sums_path" | grep -E "^rustdownload_[A-Za-z0-9._+-]+_${arch}\.deb$" | head -n 1 || true)"
if [ -z "$deb_file" ]; then
    echo "error: could not find ${arch} .deb entry in SHA256SUMS.txt for ${TAG}." >&2
    exit 1
fi

deb_url="${DOWNLOAD_PREFIX}${TAG}/${deb_file}"
deb_path="${INSTALL_DIR}/${deb_file}"

echo "Downloading ${deb_file}..."
curl -fsSL -o "$deb_path" "$deb_url"

echo "Verifying SHA-256 checksum..."
expected_line="$(awk -v f="$deb_file" '$2 == f || $2 == ("*" f) { print; exit }' "$sums_path")"
if [ -z "$expected_line" ]; then
    echo "error: ${deb_file} not found in SHA256SUMS.txt." >&2
    exit 1
fi
(cd "$INSTALL_DIR" && printf '%s\n' "$expected_line" | sha256sum -c -)

chmod 644 "$deb_path"

echo "Installing ${deb_file}..."
sudo apt-get install -y "$deb_path"

native_host="/usr/lib/rustdownload/rustdownload-native-host"
write_host_manifest() {
    mkdir -p "$1"
    cat > "$1/com.rustdownload.host.json" <<EOF
{
  "name": "com.rustdownload.host",
  "description": "rustdownload extension token bootstrap",
  "path": "${native_host}",
  "type": "stdio",
  $2
}
EOF
    chmod 0644 "$1/com.rustdownload.host.json"
}

system_mozilla_manifest="/usr/lib/mozilla/native-messaging-hosts/com.rustdownload.host.json"
if [ -x "$native_host" ]; then
    gecko_id="$(grep -oE '"id"[[:space:]]*:[[:space:]]*"[^"]+"' /usr/share/rustdownload/extensions/firefox/manifest.json \
        | head -n 1 | sed -E 's/.*"([^"]+)"$/\1/' || true)"
    if [ -n "$gecko_id" ]; then
        if [ -f "$system_mozilla_manifest" ]; then
            echo "Using system Firefox native messaging host manifest at ${system_mozilla_manifest}."
        else
            write_host_manifest "${HOME}/.mozilla/native-messaging-hosts" "\"allowed_extensions\": [\"${gecko_id}\"]"
            echo "Registered user Firefox native messaging host for ${gecko_id}."
        fi
        if [ -d "${HOME}/.zen" ]; then
            write_host_manifest "${HOME}/.zen/native-messaging-hosts" "\"allowed_extensions\": [\"${gecko_id}\"]"
            echo "Registered Zen Browser native messaging host for ${gecko_id} (remove ~/.zen/native-messaging-hosts/com.rustdownload.host.json when uninstalling)."
        fi
        if [ -d "${HOME}/.librewolf" ]; then
            write_host_manifest "${HOME}/.librewolf/native-messaging-hosts" "\"allowed_extensions\": [\"${gecko_id}\"]"
            echo "Registered LibreWolf native messaging host for ${gecko_id} (remove ~/.librewolf/native-messaging-hosts/com.rustdownload.host.json when uninstalling)."
        fi
        if [ -d "${HOME}/.var/app/org.mozilla.firefox" ] || [ -d "${HOME}/snap/firefox" ]; then
            echo "Note: Flatpak/Snap Firefox sandboxes native messaging; use Connect to rustdownload in the extension popup and approve the code in rustdownload."
        fi
    fi
else
    echo "Note: installed package has no ${native_host}; zero-click pairing disabled."
fi

if command -v systemctl >/dev/null 2>&1 && systemctl --user show-environment >/dev/null 2>&1; then
    echo "Enabling user service rustdownload.service..."
    systemctl --user daemon-reload
    systemctl --user enable rustdownload.service
    systemctl --user restart rustdownload.service
else
    echo "Note: no active user D-Bus session detected; skipped enabling rustdownload.service."
    echo "Run inside your desktop session: systemctl --user daemon-reload && systemctl --user enable --now rustdownload.service"
fi

if command -v pkill >/dev/null 2>&1 && pkill -x rustdownload 2>/dev/null; then
    for _ in 1 2 3 4 5; do
        pgrep -x rustdownload >/dev/null 2>&1 || break
        sleep 0.2
    done
    if [ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ] && [ -x /usr/bin/rustdownload ]; then
        echo "Restarting rustdownload..."
        nohup /usr/bin/rustdownload >/dev/null 2>&1 &
    fi
fi

cat <<'EOF'

rustdownload installed successfully.

Next steps:
  1. Chrome / Brave / Chromium / Edge:
     Open chrome://extensions, enable Developer mode, click "Load unpacked", and select:
       /usr/share/rustdownload/extensions/chrome/
  2. Firefox:
     Load temporarily from /usr/share/rustdownload/extensions/firefox/manifest.json via about:debugging.
  3. Pair the extension:
     Firefox pairs automatically through the com.rustdownload.host native messaging host.
     For Chromium-family browsers, open rustdownload, click the extension icon ->
     "Connect", then click "Approve" in rustdownload.
EOF
