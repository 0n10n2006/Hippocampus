#!/bin/sh
# Install hippo from GitHub releases.
#
#   curl -fsSL https://raw.githubusercontent.com/0n10n2006/Hippocampus/HEAD/install.sh | sh
#
# Environment: HIPPO_VERSION (default: latest), HIPPO_INSTALL_DIR
# (default: ~/.local/bin), HIPPO_REPO (default: 0n10n2006/Hippocampus).
set -eu

repo="${HIPPO_REPO:-0n10n2006/Hippocampus}"
version="${HIPPO_VERSION:-latest}"
dir="${HIPPO_INSTALL_DIR:-$HOME/.local/bin}"

err() { echo "install.sh: $*" >&2; exit 1; }
need() { command -v "$1" >/dev/null 2>&1 || err "needs $1"; }
need curl
need tar

case "$(uname -s)" in
  Linux) os=unknown-linux-musl ;;
  Darwin) os=apple-darwin ;;
  *) err "unsupported OS $(uname -s); on Windows download the .zip from the releases page" ;;
esac
case "$(uname -m)" in
  x86_64 | amd64) arch=x86_64 ;;
  arm64 | aarch64) arch=aarch64 ;;
  *) err "unsupported architecture $(uname -m)" ;;
esac
target="$arch-$os"

if [ "$version" = latest ]; then
  version="$(curl -fsSL "https://api.github.com/repos/$repo/releases/latest" \
    | sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p' | head -n 1)"
  [ -n "$version" ] || err "could not find the latest release of $repo"
fi

name="hippo-$version-$target"
base="${HIPPO_BASE_URL:-https://github.com/$repo/releases/download/$version}"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

echo "Downloading $name"
curl -fsSL "$base/$name.tar.gz" -o "$tmp/$name.tar.gz" || err "download failed: $base/$name.tar.gz"
curl -fsSL "$base/$name.tar.gz.sha256" -o "$tmp/$name.tar.gz.sha256" || err "checksum download failed"

expected="$(cut -d ' ' -f 1 < "$tmp/$name.tar.gz.sha256")"
if command -v sha256sum >/dev/null 2>&1; then
  actual="$(sha256sum "$tmp/$name.tar.gz" | cut -d ' ' -f 1)"
else
  actual="$(shasum -a 256 "$tmp/$name.tar.gz" | cut -d ' ' -f 1)"
fi
[ "$expected" = "$actual" ] || err "checksum mismatch for $name.tar.gz"

tar -xzf "$tmp/$name.tar.gz" -C "$tmp"
mkdir -p "$dir"
install -m 755 "$tmp/hippo" "$dir/hippo" 2>/dev/null || { cp "$tmp/hippo" "$dir/hippo" && chmod 755 "$dir/hippo"; }
echo "Installed $("$dir/hippo" --version) to $dir/hippo"
case ":$PATH:" in
  *":$dir:"*) ;;
  *) echo "Add $dir to your PATH so agents can run hippo." ;;
esac
