#!/usr/bin/env bash
# Build static (musl) release packages for servers and STBs, from any machine with Docker.
#   ./deploy/build-release.sh            -> dist/billinghub-acs-{x86_64,aarch64,armv7}.tar.gz + SHA256SUMS
#   ARCHS="aarch64" ./deploy/build-release.sh
# Uses cargo-zigbuild (zig as cross C compiler for the bundled SQLite), no QEMU needed.
# Package names carry no version so ".../releases/latest/download/<name>" links stay stable;
# the version is in the VERSION file inside each package.
set -euo pipefail
cd "$(dirname "$0")/.."
ARCHS="${ARCHS:-x86_64 aarch64 armv7}"
VER="$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)"
declare -A TRIPLE=([x86_64]=x86_64-unknown-linux-musl [aarch64]=aarch64-unknown-linux-musl [armv7]=armv7-unknown-linux-musleabihf)
targets=""; for a in $ARCHS; do targets="$targets ${TRIPLE[$a]}"; done

export MSYS_NO_PATHCONV=1   # Git Bash on Windows: keep /io paths as-is
SRC="$(pwd -W 2>/dev/null || pwd)"
docker run --rm -v "$SRC:/io" -v bhacs-zig-cargo:/usr/local/cargo/registry -v bhacs-zig-target:/target \
  -e CARGO_TARGET_DIR=/target -w /io ghcr.io/rust-cross/cargo-zigbuild:latest sh -c "
    set -e
    for t in $targets; do rustup target add \$t >/dev/null; done
    for t in $targets; do cargo zigbuild --release --bin billinghub-acs --bin cpe-sim --target \$t; done
    mkdir -p /io/dist
    for t in $targets; do
      case \$t in x86_64*) a=x86_64;; aarch64*) a=aarch64;; armv7*) a=armv7;; esac
      d=/tmp/billinghub-acs-\$a; rm -rf \$d; mkdir -p \$d
      cp /target/\$t/release/billinghub-acs /target/\$t/release/cpe-sim \$d/
      cp deploy/install.sh deploy/setup-l2tp.sh deploy/billinghub-acs.service deploy/genieacs-export.js deploy/migrate-from-genieacs.sh config.example.toml \$d/
      cp -r docs \$d/docs
      echo $VER > \$d/VERSION
      chmod 755 \$d/billinghub-acs \$d/cpe-sim \$d/install.sh \$d/setup-l2tp.sh \$d/migrate-from-genieacs.sh
      tar -C /tmp -czf /io/dist/billinghub-acs-\$a.tar.gz billinghub-acs-\$a
    done
    cd /io/dist && sha256sum billinghub-acs-*.tar.gz > SHA256SUMS
  "
ls -l dist/
