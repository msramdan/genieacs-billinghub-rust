#!/usr/bin/env bash
# BillingHub ACS — L2TP server agar Summon bisa menjangkau ONT di balik MikroTik.
#
#   MikroTik (L2TP client) ──tunnel──> server ACS (L2TP server)
#   Setelah tunnel tersambung, server ACS punya route ke subnet IP modem lewat tunnel,
#   sehingga Connection Request (Summon) sampai ke ONT.
#
# Cara termudah: dashboard ACS > menu "VPN L2TP" (tambah / hapus router, salin script MikroTik).
# Dashboard menulis daftar router ke routers.conf; helper ini (root, dipicu systemd) menerapkannya.
#
# Pemakaian (sebagai root):
#   billinghub-l2tp init                          aktifkan helper untuk menu VPN L2TP (dipanggil install.sh)
#   billinghub-l2tp                               setup lewat terminal: pasang + router pertama (ditanya)
#   billinghub-l2tp add      <nama> <subnet,..>   tambah router MikroTik
#   billinghub-l2tp subnet   <nama> <subnet,..>   ganti daftar subnet modem sebuah router
#   billinghub-l2tp mikrotik <nama>               tampilkan lagi perintah untuk MikroTik (v6 & v7)
#   billinghub-l2tp status                        cek tunnel, route, dan ping modem
#   billinghub-l2tp remove   <nama>               hapus router
#   billinghub-l2tp sync                          terapkan daftar router (otomatis lewat systemd)
#   billinghub-l2tp uninstall                     hapus L2TP server dari ACS ini
#
# Tanpa interaksi (contoh):
#   BH_L2TP_ROUTER=mikrotik1 BH_L2TP_SUBNETS=10.195.0.0/23,10.200.0.0/22 billinghub-l2tp
# Opsi env:
#   BH_L2TP_ROUTER   nama router pertama (default mikrotik1)
#   BH_L2TP_SUBNETS  subnet IP modem, dipisah koma
#   BH_L2TP_NET      3 oktet jaringan tunnel (default 10.255.255 -> ACS 10.255.255.1)
#   BH_L2TP_CONNECT  alamat yang diisi di connect-to MikroTik (default: IP publik server ini)
set -euo pipefail

STATE_DIR="${BH_L2TP_STATE_DIR:-/var/lib/billinghub-acs/l2tp}"
STATE="$STATE_DIR/routers.conf"  # sumber data (ditulis dashboard ACS & perintah ini)
RUN=/run/billinghub-l2tp         # status untuk dashboard: server, peers/<nama>
ETC=/etc/billinghub-acs/l2tp     # salinan tervalidasi untuk hook ppp (milik root)
APPLIED="$ETC/routers"           # baris: <nama> <subnet,subnet>
CHAP=/etc/ppp/chap-secrets
HOOK_UP=/etc/ppp/ip-up.d/billinghub-acs-l2tp
HOOK_DOWN=/etc/ppp/ip-down.d/billinghub-acs-l2tp
UNIT_DIR=/etc/systemd/system
SELF=/usr/local/sbin/billinghub-l2tp
IFNAME="l2tp-acs"                # nama interface di MikroTik
MARK="BillingHub ACS - Summon"   # komentar rule di MikroTik
BEGIN="# BEGIN BillingHub ACS L2TP (dikelola otomatis, jangan diedit)"
END="# END BillingHub ACS L2TP"

say()  { printf '\033[1;32m>>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m!!\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[1;31mGAGAL:\033[0m %s\n' "$*" >&2; exit 1; }

[ "$(id -u)" = 0 ] || die "jalankan sebagai root, contoh: sudo $0 ${1:-}"

# ---------- helper IP ----------
ip2int() { local IFS=.; set -- $1; echo $(( (10#$1<<24) + (10#$2<<16) + (10#$3<<8) + 10#$4 )); }
int2ip() { echo "$(( ($1>>24)&255 )).$(( ($1>>16)&255 )).$(( ($1>>8)&255 )).$(( $1&255 ))"; }
is_cidr() {
  [[ "$1" =~ ^([0-9]{1,3})\.([0-9]{1,3})\.([0-9]{1,3})\.([0-9]{1,3})(/([0-9]{1,2}))?$ ]] || return 1
  local o; for o in "${BASH_REMATCH[1]}" "${BASH_REMATCH[2]}" "${BASH_REMATCH[3]}" "${BASH_REMATCH[4]}"; do (( 10#$o <= 255 )) || return 1; done
  [ -z "${BASH_REMATCH[6]}" ] || (( 10#${BASH_REMATCH[6]} >= 8 && 10#${BASH_REMATCH[6]} <= 32 ))
}
range() {            # cidr -> "awal akhir"
  local ip="${1%/*}" p=32; [[ "$1" == */* ]] && p="${1#*/}"
  local m=$(( (0xFFFFFFFF << (32 - 10#$p)) & 0xFFFFFFFF )) i; i=$(ip2int "$ip")
  echo "$(( i & m )) $(( (i & m) | (~m & 0xFFFFFFFF) ))"
}
normalize() {        # 10.195.1.0/23 -> 10.195.0.0/23 ; 10.1.1.1 -> 10.1.1.1/32
  local p=32; [[ "$1" == */* ]] && p="$((10#${1#*/}))"
  local a b; read -r a b <<<"$(range "$1")"; echo "$(int2ip "$a")/$p"
}
overlap() { local a1 a2 b1 b2; read -r a1 a2 <<<"$(range "$1")"; read -r b1 b2 <<<"$(range "$2")"; (( a1 <= b2 && b1 <= a2 )); }

# Periksa & rapikan daftar subnet. Gagal (return 1, pesan di $ERR) bila format salah, menutupi
# gateway internet server, atau bentrok dengan jaringan tunnel. Hasil rapi di $OUT.
ERR=""; OUT=""
check_subnets() {
  local list="$1" s n gw
  ERR=""; OUT=""
  gw="$(ip -4 route show default 2>/dev/null | awk '{print $3; exit}')"
  [ -n "$list" ] || { ERR="subnet modem belum diisi"; return 1; }
  for s in ${list//,/ }; do
    is_cidr "$s" || { ERR="format subnet salah: '$s' (contoh benar: 10.195.0.0/23)"; return 1; }
    n="$(normalize "$s")"
    if [ -n "$gw" ] && overlap "$n" "$gw/32"; then
      ERR="subnet $n mencakup gateway internet server ($gw). Server bisa putus internet — pakai subnet yang lebih spesifik."; return 1
    fi
    if overlap "$n" "$NET.0/24"; then ERR="subnet $n bentrok dengan jaringan tunnel $NET.0/24"; return 1; fi
    [[ ",$OUT," == *",$n,"* ]] || OUT="${OUT:+$OUT,}$n"
  done
}
local_overlap_warn() {   # peringatan saja: subnet bertumpuk dengan jaringan lokal server
  local s net
  for s in ${1//,/ }; do
    while read -r net; do
      if [ -n "$net" ] && overlap "$s" "$net"; then
        warn "subnet $s bertumpuk dengan jaringan lokal server ($net). Cek IP modem dengan: ip route get <ip-modem>"
      fi
    done < <(ip -4 -o addr show scope global 2>/dev/null | awk '$2 !~ /^ppp/ {print $4}' | while read -r c; do normalize "$c"; done)
  done
}

rnd() { head -c 48 /dev/urandom | base64 | tr -dc 'A-Za-z0-9' | head -c "$1"; }
valid_name() { [[ "$1" =~ ^[A-Za-z0-9][A-Za-z0-9_.-]{0,31}$ ]]; }
valid_pass() { [[ "$1" =~ ^[A-Za-z0-9]{8,64}$ ]]; }
valid_host() { [[ "$1" =~ ^[A-Za-z0-9]([A-Za-z0-9.-]{0,251}[A-Za-z0-9])?$ ]]; }
clean_note() { printf '%s' "${1:-}" | tr -cd '[:print:]' | cut -c1-80; }

# ---------- state (routers.conf) ----------
#   rev=<n>            naik setiap perubahan; dashboard membandingkannya dengan status ("sudah diterapkan")
#   connect=<ip/host>  connect-to di MikroTik (kosong = IP publik otomatis)
#   net=<a.b.c>        jaringan tunnel /24
#   router <nama> <password> <subnet,subnet> [catatan]
# File ini bisa ditulis user layanan ACS, jadi SEMUA isinya divalidasi sebelum dipakai sebagai root.
REV=0; CONNECT=""; NET="10.255.255"; R_NAME=(); R_PASS=(); R_SUB=(); R_NOTE=(); PERR=()
load_state() {
  local ln=0 line v kind name pass subs note i a b bad entry
  local -a lines=()
  REV=0; CONNECT=""; NET="10.255.255"; R_NAME=(); R_PASS=(); R_SUB=(); R_NOTE=(); PERR=()
  if [ -L "$STATE" ]; then PERR+=("routers.conf berupa symlink, diabaikan"); return 0; fi
  if [ -f "$STATE" ]; then
    while IFS= read -r line || [ -n "$line" ]; do
      ln=$((ln + 1)); line="${line%$'\r'}"
      case "$line" in
        ''|'#'*) ;;
        rev=*) v="${line#rev=}"; [[ "$v" =~ ^[0-9]{1,12}$ ]] && REV=$((10#$v)) ;;
        connect=*) v="${line#connect=}"
                   if [ -z "$v" ] || valid_host "$v"; then CONNECT="$v"; else PERR+=("baris $ln: alamat connect-to tidak valid"); fi ;;
        net=*) v="${line#net=}"
               if [[ "$v" =~ ^([0-9]{1,3})\.([0-9]{1,3})\.([0-9]{1,3})$ ]] && (( 10#${BASH_REMATCH[1]} <= 255 && 10#${BASH_REMATCH[2]} <= 255 && 10#${BASH_REMATCH[3]} <= 255 )); then NET="$v"
               else PERR+=("baris $ln: net tidak valid"); fi ;;
        'router '*) lines+=("$ln"$'\t'"$line") ;;
        *) PERR+=("baris $ln tidak dikenal") ;;
      esac
    done < "$STATE"
  fi
  [ -n "${BH_L2TP_NET:-}" ] && NET="$BH_L2TP_NET"
  [ -n "${BH_L2TP_CONNECT:-}" ] && CONNECT="$BH_L2TP_CONNECT"
  # router diproses setelah net diketahui (validasi subnet butuh $NET)
  for entry in "${lines[@]+"${lines[@]}"}"; do
    ln="${entry%%$'\t'*}"; line="${entry#*$'\t'}"
    note=""; read -r kind name pass subs note <<<"$line"
    valid_name "$name" || { PERR+=("baris $ln: nama router tidak valid"); continue; }
    valid_pass "$pass" || { PERR+=("router $name: password tidak valid"); continue; }
    if ! check_subnets "${subs:-}"; then PERR+=("router $name: $ERR"); continue; fi
    bad=""
    for i in "${!R_NAME[@]}"; do
      [ "${R_NAME[$i]}" = "$name" ] && bad="nama dobel"
      for a in ${OUT//,/ }; do for b in ${R_SUB[$i]//,/ }; do
        overlap "$a" "$b" && bad="subnet $a bentrok dengan router ${R_NAME[$i]}"
      done; done
    done
    [ -z "$bad" ] || { PERR+=("router $name: $bad"); continue; }
    R_NAME+=("$name"); R_PASS+=("$pass"); R_SUB+=("$OUT"); R_NOTE+=("$(clean_note "$note")")
  done
  return 0
}

save_state() {           # tulis atomik (mv), rev+1, milik user layanan ACS agar dashboard bisa mengubah
  local tmp i owner=root
  id bhacs >/dev/null 2>&1 && owner=bhacs
  install -d -m 750 "$STATE_DIR"; chown "$owner:$owner" "$STATE_DIR"
  tmp="$(mktemp "$STATE_DIR/.routers.XXXXXX")"
  {
    echo "# BillingHub ACS · L2TP Summon. Dikelola dari dashboard (menu VPN L2TP) atau billinghub-l2tp."
    echo "rev=$((REV + 1))"
    echo "connect=$CONNECT"
    echo "net=$NET"
    for i in "${!R_NAME[@]}"; do echo "router ${R_NAME[$i]} ${R_PASS[$i]} ${R_SUB[$i]} ${R_NOTE[$i]}"; done
  } > "$tmp"
  chmod 600 "$tmp"; chown -h "$owner:$owner" "$tmp"
  mv -f "$tmp" "$STATE"
  REV=$((REV + 1))
}
find_router() { local i; for i in "${!R_NAME[@]}"; do [ "${R_NAME[$i]}" = "$1" ] && { echo "$i"; return 0; }; done; return 1; }

# Pindahkan data dari versi pertama script (/etc/billinghub-acs/l2tp/{routers,settings}).
migrate_legacy() {
  [ -f "$ETC/settings" ] && [ ! -e "$STATE" ] || return 0
  local n s p netv connv
  netv="$(sed -n 's/^NET=\([0-9.]*\)$/\1/p' "$ETC/settings")"
  connv="$(sed -n 's/^CONNECT=\([A-Za-z0-9.-]*\)$/\1/p' "$ETC/settings")"
  load_state; [ -n "$netv" ] && NET="$netv"; CONNECT="$connv"
  while read -r n s; do
    [ -n "$n" ] || continue
    p="$(awk -v n="\"$n\"" '$1==n{gsub(/"/,"",$3); print $3}' "$CHAP" 2>/dev/null | head -1)"
    valid_name "$n" && valid_pass "$p" || continue
    R_NAME+=("$n"); R_PASS+=("$p"); R_SUB+=("$s"); R_NOTE+=("")
    sed -i "/^\"$n\" \* /d" "$CHAP"
  done < "$APPLIED"
  save_state; rm -f "$ETC/settings"
  say "data L2TP versi lama dipindahkan ke $STATE"
}

public_ip() {
  local ip=""
  if command -v curl >/dev/null 2>&1; then
    ip="$(curl -fs4 --max-time 5 https://api.ipify.org 2>/dev/null || true)"
  fi
  [[ "$ip" =~ ^[0-9.]+$ ]] || ip="$(hostname -I 2>/dev/null | awk '{print $1}')"
  echo "$ip"
}
status_get() { sed -n "s/^$1=//p" "$RUN/server" 2>/dev/null | head -1; }
effective_connect() {
  local c="$CONNECT"
  [ -n "$c" ] || c="$(status_get public_ip)"
  [ -n "$c" ] || c="$(public_ip)"
  echo "$c"
}
peer_iface() { awk '{print $1}' "$RUN/peers/$1" 2>/dev/null || true; }
peer_up() { local i; i="$(peer_iface "$1")"; [ -n "$i" ] && ip link show "$i" >/dev/null 2>&1; }

write_status() {   # write_status <state> <pesan>  -> $RUN/server, dibaca dashboard
  local tmp pub pts
  install -d -m 755 "$RUN" "$RUN/peers"
  pub="$(status_get public_ip)"; pts="$(status_get public_ip_ts)"
  if [ -z "$pub" ] || [ $(( $(date +%s) - ${pts:-0} )) -gt 86400 ]; then pub="$(public_ip)"; pts="$(date +%s)"; fi
  tmp="$(mktemp "$RUN/.server.XXXXXX")"
  {
    echo "ts=$(date +%s)"
    echo "state=$1"
    echo "rev=$REV"
    echo "message=$(printf '%s' "$2" | tr '\n' ' ' | cut -c1-600)"
    echo "xl2tpd=$(systemctl is-active xl2tpd 2>/dev/null || true)"
    echo "installed=$(command -v xl2tpd >/dev/null 2>&1 && echo yes || echo no)"
    echo "public_ip=$pub"
    echo "public_ip_ts=$pts"
    echo "net=$NET"
  } > "$tmp"
  chmod 644 "$tmp"; mv -f "$tmp" "$RUN/server"
}

# ---------- pasang L2TP server (paket + konfigurasi) ----------
install_server() {
  export DEBIAN_FRONTEND=noninteractive
  if ! command -v xl2tpd >/dev/null 2>&1 || ! command -v pppd >/dev/null 2>&1; then
    command -v apt-get >/dev/null 2>&1 || { ERR="xl2tpd belum terpasang dan apt-get tidak ada. Pasang paket xl2tpd + ppp secara manual."; return 1; }
    say "Memasang paket xl2tpd + ppp ..."
    write_status installing "Memasang paket xl2tpd + ppp di server (sekali saja, ±1 menit) ..."
    local k ok=""
    for k in 1 2 3 4 5 6; do   # apt bisa terkunci sebentar oleh unattended-upgrades
      if apt-get install -y xl2tpd ppp >/dev/null 2>&1 || { apt-get update -y >/dev/null 2>&1 && apt-get install -y xl2tpd ppp >/dev/null 2>&1; }; then ok=1; break; fi
      sleep 10
    done
    [ -n "$ok" ] || { ERR="gagal memasang xl2tpd (apt sedang dipakai / tidak ada internet). Coba di server: sudo apt-get install -y xl2tpd ppp"; return 1; }
  fi
  modprobe ppp_generic 2>/dev/null || true
  [ -e /dev/ppp ] || mknod /dev/ppp c 108 0 2>/dev/null || true

  local before; before="$( { cat /etc/xl2tpd/xl2tpd.conf /etc/ppp/options.billinghub-l2tp 2>/dev/null || true; } | md5sum)"
  if [ -f /etc/xl2tpd/xl2tpd.conf ] && ! grep -q 'BillingHub ACS' /etc/xl2tpd/xl2tpd.conf; then
    cp /etc/xl2tpd/xl2tpd.conf "/etc/xl2tpd/xl2tpd.conf.bak-$(date +%Y%m%d%H%M%S)"
  fi
  install -d /etc/xl2tpd
  cat > /etc/xl2tpd/xl2tpd.conf <<EOF
; Dibuat oleh BillingHub ACS (billinghub-l2tp) — tunnel Summon dari MikroTik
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

  # Hook: saat router tersambung, pasang route subnet modem miliknya ke interface ppp itu.
  install -d /etc/ppp/ip-up.d /etc/ppp/ip-down.d
  cat > "$HOOK_UP" <<'EOF'
#!/bin/sh
# BillingHub ACS: route subnet modem lewat tunnel L2TP milik router yang baru tersambung.
# PPP_IFACE/$1 = interface ppp, PPP_REMOTE/$5 = IP router di tunnel, $6 = ipparam (IP asal router),
# PEERNAME = user L2TP router.
IFACE="${PPP_IFACE:-$1}"; REMOTE="${PPP_REMOTE:-$5}"; PEER="${6:-}"
[ -n "$PEERNAME" ] && [ -n "$IFACE" ] || exit 0
echo "$PEERNAME" | grep -Eq '^[A-Za-z0-9][A-Za-z0-9_.-]{0,31}$' || exit 0
SUBNETS=$(awk -v n="$PEERNAME" '$1==n{print $2}' /etc/billinghub-acs/l2tp/routers 2>/dev/null)
mkdir -p /run/billinghub-l2tp/peers && chmod 755 /run/billinghub-l2tp /run/billinghub-l2tp/peers
echo "$IFACE $REMOTE ${PEER:--} $(date +%s)" > "/run/billinghub-l2tp/peers/$PEERNAME"
chmod 644 "/run/billinghub-l2tp/peers/$PEERNAME"
for net in $(echo "$SUBNETS" | tr ',' ' '); do
  ip route replace "$net" dev "$IFACE" proto static && logger -t billinghub-l2tp "$PEERNAME: route $net via $IFACE ($REMOTE)"
done
exit 0
EOF
  cat > "$HOOK_DOWN" <<'EOF'
#!/bin/sh
# BillingHub ACS: route ikut hilang bersama interface ppp; cukup bersihkan penanda.
IFACE="${PPP_IFACE:-$1}"
[ -n "$PEERNAME" ] || exit 0
echo "$PEERNAME" | grep -Eq '^[A-Za-z0-9][A-Za-z0-9_.-]{0,31}$' || exit 0
F="/run/billinghub-l2tp/peers/$PEERNAME"
[ "$(awk '{print $1}' "$F" 2>/dev/null)" = "$IFACE" ] && rm -f "$F"
logger -t billinghub-l2tp "$PEERNAME: tunnel $IFACE putus"
exit 0
EOF
  chmod 755 "$HOOK_UP" "$HOOK_DOWN"

  if command -v ufw >/dev/null 2>&1 && ufw status 2>/dev/null | grep -q 'Status: active'; then
    if ! ufw status 2>/dev/null | grep -q '1701/udp'; then
      ufw allow 1701/udp comment 'BillingHub L2TP' >/dev/null && say "ufw: UDP 1701 dibuka"
    fi
  fi

  systemctl enable xl2tpd >/dev/null 2>&1 || true
  # restart hanya bila konfigurasi berubah, agar tunnel yang sedang aktif tidak putus
  if [ "$before" != "$(cat /etc/xl2tpd/xl2tpd.conf /etc/ppp/options.billinghub-l2tp | md5sum)" ] \
     || ! systemctl is-active --quiet xl2tpd; then
    systemctl restart xl2tpd || true
    sleep 1
  fi
  systemctl is-active --quiet xl2tpd || { ERR="xl2tpd gagal jalan. Lihat di server: journalctl -u xl2tpd -n 30"; return 1; }
}

# ---------- terapkan state ke server ----------
apply_once() {
  local i n f iface net want tmp
  load_state
  install -d -m 755 "$RUN" "$RUN/peers"
  install -d -m 700 "$ETC"

  if [ "${#R_NAME[@]}" -gt 0 ]; then
    install_server || { write_status error "$ERR"; return 1; }
  fi

  # salinan tervalidasi untuk hook ppp
  tmp="$(mktemp "$ETC/.routers.XXXXXX")"
  for i in "${!R_NAME[@]}"; do echo "${R_NAME[$i]} ${R_SUB[$i]}"; done > "$tmp"
  chmod 600 "$tmp"; mv -f "$tmp" "$APPLIED"

  # chap-secrets: hanya blok BillingHub yang diganti, baris lain tidak disentuh
  if [ -d /etc/ppp ]; then
    touch "$CHAP"; chmod 600 "$CHAP"
    tmp="$(mktemp /etc/ppp/.chap.XXXXXX)"
    awk -v b="$BEGIN" -v e="$END" '$0==b{skip=1; next} $0==e{skip=0; next} !skip' "$CHAP" > "$tmp"
    if [ "${#R_NAME[@]}" -gt 0 ]; then
      { echo "$BEGIN"; for i in "${!R_NAME[@]}"; do echo "\"${R_NAME[$i]}\" * \"${R_PASS[$i]}\" *"; done; echo "$END"; } >> "$tmp"
    fi
    cat "$tmp" > "$CHAP"; rm -f "$tmp"
  fi

  # router yang sedang tersambung: samakan route dengan daftar subnet terbaru
  for i in "${!R_NAME[@]}"; do
    n="${R_NAME[$i]}"; peer_up "$n" || continue
    iface="$(peer_iface "$n")"
    want=" ${R_SUB[$i]//,/ } "
    while read -r net _; do
      if [ -n "$net" ] && [[ "$want" != *" $net "* ]]; then ip route del "$net" dev "$iface" 2>/dev/null || true; fi
    done < <(ip -4 route show dev "$iface" proto static 2>/dev/null)
    for net in ${R_SUB[$i]//,/ }; do ip route replace "$net" dev "$iface" proto static 2>/dev/null || true; done
  done

  # router yang sudah dihapus: putuskan sesinya
  for f in "$RUN"/peers/*; do
    [ -f "$f" ] || continue
    n="$(basename "$f")"
    find_router "$n" >/dev/null && continue
    iface="$(awk '{print $1}' "$f")"
    if [ -n "$iface" ] && [ -f "/run/$iface.pid" ]; then kill "$(head -1 "/run/$iface.pid")" 2>/dev/null || true; fi
    rm -f "$f"
  done

  if [ "${#PERR[@]}" -gt 0 ]; then
    write_status error "$(IFS=';'; echo "${PERR[*]}")"
  elif [ "${#R_NAME[@]}" -eq 0 ]; then
    write_status idle "Belum ada router"
  else
    write_status ok "${#R_NAME[@]} router aktif di server"
  fi
}

apply() {   # dikunci agar dashboard + terminal tidak bentrok; ulangi bila ada perubahan baru selama proses
  local k last=-1 rc=0
  install -d -m 755 "$RUN"
  exec 9>"$RUN/.lock"; flock 9
  migrate_legacy
  for k in 1 2 3 4 5; do
    load_state; [ "$REV" = "$last" ] && break
    last="$REV"; rc=0; apply_once || rc=1
  done
  exec 9>&-
  return $rc
}

# ---------- systemd: helper untuk menu VPN L2TP di dashboard ----------
init_helper() {
  local owner=root
  id bhacs >/dev/null 2>&1 && owner=bhacs
  install -d -m 750 "$STATE_DIR"; chown "$owner:$owner" "$STATE_DIR"
  [ "$(readlink -f "$0")" = "$SELF" ] || install -m 755 "$0" "$SELF"
  cat > "$UNIT_DIR/billinghub-l2tp.service" <<EOF
[Unit]
Description=BillingHub ACS L2TP - terapkan daftar router VPN
After=network-online.target
Wants=network-online.target

[Service]
Type=oneshot
ExecStart=$SELF sync
TimeoutStartSec=900

[Install]
WantedBy=multi-user.target
EOF
  cat > "$UNIT_DIR/billinghub-l2tp.path" <<EOF
[Unit]
Description=BillingHub ACS L2TP - pantau perubahan dari dashboard

[Path]
PathChanged=$STATE
Unit=billinghub-l2tp.service

[Install]
WantedBy=multi-user.target
EOF
  systemctl daemon-reload
  systemctl enable billinghub-l2tp.service billinghub-l2tp.path >/dev/null 2>&1
  systemctl restart billinghub-l2tp.path
  apply || true
  say "helper L2TP aktif — kelola router dari dashboard ACS, menu VPN L2TP"
}

# ---------- tampilan ----------
print_mikrotik() {
  local i net c
  i="$(find_router "$1")" || die "router '$1' tidak ada. Lihat: billinghub-l2tp status"
  c="$(effective_connect)"
  cat <<EOF

============ PERINTAH UNTUK MIKROTIK "$1" (RouterOS v6 & v7) ============
Buka MikroTik > New Terminal, salin SEMUA baris di bawah, tempel, Enter.
(Aman ditempel ulang: 3 baris pertama menghapus pengaturan lama BillingHub dulu.)

/interface l2tp-client remove [find name=$IFNAME]
/ip firewall address-list remove [find list=bh-acs-modem]
/ip firewall filter remove [find comment="$MARK"]
/interface l2tp-client add name=$IFNAME connect-to=$c user=${R_NAME[$i]} password=${R_PASS[$i]} use-ipsec=no profile=default add-default-route=no dial-on-demand=no keepalive-timeout=30 disabled=no comment="$MARK"
EOF
  for net in ${R_SUB[$i]//,/ }; do
    echo "/ip firewall address-list add list=bh-acs-modem address=$net comment=\"$MARK\""
  done
  cat <<EOF
/ip firewall filter add chain=forward in-interface=$IFNAME dst-address-list=bh-acs-modem action=accept comment="$MARK"
:do { /ip firewall filter move [find comment="$MARK"] destination=([find dynamic=no]->0) } on-error={}

Cek di MikroTik (status harus R / running, dapat IP $NET.x):
/interface l2tp-client print where name=$IFNAME
==========================================================================

EOF
}

status() {
  local i n iface remote peer net
  echo "helper    : $(systemctl is-active billinghub-l2tp.path 2>/dev/null || true) (menu VPN L2TP di dashboard)"
  echo "xl2tpd    : $(systemctl is-active xl2tpd 2>/dev/null || true)"
  echo "connect-to: $(effective_connect)   tunnel ACS: $NET.1"
  echo "terakhir  : $(status_get state) — $(status_get message)"
  [ "${#R_NAME[@]}" -gt 0 ] || { echo "(belum ada router)"; return 0; }
  for i in "${!R_NAME[@]}"; do
    n="${R_NAME[$i]}"
    if peer_up "$n"; then
      read -r iface remote peer _ < "$RUN/peers/$n"
      echo "router $n: TERSAMBUNG lewat $iface (IP di tunnel: $remote, dari: ${peer:--})"
    else
      echo "router $n: BELUM tersambung"
    fi
    for net in ${R_SUB[$i]//,/ }; do
      echo "   subnet $net -> $(ip route show "$net" 2>/dev/null | head -1 | grep . || echo 'belum ada route')"
    done
  done
  echo
  echo "Tes ke modem:  ping -c3 <IP-modem>   lalu   curl -m5 -s -o /dev/null -w '%{http_code}\n' http://<IP-modem>:7547/"
}

uninstall() {
  systemctl disable --now billinghub-l2tp.path billinghub-l2tp.service >/dev/null 2>&1 || true
  rm -f "$UNIT_DIR/billinghub-l2tp.path" "$UNIT_DIR/billinghub-l2tp.service"
  systemctl daemon-reload 2>/dev/null || true
  systemctl stop xl2tpd >/dev/null 2>&1 || true
  systemctl disable xl2tpd >/dev/null 2>&1 || true
  local bak tmp; bak="$(ls -1t /etc/xl2tpd/xl2tpd.conf.bak-* 2>/dev/null | head -1)"
  [ -n "$bak" ] && cp "$bak" /etc/xl2tpd/xl2tpd.conf
  if [ -f "$CHAP" ]; then
    tmp="$(mktemp)"
    awk -v b="$BEGIN" -v e="$END" '$0==b{skip=1; next} $0==e{skip=0; next} !skip' "$CHAP" > "$tmp"
    cat "$tmp" > "$CHAP"; rm -f "$tmp"
  fi
  rm -f "$HOOK_UP" "$HOOK_DOWN" /etc/ppp/options.billinghub-l2tp "$STATE"
  rm -rf "$ETC" "$RUN"
  say "L2TP server BillingHub dihapus (paket xl2tpd dibiarkan; hapus dengan: apt purge xl2tpd)"
}

# ---------- perintah ----------
cmd_add() {   # cmd_add <nama> <subnets> [catatan]
  load_state
  valid_name "$1" || die "nama router hanya boleh huruf, angka, titik, minus, garis bawah (maks 32): '$1'"
  find_router "$1" >/dev/null && die "router '$1' sudah ada. Pakai: billinghub-l2tp subnet $1 <subnet,...>"
  check_subnets "$2" || die "$ERR"
  local subs="$OUT" i a b
  for i in "${!R_NAME[@]}"; do for a in ${subs//,/ }; do for b in ${R_SUB[$i]//,/ }; do
    overlap "$a" "$b" && die "subnet $a bentrok dengan router ${R_NAME[$i]} ($b)"
  done; done; done
  local_overlap_warn "$subs"
  R_NAME+=("$1"); R_PASS+=("$(rnd 16)"); R_SUB+=("$subs"); R_NOTE+=("$(clean_note "${3:-}")")
  save_state
  apply || warn "$(status_get message)"
  load_state
  say "router '$1' ditambahkan, subnet modem: $subs"
}

cmd="${1:-setup}"
case "$cmd" in
  sync) apply ;;
  init) init_helper ;;
  setup)
    [ -f "$UNIT_DIR/billinghub-l2tp.path" ] || init_helper
    load_state
    if [ -n "${BH_L2TP_NET:-}${BH_L2TP_CONNECT:-}" ]; then save_state; fi
    name="${BH_L2TP_ROUTER:-mikrotik1}"
    if find_router "$name" >/dev/null; then
      say "router '$name' sudah ada, konfigurasi lama dipakai"
      apply || die "$(status_get message)"
      load_state
    else
      subnets="${BH_L2TP_SUBNETS:-}"
      if [ -z "$subnets" ] && [ -t 0 ]; then
        echo
        echo "Masukkan subnet IP modem di MikroTik '$name' (WAN TR-069 dan/atau pool PPPoE),"
        echo "pisahkan dengan koma. Contoh: 10.195.0.0/23,10.200.0.0/22"
        read -r -p "Subnet modem: " subnets
      fi
      [ -n "$subnets" ] || die "subnet modem kosong. Ulangi dengan: BH_L2TP_SUBNETS=10.195.0.0/23 billinghub-l2tp"
      cmd_add "$name" "$subnets"
    fi
    [ "$(status_get xl2tpd)" = active ] || die "$(status_get message)"
    say "L2TP server aktif di UDP 1701 (IP tunnel ACS: $NET.1)"
    print_mikrotik "$name"
    echo "Perintah ini bisa ditampilkan lagi kapan saja:  sudo billinghub-l2tp mikrotik $name"
    echo "atau dari dashboard ACS, menu VPN L2TP."
    echo "PENTING: buka UDP 1701 di firewall / security group provider VPS."
    ;;
  add)
    [ $# -ge 3 ] || die "pakai: billinghub-l2tp add <nama> <subnet,...> [catatan]"
    cmd_add "$2" "$3" "${4:-}"
    print_mikrotik "$2" ;;
  subnet)
    [ $# -ge 3 ] || die "pakai: billinghub-l2tp subnet <nama> <subnet,...>"
    load_state; i="$(find_router "$2")" || die "router '$2' tidak ada. Lihat: billinghub-l2tp status"
    check_subnets "$3" || die "$ERR"
    subs="$OUT"
    for j in "${!R_NAME[@]}"; do
      [ "$j" = "$i" ] && continue
      for a in ${subs//,/ }; do for b in ${R_SUB[$j]//,/ }; do
        overlap "$a" "$b" && die "subnet $a bentrok dengan router ${R_NAME[$j]} ($b)"
      done; done
    done
    local_overlap_warn "$subs"
    R_SUB[$i]="$subs"; save_state; apply || warn "$(status_get message)"
    say "subnet '$2' sekarang: $subs"
    echo "   Jangan lupa samakan address-list di MikroTik:  billinghub-l2tp mikrotik $2" ;;
  mikrotik) [ $# -ge 2 ] || die "pakai: billinghub-l2tp mikrotik <nama>"; load_state; print_mikrotik "$2" ;;
  status)   load_state; status ;;
  remove)
    [ $# -ge 2 ] || die "pakai: billinghub-l2tp remove <nama>"
    load_state; i="$(find_router "$2")" || die "router '$2' tidak ada"
    unset 'R_NAME[i]' 'R_PASS[i]' 'R_SUB[i]' 'R_NOTE[i]'
    R_NAME=("${R_NAME[@]+"${R_NAME[@]}"}"); R_PASS=("${R_PASS[@]+"${R_PASS[@]}"}")
    R_SUB=("${R_SUB[@]+"${R_SUB[@]}"}"); R_NOTE=("${R_NOTE[@]+"${R_NOTE[@]}"}")
    save_state; apply || true
    say "router '$2' dihapus (hapus juga interface $IFNAME di MikroTik-nya)" ;;
  uninstall) uninstall ;;
  -h|--help|help) sed -n '2,29p' "$0" | sed 's/^# \{0,1\}//' ;;
  *) die "perintah tidak dikenal: $cmd (lihat: billinghub-l2tp help)" ;;
esac
