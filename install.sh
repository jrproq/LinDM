#!/usr/bin/env bash
set -euo pipefail

REPO="jrproq/LinDM"
API_URL="https://api.github.com/repos/${REPO}/releases/latest"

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

INSTALL_DIR="$(mktemp -d "${TMPDIR:-/tmp}/lindm-install.XXXXXX")"
cleanup() {
    rm -rf "$INSTALL_DIR"
}
trap cleanup EXIT
chmod 0755 "$INSTALL_DIR"

curl_args=(-sS -L -H "Accept: application/vnd.github+json" -H "User-Agent: LinDM-Installer")
if [ -n "${GITHUB_TOKEN:-}" ]; then
    curl_args+=(-H "Authorization: Bearer ${GITHUB_TOKEN}")
fi

echo "Fetching latest LinDM release from ${REPO}..."
http_code="$(curl "${curl_args[@]}" -o "${INSTALL_DIR}/release.json" -w "%{http_code}" "$API_URL")"

if [ "$http_code" = "404" ]; then
    echo "error: no published GitHub release found for ${REPO} (HTTP 404)." >&2
    echo "Maintainer: push a v* tag first (e.g. git tag v0.1.0 && git push origin v0.1.0) to trigger a release." >&2
    exit 1
fi

if [ "$http_code" -lt 200 ] || [ "$http_code" -ge 300 ]; then
    echo "error: failed to query GitHub Releases API (HTTP ${http_code})." >&2
    exit 1
fi

asset_urls="$(grep -oE '"browser_download_url"[[:space:]]*:[[:space:]]*"[^"]+"' "${INSTALL_DIR}/release.json" \
    | sed -E 's/.*"([^"]+)"$/\1/' || true)"

arch="$(dpkg --print-architecture)"
deb_url="$(printf '%s\n' "$asset_urls" | grep -E "_${arch}\.deb$" | head -n 1 || true)"
sums_url="$(printf '%s\n' "$asset_urls" | grep -E '/SHA256SUMS\.txt$' | head -n 1 || true)"

if [ -z "$deb_url" ]; then
    echo "error: latest release for ${REPO} has no *_${arch}.deb asset for architecture '${arch}'." >&2
    echo "Maintainer: ensure a v* tag release completed successfully." >&2
    exit 1
fi

if [ -z "$sums_url" ]; then
    echo "error: latest release for ${REPO} is missing SHA256SUMS.txt." >&2
    exit 1
fi

expected_prefix="https://github.com/${REPO}/releases/download/"
case "$deb_url" in
    "${expected_prefix}"*) ;;
    *)
        echo "error: unexpected package URL outside ${expected_prefix}: ${deb_url}" >&2
        exit 1
        ;;
esac
case "$sums_url" in
    "${expected_prefix}"*) ;;
    *)
        echo "error: unexpected checksum URL outside ${expected_prefix}: ${sums_url}" >&2
        exit 1
        ;;
esac

deb_file="$(basename "$deb_url")"
deb_path="${INSTALL_DIR}/${deb_file}"
sums_path="${INSTALL_DIR}/SHA256SUMS.txt"

echo "Downloading ${deb_file}..."
curl -fsSL -o "$deb_path" "$deb_url"
curl -fsSL -o "$sums_path" "$sums_url"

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

native_host="/usr/lib/lindm/lindm-native-host"
write_host_manifest() {
    mkdir -p "$1"
    cat > "$1/com.lindm.host.json" <<EOF
{
  "name": "com.lindm.host",
  "description": "LinDM extension token bootstrap",
  "path": "${native_host}",
  "type": "stdio",
  $2
}
EOF
    chmod 0644 "$1/com.lindm.host.json"
}

system_mozilla_manifest="/usr/lib/mozilla/native-messaging-hosts/com.lindm.host.json"
if [ -x "$native_host" ]; then
    gecko_id="$(grep -oE '"id"[[:space:]]*:[[:space:]]*"[^"]+"' /usr/share/lindm/extensions/firefox/manifest.json \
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
            echo "Registered Zen Browser native messaging host for ${gecko_id} (remove ~/.zen/native-messaging-hosts/com.lindm.host.json when uninstalling)."
        fi
    fi
else
    echo "Note: installed package has no ${native_host}; zero-click pairing disabled."
fi

if command -v systemctl >/dev/null 2>&1 && systemctl --user show-environment >/dev/null 2>&1; then
    echo "Enabling user service lindm.service..."
    systemctl --user daemon-reload
    systemctl --user enable lindm.service
    systemctl --user restart lindm.service
else
    echo "Note: no active user D-Bus session detected; skipped enabling lindm.service."
    echo "Run inside your desktop session: systemctl --user daemon-reload && systemctl --user enable --now lindm.service"
fi

if command -v pkill >/dev/null 2>&1 && pkill -x lindm-ui 2>/dev/null; then
    for _ in 1 2 3 4 5; do
        pgrep -x lindm-ui >/dev/null 2>&1 || break
        sleep 0.2
    done
    if [ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ] && [ -x /usr/bin/lindm-ui ]; then
        echo "Restarting lindm-ui..."
        nohup /usr/bin/lindm-ui >/dev/null 2>&1 &
    fi
fi

cat <<'EOF'

LinDM installed successfully.

Next steps:
  1. Chrome / Brave / Chromium / Edge:
     Open chrome://extensions, enable Developer mode, click "Load unpacked", and select:
       /usr/share/lindm/extensions/chrome/
  2. Firefox:
     Install LinDM Companion from Firefox Add-ons:
       https://addons.mozilla.org/en-US/firefox/addon/lindm-companion/
     (Or load temporarily from /usr/share/lindm/extensions/firefox/manifest.json via about:debugging.)
  3. Pair the extension:
     Firefox pairs automatically through the com.lindm.host native messaging host.
     For Chromium-family browsers, open LinDM (lindm-ui), click the LinDM extension icon ->
     "Connect to LinDM", then click "Approve" in LinDM.
EOF
