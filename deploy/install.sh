#!/usr/bin/env bash
# Install / upgrade BillingHub ACS (Rust) as a systemd service.
#   tar xzf billinghub-acs-<ver>-<arch>.tar.gz && cd billinghub-acs-<ver>-<arch> && sudo ./install.sh
#   sudo ./install.sh /path/to/billinghub-acs        (explicit binary)
# Re-running upgrades the binary and keeps config + database.
set -euo pipefail

[ "$(id -u)" = 0 ] || { echo "jalankan sebagai root (sudo)" >&2; exit 1; }
HERE="$(cd "$(dirname "$0")" && pwd)"
BIN_SRC="${1:-$HERE/billinghub-acs}"
[ -f "$BIN_SRC" ] || { echo "binary tidak ditemukan: $BIN_SRC" >&2; exit 1; }
if ! "$BIN_SRC" --version >/dev/null 2>&1; then
  echo "binary tidak bisa dijalankan di arsitektur ini ($(uname -m)). Pakai paket yang sesuai:" >&2
  echo "  x86_64 -> *-x86_64.tar.gz · aarch64/arm64 -> *-aarch64.tar.gz · armv7l -> *-armv7.tar.gz" >&2
  exit 1
fi
EXAMPLE="$HERE/config.example.toml"; [ -f "$EXAMPLE" ] || EXAMPLE="$HERE/../config.example.toml"
SERVICE="$HERE/billinghub-acs.service"; [ -f "$SERVICE" ] || SERVICE="$HERE/../deploy/billinghub-acs.service"

id bhacs >/dev/null 2>&1 || useradd --system --home /var/lib/billinghub-acs --shell /usr/sbin/nologin bhacs
install -d -o bhacs -g bhacs -m 750 /var/lib/billinghub-acs /var/lib/billinghub-acs/files
install -d -m 755 /etc/billinghub-acs

systemctl stop billinghub-acs 2>/dev/null || true
install -m 755 "$BIN_SRC" /usr/local/bin/billinghub-acs
[ -f "$HERE/cpe-sim" ] && install -m 755 "$HERE/cpe-sim" /usr/local/bin/billinghub-cpe-sim
# L2TP untuk Summon lewat MikroTik (menu VPN L2TP di dashboard, docs/l2tp-summon.md)
[ -f "$HERE/setup-l2tp.sh" ] && install -m 755 "$HERE/setup-l2tp.sh" /usr/local/sbin/billinghub-l2tp

if [ ! -f /etc/billinghub-acs/config.toml ]; then
  rnd() { head -c 32 /dev/urandom | base64 | tr -dc 'A-Za-z0-9' | head -c "$1"; }
  PASS="$(rnd 16)"; CRPASS="$(rnd 20)"
  IP="${BH_PUBLIC_HOST:-$(hostname -I 2>/dev/null | awk '{print $1}')}"
  sed -e "s/^admin_password = .*/admin_password = \"$PASS\"/" \
      -e "s/^cr_username = .*/cr_username = \"bhacs\"                # dipasang ke ONT agar summon berhasil/" \
      -e "s/^cr_password = .*/cr_password = \"$CRPASS\"/" \
      -e "s|^fs_url      = .*|fs_url      = \"http://${IP:-127.0.0.1}:7567\"   # ganti ke domain/IP publik bila perlu|" \
      "$EXAMPLE" > /etc/billinghub-acs/config.toml
  chown root:bhacs /etc/billinghub-acs/config.toml
  chmod 640 /etc/billinghub-acs/config.toml
  printf 'username: admin\npassword: %s\n' "$PASS" > /root/billinghub-acs-admin.txt
  chmod 600 /root/billinghub-acs-admin.txt
  echo "akun admin awal disimpan di /root/billinghub-acs-admin.txt"
fi

install -m 644 "$SERVICE" /etc/systemd/system/billinghub-acs.service
systemctl daemon-reload
systemctl enable --now billinghub-acs
sleep 1
systemctl --no-pager --lines=5 status billinghub-acs || true
# helper menu VPN L2TP: hanya memantau daftar router; xl2tpd baru dipasang saat router pertama ditambahkan
if [ -x /usr/local/sbin/billinghub-l2tp ]; then
  /usr/local/sbin/billinghub-l2tp init >/dev/null 2>&1 || echo "catatan: helper VPN L2TP gagal diaktifkan (jalankan: sudo billinghub-l2tp init)"
fi
H="$(hostname -I 2>/dev/null | awk '{print $1}')"
echo
echo "UI   : http://${H:-<server>}:3000   (login: lihat /root/billinghub-acs-admin.txt)"
echo "CWMP : http://${H:-<server>}:7547   (ACS URL di ONT)"
echo "NBI  : http://${H:-<server>}:7557   (URL GenieACS untuk billing)"
echo "Buka port 7547, 7557, 3000, 7567/tcp di firewall bila aktif."
