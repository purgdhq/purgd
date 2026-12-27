#!/bin/sh
# Installs purgd for the current user, without sudo.
#   curl -fsSL https://raw.githubusercontent.com/purgdhq/purgd/main/install.sh | sh
# PURGD_VERSION picks a release (for example v0.1.0), PURGD_INSTALL_DIR the folder.
set -eu

repo="https://github.com/purgdhq/purgd"
dir="${PURGD_INSTALL_DIR:-$HOME/.local/bin}"
version="${PURGD_VERSION:-latest}"

fail() {
    echo "purgd: $1" >&2
    exit 1
}

[ "$(uname -s)" = Linux ] || fail "purgd runs on Linux only."
case "$(uname -m)" in
    x86_64 | amd64) arch=x86_64 ;;
    aarch64 | arm64) arch=aarch64 ;;
    *) fail "there is no build for $(uname -m) yet. You can build it from source: $repo" ;;
esac
command -v curl >/dev/null || fail "curl is needed to download purgd."
command -v sha256sum >/dev/null || fail "sha256sum is needed to check the download."

if [ "$version" = latest ]; then
    base="${PURGD_BASE_URL:-$repo/releases/latest/download}"
else
    base="${PURGD_BASE_URL:-$repo/releases/download/$version}"
fi
file="purgd-$arch-linux.tar.gz"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

echo "Downloading purgd for $arch..."
curl -fsSL "$base/$file" -o "$tmp/$file" || fail "the download failed. Check your connection, or see $repo/releases"
curl -fsSL "$base/SHA256SUMS" -o "$tmp/SHA256SUMS" || fail "the checksums could not be downloaded."

# Only the line for this file, so a missing entry fails instead of passing.
(cd "$tmp" && grep " $file\$" SHA256SUMS | sha256sum -c --status) ||
    fail "the download doesn't match its checksum. Nothing was installed."

tar -xzf "$tmp/$file" -C "$tmp" purgd
mkdir -p "$dir"
install -m 755 "$tmp/purgd" "$dir/purgd"

echo "Installed purgd to $dir/purgd"
case ":$PATH:" in
    *":$dir:"*) echo "Run: purgd scan" ;;
    *) echo "$dir isn't on your PATH yet. Add it, or run: $dir/purgd scan" ;;
esac
echo "To uninstall, delete $dir/purgd"
