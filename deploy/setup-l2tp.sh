#!/usr/bin/env bash
# BillingHub ACS — L2TP server agar Summon bisa menjangkau ONT di balik MikroTik.
#
#   MikroTik (L2TP client) ──tunnel──> server ACS (L2TP server)
#   Setelah tunnel tersambung, server ACS punya route ke subnet IP modem lewat tunnel,
#   sehingga Connection Request (Summon) sampai ke ONT.
#
# Pemakaian (sebagai root):
#   setup-l2tp.sh                              pasang L2TP server + router pertama (ditanya)
#   setup-l2tp.sh add      <nama> <subnet,..>  tambah router MikroTik lain
#   setup-l2tp.sh subnet   <nama> <subnet,..>  ganti daftar subnet modem sebuah router
#   setup-l2tp.sh mikrotik <nama>              tampilkan lagi perintah untuk MikroTik
#   setup-l2tp.sh status                       cek tunnel, route, dan ping modem
#   setup-l2tp.sh remove   <nama>              hapus router
#   setup-l2tp.sh uninstall                    hapus L2TP server dari ACS ini
#
# Tanpa interaksi (contoh):
#   BH_L2TP_ROUTER=mikrotik1 BH_L2TP_SUBNETS=10.195.0.0/23,10.200.0.0/22 setup-l2tp.sh
# Opsi env:
#   BH_L2TP_ROUTER   nama router pertama (default mikrotik1)
#   BH_L2TP_SUBNETS  subnet IP modem, dipisah koma
#   BH_L2TP_NET      3 oktet jaringan tunnel (default 10.255.255 -> ACS 10.255.255.1)
#   BH_L2TP_CONNECT  alamat yang diisi di connect-to MikroTik (default: IP publik server ini)
set -euo pipefail

DIR=/etc/billinghub-acs/l2tp
ROUTERS="$DIR/routers"           # baris: <nama> <subnet,subnet>
SETTINGS="$DIR/settings"         # NET=..., CONNECT=...
CHAP=/etc/ppp/chap-secrets
HOOK_UP=/etc/ppp/ip-up.d/billinghub-acs-l2tp
HOOK_DOWN=/etc/ppp/ip-down.d/billinghub-acs-l2tp
IFNAME="l2tp-acs"                # nama interface di MikroTik
MARK="BillingHub ACS - Summon"   # komentar rule di MikroTik

say()  { printf '\033[1;32m>>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m!!\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[1;31mGAGAL:\033[0m %s\n' "$*" >&2; exit 1; }

[ "$(id -u)" = 0 ] || die "jalankan sebagai root, contoh: sudo bash $0"

# ---------- helper IP ----------
ip2int() { local IFS=.; set -- $1; echo $(( ($1<<24) + ($2<<16) + ($3<<8) + $4 )); }
int2ip() { echo "$(( ($1>>24)&255 )).$(( ($1>>16)&255 )).$(( ($1>>8)&255 )).$(( $1&255 ))"; }
is_cidr() {
  [[ "$1" =~ ^([0-9]{1,3})\.([0-9]{1,3})\.([0-9]{1,3})\.([0-9]{1,3})(/([0-9]{1,2}))?$ ]] || return 1
  local o; for o in "${BASH_REMATCH[1]}" "${BASH_REMATCH[2]}" "${BASH_REMATCH[3]}" "${BASH_REMATCH[4]}"; do (( o <= 255 )) || return 1; done
  [ -z "${BASH_REMATCH[6]}" ] || (( BASH_REMATCH[6] >= 8 && BASH_REMATCH[6] <= 32 ))
}
range() {            # cidr -> "awal akhir"
  local ip="${1%/*}" p=32; [[ "$1" == */* ]] && p="${1#*/}"
  local m=$(( (0xFFFFFFFF << (32 - p)) & 0xFFFFFFFF )) i; i=$(ip2int "$ip")
  echo "$(( i & m )) $(( (i & m) | (~m & 0xFFFFFFFF) ))"
}
normalize() {        # 10.195.1.0/23 -> 10.195.0.0/23 ; 10.1.1.1 -> 10.1.1.1/32
  local p=32; [[ "$1" == */* ]] && p="${1#*/}"
  local a b; read -r a b <<<"$(range "$1")"; echo "$(int2ip "$a")/$p"
}
overlap() { local a1 a2 b1 b2; read -r a1 a2 <<<"$(range "$1")"; read -r b1 b2 <<<"$(range "$2")"; (( a1 <= b2 && b1 <= a2 )); }

# Periksa & rapikan daftar subnet. Menolak subnet yang menutupi gateway internet server.
check_subnets() {
  local list="$1" out="" s n gw net
  gw="$(ip -4 route show default 2>/dev/null | awk '{print $3; exit}')"
  [ -n "$list" ] || die "subnet modem belum diisi"
  for s in ${list//,/ }; do
    is_cidr "$s" || die "format subnet salah: '$s' (contoh benar: 10.195.0.0/23)"
    n="$(normalize "$s")"
    [ "$n" = "$s" ] || [ "$n" = "$s/32" ] || warn "subnet $s dirapikan menjadi $n"
    if [ -n "$gw" ] && overlap "$n" "$gw/32"; then
      die "subnet $n mencakup gateway internet server ($gw). Server bisa putus internet — pakai subnet yang lebih spesifik."
    fi
    if overlap "$n" "$NET.0/24"; then die "subnet $n bentrok dengan jaringan tunnel $NET.0/24 (ganti BH_L2TP_NET)"; fi
    while read -r net; do
      [ -n "$net" ] && overlap "$n" "$net" && warn "subnet $n bertumpuk dengan jaringan lokal server ($net). Cek IP modem dengan: ip route get <ip-modem>"
    done < <(ip -4 -o addr show scope global 2>/dev/null | awk '$2 !~ /^ppp/ {print $4}' | while read -r c; do normalize "$c"; done)
    out="${out:+$out,}$n"
  done
  echo "$out"
}

rnd() { head -c 48 /dev/urandom | base64 | tr -dc 'A-Za-z0-9' | head -c "$1"; }
valid_name() { [[ "$1" =~ ^[A-Za-z0-9][A-Za-z0-9_.-]{0,31}$ ]] || die "nama router hanya boleh huruf, angka, titik, minus, garis bawah (maks 32): '$1'"; }

load_settings() {
  NET=""; CONNECT=""
  # shellcheck disable=SC1090
  [ -f "$SETTINGS" ] && . "$SETTINGS"
  NET="${BH_L2TP_NET:-${NET:-10.255.255}}"
  CONNECT="${BH_L2TP_CONNECT:-$CONNECT}"
}
router_exists() { [ -f "$ROUTERS" ] && awk -v n="$1" '$1==n{f=1} END{exit !f}' "$ROUTERS"; }
router_subnets() { awk -v n="$1" '$1==n{print $2}' "$ROUTERS"; }
router_pass() { awk -v n="\"$1\"" '$1==n{gsub(/"/,"",$3); print $3}' "$CHAP"; }
router_iface() { cat "/run/billinghub-l2tp/$1" 2>/dev/null || true; }

public_ip() {
  local ip=""
  if command -v curl >/dev/null 2>&1; then
    ip="$(curl -fs4 --max-time 5 https://api.ipify.org 2>/dev/null || true)"
  fi
  [[ "$ip" =~ ^[0-9.]+$ ]] || ip="$(hostname -I 2>/dev/null | awk '{print $1}')"
  echo "$ip"
}

# ---------- pasang L2TP server ----------
install_server() {
  say "Memasang paket xl2tpd + ppp ..."
  export DEBIAN_FRONTEND=noninteractive
  if ! command -v xl2tpd >/dev/null 2>&1 || ! command -v pppd >/dev/null 2>&1; then
    apt-get update -y >/dev/null
    apt-get install -y xl2tpd ppp >/dev/null
  fi
  modprobe ppp_generic 2>/dev/null || true
  [ -e /dev/ppp ] || mknod /dev/ppp c 108 0 2>/dev/null || true

  install -d -m 700 "$DIR" /run/billinghub-l2tp
  touch "$ROUTERS"; chmod 600 "$ROUTERS"
  [ -n "$CONNECT" ] || CONNECT="$(public_ip)"
  printf 'NET=%s\nCONNECT=%s\n' "$NET" "$CONNECT" > "$SETTINGS"; chmod 600 "$SETTINGS"

  local before; before="$( { cat /etc/xl2tpd/xl2tpd.conf /etc/ppp/options.billinghub-l2tp 2>/dev/null || true; } | md5sum)"
  [ -f /etc/xl2tpd/xl2tpd.conf ] && ! grep -q 'BillingHub ACS' /etc/xl2tpd/xl2tpd.conf \
    && cp /etc/xl2tpd/xl2tpd.conf "/etc/xl2tpd/xl2tpd.conf.bak-$(date +%Y%m%d%H%M%S)"
  cat > /etc/xl2tpd/xl2tpd.conf <<EOF
; Dibuat oleh BillingHub ACS setup-l2tp.sh — tunnel Summon dari MikroTik
[global]
port = 1701
access control = no

[lns default]
ip range = $NET.2-$NET.250
local ip = $NET.1
require chap = yes
refuse pap = yes
require authentication = yes
name = billinghub-acs
pppoptfile = /etc/ppp/options.billinghub-l2tp
length bit = yes
EOF

  cat > /etc/ppp/options.billinghub-l2tp <<'EOF'
# BillingHub ACS — opsi PPP untuk tunnel L2TP Summon
auth
require-chap
refuse-pap
noccp
nodefaultroute
noproxyarp
mtu 1400
mru 1400
lcp-echo-interval 20
lcp-echo-failure 4
EOF

  touch "$CHAP"; chmod 600 "$CHAP"

  # Hook: saat router tersambung, pasang route subnet modem miliknya ke interface ppp itu.
  install -d /etc/ppp/ip-up.d /etc/ppp/ip-down.d
  cat > "$HOOK_UP" <<'EOF'
#!/bin/sh
# BillingHub ACS: route subnet modem lewat tunnel L2TP milik router yang baru tersambung.
# PPP_IFACE/$1 = interface ppp, PPP_REMOTE/$5 = IP router di tunnel, PEERNAME = user L2TP router.
IFACE="${PPP_IFACE:-$1}"; REMOTE="${PPP_REMOTE:-$5}"
[ -n "$PEERNAME" ] && [ -n "$IFACE" ] || exit 0
SUBNETS=$(awk -v n="$PEERNAME" '$1==n{print $2}' /etc/billinghub-acs/l2tp/routers 2>/dev/null)
[ -n "$SUBNETS" ] || exit 0
mkdir -p /run/billinghub-l2tp && echo "$IFACE" > "/run/billinghub-l2tp/$PEERNAME"
for net in $(echo "$SUBNETS" | tr ',' ' '); do
  ip route replace "$net" dev "$IFACE" && logger -t billinghub-l2tp "$PEERNAME: route $net via $IFACE ($REMOTE)"
done
exit 0
EOF
  cat > "$HOOK_DOWN" <<'EOF'
#!/bin/sh
# BillingHub ACS: route ikut hilang bersama interface ppp; cukup bersihkan penanda.
IFACE="${PPP_IFACE:-$1}"
[ -n "$PEERNAME" ] || exit 0
[ "$(cat "/run/billinghub-l2tp/$PEERNAME" 2>/dev/null)" = "$IFACE" ] && rm -f "/run/billinghub-l2tp/$PEERNAME"
logger -t billinghub-l2tp "$PEERNAME: tunnel $IFACE putus"
exit 0
EOF
  chmod 755 "$HOOK_UP" "$HOOK_DOWN"

  if command -v ufw >/dev/null 2>&1 && ufw status 2>/dev/null | grep -q 'Status: active'; then
    ufw allow 1701/udp comment 'BillingHub L2TP' >/dev/null && say "ufw: UDP 1701 dibuka"
  fi

  systemctl enable xl2tpd >/dev/null 2>&1 || true
  # restart hanya bila konfigurasi berubah, agar tunnel yang sedang aktif tidak putus
  if [ "$before" != "$(cat /etc/xl2tpd/xl2tpd.conf /etc/ppp/options.billinghub-l2tp | md5sum)" ] \
     || ! systemctl is-active --quiet xl2tpd; then
    systemctl restart xl2tpd
    sleep 1
  fi
  systemctl is-active --quiet xl2tpd || die "xl2tpd gagal jalan. Lihat: journalctl -u xl2tpd -n 30"
  ss -lunp 2>/dev/null | grep -q ':1701 ' || warn "port UDP 1701 belum terlihat listen"
  say "L2TP server aktif di UDP 1701 (IP tunnel ACS: $NET.1)"
}

# ---------- router ----------
add_router() {
  local name="$1" subnets="$2" pass tmp
  valid_name "$name"
  router_exists "$name" && die "router '$name' sudah ada. Pakai: $0 subnet $name <subnet,...>"
  subnets="$(check_subnets "$subnets")"
  pass="$(rnd 16)"
  tmp="$(mktemp)"; grep -v "^\"$name\" " "$CHAP" > "$tmp" || true
  echo "\"$name\" * \"$pass\" *" >> "$tmp"; cat "$tmp" > "$CHAP"; rm -f "$tmp"
  echo "$name $subnets" >> "$ROUTERS"
  say "router '$name' ditambahkan, subnet modem: $subnets"
}

set_subnets() {
  local name="$1" subnets="$2" old iface tmp net
  router_exists "$name" || die "router '$name' tidak ada. Lihat: $0 status"
  subnets="$(check_subnets "$subnets")"
  old="$(router_subnets "$name")"
  tmp="$(mktemp)"; awk -v n="$name" -v s="$subnets" '$1==n{$2=s} {print}' "$ROUTERS" > "$tmp"
  cat "$tmp" > "$ROUTERS"; rm -f "$tmp"
  iface="$(router_iface "$name")"
  if [ -n "$iface" ] && ip link show "$iface" >/dev/null 2>&1; then
    for net in ${old//,/ }; do ip route del "$net" dev "$iface" 2>/dev/null || true; done
    for net in ${subnets//,/ }; do ip route replace "$net" dev "$iface"; done
    say "route langsung diperbarui di $iface"
  fi
  say "subnet '$name' sekarang: $subnets"
  echo "   Jangan lupa samakan address-list di MikroTik:  $0 mikrotik $name"
}

remove_router() {
  local name="$1" tmp iface
  router_exists "$name" || die "router '$name' tidak ada"
  iface="$(router_iface "$name")"
  tmp="$(mktemp)"; awk -v n="$name" '$1!=n' "$ROUTERS" > "$tmp"; cat "$tmp" > "$ROUTERS"
  grep -v "^\"$name\" " "$CHAP" > "$tmp" || true; cat "$tmp" > "$CHAP"; rm -f "$tmp"
  if [ -n "$iface" ] && [ -f "/run/$iface.pid" ]; then
    kill "$(head -1 "/run/$iface.pid")" 2>/dev/null || true   # putuskan sesi yang masih aktif
  fi
  rm -f "/run/billinghub-l2tp/$name"
  say "router '$name' dihapus (hapus juga interface $IFNAME di MikroTik-nya)"
}

print_mikrotik() {
  local name="$1" pass subnets net
  router_exists "$name" || die "router '$name' tidak ada"
  pass="$(router_pass "$name")"; subnets="$(router_subnets "$name")"
  cat <<EOF

================ PERINTAH UNTUK MIKROTIK "$name" ================
Buka MikroTik > New Terminal, salin SEMUA baris di bawah, tempel, Enter.
(Bisa untuk RouterOS v6 dan v7. Aman ditempel ulang: 3 baris pertama
 menghapus pengaturan lama BillingHub dulu.)

/interface l2tp-client remove [find name=$IFNAME]
/ip firewall address-list remove [find list=bh-acs-modem]
/ip firewall filter remove [find comment="$MARK"]
/interface l2tp-client add name=$IFNAME connect-to=$CONNECT user=$name password=$pass use-ipsec=no profile=default add-default-route=no dial-on-demand=no keepalive-timeout=30 disabled=no comment="$MARK"
EOF
  for net in ${subnets//,/ }; do
    echo "/ip firewall address-list add list=bh-acs-modem address=$net comment=\"$MARK\""
  done
  cat <<EOF
/ip firewall filter add chain=forward in-interface=$IFNAME dst-address-list=bh-acs-modem action=accept comment="$MARK"
:do { /ip firewall filter move [find comment="$MARK"] destination=([find dynamic=no]->0) } on-error={}

Cek di MikroTik (status harus R / running, dapat IP $NET.x):
/interface l2tp-client print where name=$IFNAME
=================================================================

EOF
}

status() {
  local name subnets iface net ip
  echo "xl2tpd    : $(systemctl is-active xl2tpd 2>/dev/null || true)"
  echo "connect-to: ${CONNECT:-?}   tunnel ACS: $NET.1"
  [ -s "$ROUTERS" ] || { echo "(belum ada router)"; return; }
  while read -r name subnets; do
    [ -n "$name" ] || continue
    iface="$(router_iface "$name")"
    if [ -n "$iface" ] && ip link show "$iface" >/dev/null 2>&1; then
      ip="$(ip -4 -o addr show dev "$iface" | awk '{print $6}' | cut -d/ -f1)"
      echo "router $name: TERSAMBUNG lewat $iface (IP MikroTik di tunnel: ${ip:-?})"
    else
      echo "router $name: BELUM tersambung"
    fi
    for net in ${subnets//,/ }; do
      echo "   subnet $net -> $(ip route show "$net" 2>/dev/null | head -1 | grep . || echo 'belum ada route')"
    done
  done < "$ROUTERS"
  echo
  echo "Tes ke modem:  ping -c3 <IP-modem>   lalu   curl -m5 -s -o /dev/null -w '%{http_code}\n' http://<IP-modem>:7547/"
}

uninstall() {
  systemctl stop xl2tpd >/dev/null 2>&1 || true
  systemctl disable xl2tpd >/dev/null 2>&1 || true
  local bak; bak="$(ls -1t /etc/xl2tpd/xl2tpd.conf.bak-* 2>/dev/null | head -1)"
  [ -n "$bak" ] && cp "$bak" /etc/xl2tpd/xl2tpd.conf
  if [ -f "$ROUTERS" ]; then
    local tmp; tmp="$(mktemp)"
    awk 'NR==FNR{n["\""$1"\""]=1; next} !($1 in n)' "$ROUTERS" "$CHAP" > "$tmp" || true
    cat "$tmp" > "$CHAP"; rm -f "$tmp"
  fi
  rm -f "$HOOK_UP" "$HOOK_DOWN" /etc/ppp/options.billinghub-l2tp
  rm -rf "$DIR" /run/billinghub-l2tp
  say "L2TP server BillingHub dihapus (paket xl2tpd dibiarkan; hapus dengan: apt purge xl2tpd)"
}

# ---------- main ----------
load_settings
cmd="${1:-setup}"
case "$cmd" in
  setup)
    install_server
    name="${BH_L2TP_ROUTER:-mikrotik1}"
    if router_exists "$name"; then
      say "router '$name' sudah ada, konfigurasi lama dipakai"
    else
      subnets="${BH_L2TP_SUBNETS:-}"
      if [ -z "$subnets" ] && [ -t 0 ]; then
        echo
        echo "Masukkan subnet IP modem di MikroTik '$name' (WAN TR-069 dan/atau pool PPPoE),"
        echo "pisahkan dengan koma. Contoh: 10.195.0.0/23,10.200.0.0/22"
        read -r -p "Subnet modem: " subnets
      fi
      [ -n "$subnets" ] || die "subnet modem kosong. Ulangi dengan: BH_L2TP_SUBNETS=10.195.0.0/23 $0"
      add_router "$name" "$subnets"
    fi
    print_mikrotik "$name"
    echo "Perintah ini bisa ditampilkan lagi kapan saja:  sudo bash $0 mikrotik $name"
    echo "PENTING: buka UDP 1701 di firewall / security group provider VPS."
    ;;
  add)      [ $# -ge 3 ] || die "pakai: $0 add <nama> <subnet,...>"; [ -f "$SETTINGS" ] || die "jalankan '$0' (setup) dulu"
            add_router "$2" "$3"; print_mikrotik "$2" ;;
  subnet)   [ $# -ge 3 ] || die "pakai: $0 subnet <nama> <subnet,...>"; set_subnets "$2" "$3" ;;
  mikrotik) [ $# -ge 2 ] || die "pakai: $0 mikrotik <nama>"; print_mikrotik "$2" ;;
  status)   status ;;
  remove)   [ $# -ge 2 ] || die "pakai: $0 remove <nama>"; remove_router "$2" ;;
  uninstall) uninstall ;;
  -h|--help|help) sed -n '2,25p' "$0" | sed 's/^# \{0,1\}//' ;;
  *) die "perintah tidak dikenal: $cmd (lihat: $0 help)" ;;
esac
