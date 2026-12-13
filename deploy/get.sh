#!/bin/sh
# One-line installer: downloads the right package for this machine from GitHub Releases and runs install.sh.
#   curl -fsSL https://raw.githubusercontent.com/msramdan/genieacs-billinghub-rust/main/deploy/get.sh | sudo sh
# Options (env): BH_VERSION=v0.1.0 (default: latest), BH_PUBLIC_HOST=acs.domain.id,
#                BH_PKG_URL=http://mirror/billinghub-acs-x86_64.tar.gz (skip GitHub)
set -eu
REPO="msramdan/genieacs-billinghub-rust"

[ "$(id -u)" = 0 ] || { echo "Jalankan sebagai root:  curl -fsSL ... | sudo sh" >&2; exit 1; }
case "$(uname -m)" in
  x86_64|amd64)          ARCH=x86_64 ;;
  aarch64|arm64)         ARCH=aarch64 ;;
  armv7l|armv7*|armv8l)  ARCH=armv7 ;;
  *) echo "Arsitektur $(uname -m) belum didukung (butuh x86_64, aarch64, atau armv7)." >&2; exit 1 ;;
esac
if [ -n "${BH_PKG_URL:-}" ]; then
  URL="$BH_PKG_URL"            # mirror / offline: full URL of the .tar.gz
elif [ "${BH_VERSION:-latest}" = latest ]; then
  URL="https://github.com/$REPO/releases/latest/download/billinghub-acs-$ARCH.tar.gz"
else
  URL="https://github.com/$REPO/releases/download/$BH_VERSION/billinghub-acs-$ARCH.tar.gz"
fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
echo ">> Mengunduh paket $ARCH ..."
if command -v curl >/dev/null 2>&1; then
  curl -fL --retry 3 -o "$TMP/pkg.tar.gz" "$URL"
elif command -v wget >/dev/null 2>&1; then
  wget -q -O "$TMP/pkg.tar.gz" "$URL"
else
  echo "Butuh curl atau wget:  apt install -y curl" >&2; exit 1
fi
tar -xzf "$TMP/pkg.tar.gz" -C "$TMP"
echo ">> Memasang versi $(cat "$TMP/billinghub-acs-$ARCH/VERSION" 2>/dev/null || echo '?') ..."
cd "$TMP/billinghub-acs-$ARCH"
./install.sh
