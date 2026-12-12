#!/usr/bin/env bash
# Install BillingHub ACS (Rust) as a systemd service.
#   sudo ./install.sh ./billinghub-acs-x86_64-linux-musl
# Re-running upgrades the binary and keeps config + database.
set -euo pipefail

BIN_SRC="${1:-./billinghub-acs}"
[ -f "$BIN_SRC" ] || { echo "binary not found: $BIN_SRC" >&2; exit 1; }
[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 1; }
HERE="$(cd "$(dirname "$0")" && pwd)"

id bhacs >/dev/null 2>&1 || useradd --system --home /var/lib/billinghub-acs --shell /usr/sbin/nologin bhacs
install -d -o bhacs -g bhacs -m 750 /var/lib/billinghub-acs /var/lib/billinghub-acs/files
install -d -m 755 /etc/billinghub-acs

systemctl stop billinghub-acs 2>/dev/null || true
install -m 755 "$BIN_SRC" /usr/local/bin/billinghub-acs

if [ ! -f /etc/billinghub-acs/config.toml ]; then
  PASS="$(head -c 18 /dev/urandom | base64 | tr -dc 'A-Za-z0-9' | head -c 16)"
  sed "s/^admin_password = .*/admin_password = \"$PASS\"/" "$HERE/../config.example.toml" > /etc/billinghub-acs/config.toml
  chown root:bhacs /etc/billinghub-acs/config.toml
  chmod 640 /etc/billinghub-acs/config.toml
  echo "$PASS" > /root/billinghub-acs-admin.txt
  chmod 600 /root/billinghub-acs-admin.txt
  echo "admin password written to /root/billinghub-acs-admin.txt"
fi

install -m 644 "$HERE/billinghub-acs.service" /etc/systemd/system/billinghub-acs.service
systemctl daemon-reload
systemctl enable --now billinghub-acs
sleep 1
systemctl --no-pager --lines=5 status billinghub-acs || true
echo
echo "UI   : http://<server>:3000"
echo "CWMP : http://<server>:7547   (ACS URL on the ONT)"
echo "NBI  : http://<server>:7557"
