#!/bin/sh
# noground installer.
#   curl -fsSL https://tcmartin.github.io/noground/install.sh | sh
# Downloads a release from GitHub, checks it against the release's SHA256SUMS
# file, and installs it without sudo. Mac: ~/Applications/noground.app.
# Linux: ~/.local/bin/noground.
#
# Settings (environment variables):
#   NOGROUND_VERSION       release tag to install, such as v0.5.0 (default: latest)
#   NOGROUND_DOWNLOAD_BASE folder URL holding the release files; for testing only
set -eu

REPO="tcmartin/noground"

say() { printf '%s\n' "$*"; }
fail() { printf 'noground install: %s\n' "$*" >&2; exit 1; }

if [ -n "${NOGROUND_DOWNLOAD_BASE:-}" ]; then
  BASE="${NOGROUND_DOWNLOAD_BASE%/}"
elif [ -n "${NOGROUND_VERSION:-}" ]; then
  BASE="https://github.com/$REPO/releases/download/$NOGROUND_VERSION"
else
  BASE="https://github.com/$REPO/releases/latest/download"
fi

[ -n "${HOME:-}" ] || fail "HOME is not set"

case "$(uname -s)" in
  Darwin)
    [ "$(uname -m)" = "arm64" ] || fail "the Mac app needs Apple silicon (this Mac reports $(uname -m))"
    ASSET="noground-mac.zip" ;;
  Linux)
    case "$(uname -m)" in
      x86_64|amd64) ASSET="noground-linux-x86_64.tar.gz" ;;
      aarch64|arm64) ASSET="noground-linux-aarch64.tar.gz" ;;
      *) fail "no build for this CPU ($(uname -m)); see https://github.com/$REPO/releases" ;;
    esac ;;
  *) fail "this system ($(uname -s)) is not supported; noground runs on macOS and Linux" ;;
esac

if command -v sha256sum >/dev/null 2>&1; then
  sha256() { sha256sum "$1" | cut -d ' ' -f 1; }
elif command -v shasum >/dev/null 2>&1; then
  sha256() { shasum -a 256 "$1" | cut -d ' ' -f 1; }
else
  fail "need sha256sum or shasum to check the download"
fi
command -v curl >/dev/null 2>&1 || fail "need curl"

TMP="$(mktemp -d "${TMPDIR:-/tmp}/noground-install.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT INT TERM

say "Downloading $ASSET from $BASE"
curl -fsSL -o "$TMP/$ASSET" "$BASE/$ASSET" || fail "could not download $BASE/$ASSET"
curl -fsSL -o "$TMP/SHA256SUMS" "$BASE/SHA256SUMS" || fail "could not download $BASE/SHA256SUMS"

# Each line of SHA256SUMS is "<hash>  <file>". Take the hash for our file.
WANT="$(awk -v f="$ASSET" '$2 == f || $2 == "*" f { print $1; exit }' "$TMP/SHA256SUMS")"
[ -n "$WANT" ] || fail "SHA256SUMS has no entry for $ASSET, so I can't check it. Nothing was installed."
GOT="$(sha256 "$TMP/$ASSET")"
if [ "$GOT" != "$WANT" ]; then
  rm -f "$TMP/$ASSET"
  fail "checksum mismatch for $ASSET (expected $WANT, got $GOT). The download was deleted and nothing was installed."
fi
say "Checksum OK ($GOT)"

case "$ASSET" in
  noground-mac.zip)
    DEST="$HOME/Applications"
    mkdir -p "$DEST"
    ditto -x -k "$TMP/$ASSET" "$TMP/out" || fail "could not unpack $ASSET"
    [ -d "$TMP/out/noground.app" ] || fail "noground.app is not in the download"
    rm -rf "$DEST/noground.app"
    mv "$TMP/out/noground.app" "$DEST/noground.app"
    # Only this app; it is signed and notarized.
    xattr -dr com.apple.quarantine "$DEST/noground.app" 2>/dev/null || true
    say "Installed $DEST/noground.app"
    if [ -z "${NOGROUND_NO_OPEN:-}" ]; then
      say "Opening noground. Its setup window walks you through the rest."
      open "$DEST/noground.app" || say "Open $DEST/noground.app to finish setting up."
    else
      say "Open $DEST/noground.app to finish setting up."
    fi
    ;;
  *)
    DEST="$HOME/.local/bin"
    mkdir -p "$DEST" "$TMP/out"
    tar -xzf "$TMP/$ASSET" -C "$TMP/out" || fail "could not unpack $ASSET"
    [ -f "$TMP/out/noground/noground" ] || fail "the noground binary is not in the download"
    mv "$TMP/out/noground/noground" "$DEST/noground.new"
    chmod 755 "$DEST/noground.new"
    mv -f "$DEST/noground.new" "$DEST/noground"
    say "Installed $DEST/noground"
    case ":${PATH:-}:" in
      *":$DEST:"*) ;;
      *) say "$DEST is not on your PATH. Add it with:"
         say "  echo 'export PATH=\"\$HOME/.local/bin:\$PATH\"' >> ~/.profile"
         say "then open a new terminal." ;;
    esac
    say "Try: noground --version"
    ;;
esac
