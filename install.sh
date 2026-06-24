#!/bin/sh
# Kloakt installer — downloads a prebuilt binary from GitHub Releases.
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/KultMember6Banger/kloakt/main/install.sh | sh
#
# Environment overrides:
#   KLOAKT_VERSION   release tag to install (e.g. v0.1.2). Default: latest release.
#   INSTALL_DIR      target directory. Default: ~/.local/bin (or /usr/local/bin as root).
#   KLOAKT_REPO      owner/repo override. Default: KultMember6Banger/kloakt.
set -eu

REPO="${KLOAKT_REPO:-KultMember6Banger/kloakt}"
BIN="kloakt"

err() { printf 'kloakt-install: %s\n' "$1" >&2; exit 1; }
info() { printf 'kloakt-install: %s\n' "$1" >&2; }

need() { command -v "$1" >/dev/null 2>&1 || err "required tool not found: $1"; }
need uname
need tar

# --- pick a downloader ------------------------------------------------------
if command -v curl >/dev/null 2>&1; then
  DL="curl -fsSL"
  DL_O="curl -fsSL -o"
elif command -v wget >/dev/null 2>&1; then
  DL="wget -qO-"
  DL_O="wget -qO"
else
  err "need either curl or wget"
fi

# --- detect OS/arch ---------------------------------------------------------
os="$(uname -s)"
arch="$(uname -m)"

case "$os" in
  Linux)  os_tag="linux" ;;
  Darwin) os_tag="macos" ;;
  *) err "unsupported OS '$os'. On Windows, download the .zip from https://github.com/$REPO/releases" ;;
esac

case "$arch" in
  x86_64|amd64)        arch_tag="x86_64" ;;
  arm64|aarch64)       arch_tag="aarch64" ;;
  *) err "unsupported architecture '$arch'" ;;
esac

# Only the combinations the release workflow actually publishes are valid.
asset="${BIN}-${arch_tag}-${os_tag}.tar.gz"
case "$asset" in
  kloakt-x86_64-linux.tar.gz|kloakt-aarch64-macos.tar.gz|kloakt-x86_64-macos.tar.gz) : ;;
  *) err "no prebuilt binary published for ${arch_tag}-${os_tag}. Build from source: https://github.com/$REPO#build-from-source" ;;
esac

# --- resolve version --------------------------------------------------------
version="${KLOAKT_VERSION:-}"
if [ -z "$version" ]; then
  info "resolving latest release..."
  api="https://api.github.com/repos/$REPO/releases/latest"
  version="$($DL "$api" | grep -m1 '"tag_name"' | sed -E 's/.*"tag_name": *"([^"]+)".*/\1/' || true)"
  [ -n "$version" ] || err "could not determine latest release tag (set KLOAKT_VERSION to override)"
fi
info "installing $BIN $version ($asset)"

url="https://github.com/$REPO/releases/download/$version/$asset"

# --- choose install dir -----------------------------------------------------
if [ -n "${INSTALL_DIR:-}" ]; then
  dest="$INSTALL_DIR"
elif [ "$(id -u)" = "0" ]; then
  dest="/usr/local/bin"
else
  dest="$HOME/.local/bin"
fi

# --- download + verify + extract --------------------------------------------
tmp="$(mktemp -d 2>/dev/null || mktemp -d -t kloakt)"
trap 'rm -rf "$tmp"' EXIT INT TERM

info "downloading $url"
if ! $DL_O "$tmp/$asset" "$url"; then
  err "download failed. Asset may not exist for $version: $url"
fi
[ -s "$tmp/$asset" ] || err "downloaded asset is empty: $url"

tar xzf "$tmp/$asset" -C "$tmp" || err "failed to extract $asset"
[ -f "$tmp/$BIN" ] || err "archive did not contain expected binary '$BIN'"

mkdir -p "$dest" || err "cannot create install dir: $dest"
install -m 0755 "$tmp/$BIN" "$dest/$BIN" 2>/dev/null \
  || { cp "$tmp/$BIN" "$dest/$BIN" && chmod 0755 "$dest/$BIN"; } \
  || err "failed to install to $dest (try: INSTALL_DIR=/some/writable/dir, or run as root)"

info "installed $BIN -> $dest/$BIN"

# --- PATH hint --------------------------------------------------------------
case ":$PATH:" in
  *":$dest:"*) ;;
  *) info "note: $dest is not on your PATH. Add it, e.g.: export PATH=\"$dest:\$PATH\"" ;;
esac

"$dest/$BIN" --version 2>/dev/null || info "run '$BIN --help' to get started"
