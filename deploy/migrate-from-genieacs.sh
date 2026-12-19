#!/usr/bin/env bash
# BillingHub ACS — pindah dari GenieACS ke ACS Rust di SERVER YANG SAMA, data tetap:
#   device + parameter + TAG, akun login web (password lama tetap berlaku), cred CWMP / Connection Request,
#   ACS URL & periodic inform dari provision "inform", L2TP Summon (router, password, subnet modem).
#
#   curl -fsSL https://raw.githubusercontent.com/msramdan/genieacs-billinghub-rust/main/deploy/migrate-from-genieacs.sh -o migrate.sh
#   sudo bash migrate.sh
#
# Yang dilakukan:
#   1. backup (mongodump bila ada, env/nginx/L2TP) ke /root/genieacs-migrasi-<waktu>/ + rollback.sh
#   2. export data GenieACS (read-only) lalu matikan & disable genieacs-cwmp/nbi/fs/ui (MongoDB TIDAK dihapus)
#   3. pasang ACS Rust di port yang sama (3000/7547/7557/7567), impor data, pindahkan L2TP ke menu VPN L2TP
#   4. cek layanan. Gagal? jalankan  bash /root/genieacs-migrasi-<waktu>/rollback.sh
#
# Opsi env:
#   BH_VERSION=v0.1.4        versi ACS Rust (default: latest)
#   BH_PKG_FILE=/root/x.tgz  paket lokal (tanpa unduh);  BH_PKG_URL=http://...  mirror
#   BH_NBI_ALLOW_IPS=...     IP yang boleh akses NBI tanpa login (default: 127.0.0.1 + server BillingHub)
#   BH_YES=1                 tanpa konfirmasi
set -euo pipefail

REPO="msramdan/genieacs-billinghub-rust"
NBI_ALLOW="${BH_NBI_ALLOW_IPS:-127.0.0.1,206.237.97.28,206.237.97.30}"
CFG=/etc/billinghub-acs/config.toml
DB=/var/lib/billinghub-acs/acs.db
L2TP_STATE=/var/lib/billinghub-acs/l2tp/routers.conf
GENV=/opt/genieacs/genieacs.env
L2ENV=/opt/genieacs/l2tp-summon.env
SVCS="genieacs-cwmp genieacs-nbi genieacs-fs genieacs-ui"
STD_PROV=" bootstrap default inform refresh-hosts refresh-wlan refresh-lan useradmin "

say()  { printf '\033[1;32m>>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m!!\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[1;31mGAGAL:\033[0m %s\n' "$*" >&2; exit 1; }

[ "$(id -u)" = 0 ] || die "jalankan sebagai root:  sudo bash $0"
MONGOSH="$(command -v mongosh || true)"
[ -n "$MONGOSH" ] || die "mongosh tidak ada — server ini bukan GenieACS BillingHub?"
mq() { "$MONGOSH" --quiet genieacs --eval "$1"; }
NDEV="$(mq 'print(db.devices.countDocuments())' 2>/dev/null || true)"
[[ "$NDEV" =~ ^[0-9]+$ ]] || die "database genieacs tidak bisa dibaca lewat mongosh"
if [ -f /etc/systemd/system/billinghub-acs.service ]; then
  die "ACS Rust sudah terpasang (layanan billinghub-acs ada). Script ini untuk server yang masih GenieACS."
fi
# sisa percobaan yang gagal sebelum ACS Rust terpasang
[ -f "$DB" ] && mv "$DB" "$DB.gagal-$(date +%s)" && rm -f "$DB-wal" "$DB-shm"

# ---------- 1. baca pengaturan dari GenieACS ----------
# provision "inform": const url / informInterval / AcsUser / AcsPass. Nilai teks dicetak sebagai string JSON,
# yang juga string TOML yang sah, jadi bisa langsung masuk config.toml.
SETTINGS="$(mq '
const p = db.provisions.findOne({_id: "inform"}); const s = p ? p.script : "";
const g = (re) => { const m = s.match(re); return m ? m[1] : ""; };
print("URL=" + JSON.stringify(g(/const\s+url\s*=\s*"([^"]*)"/)));
print("USER=" + JSON.stringify(g(/const\s+AcsUser\s*=\s*"([^"]*)"/)));
print("PASS=" + JSON.stringify(g(/const\s+AcsPass\s*=\s*"([^"]*)"/)));
print("INTERVAL=" + g(/const\s+informInterval\s*=\s*(\d+)/));')"
sget() { printf '%s\n' "$SETTINGS" | sed -n "s/^$1=//p" | head -1; }
URL_J="$(sget URL)"; USER_J="$(sget USER)"; PASS_J="$(sget PASS)"; INTERVAL="$(sget INTERVAL)"
[[ "$INTERVAL" =~ ^[0-9]*$ ]] || INTERVAL=""
[ -n "$URL_J" ] && [ "$URL_J" != '""' ] || die "provision inform tidak berisi const url — cek manual"
[ -n "$USER_J" ] && [ "$USER_J" != '""' ] && [ -n "$PASS_J" ] && [ "$PASS_J" != '""' ] || die "AcsUser/AcsPass tidak ditemukan di provision inform"
URL_RAW="${URL_J:1:${#URL_J}-2}"
HOST="$(printf '%s' "$URL_RAW" | sed -E 's#^[a-z]+://([^/:]+).*#\1#')"
NUSERS="$(mq 'print(db.users.countDocuments())')"
NTAG="$(mq 'print(db.devices.countDocuments({_tags: {$exists: true, $ne: []}}))')"
EXTRA_PROV="$(mq 'db.provisions.find({}, {_id: 1}).forEach(p => print(p._id))' | while read -r p; do case "$STD_PROV" in *" $p "*) ;; *) printf '%s ' "$p" ;; esac; done)"

if [ -f /etc/nginx/.htpasswd-nbi ] && command -v openssl >/dev/null 2>&1; then
  P_RAW="$(mq 'const s=(db.provisions.findOne({_id:"inform"})||{}).script||""; const m=s.match(/const\s+AcsPass\s*=\s*"([^"]*)"/); print(m?m[1]:"")')"
  HT="$(awk -F: -v u="${USER_J:1:${#USER_J}-2}" '$1==u{print $2}' /etc/nginx/.htpasswd-nbi | head -1)"
  SALT="$(printf '%s' "$HT" | cut -d'$' -f3)"
  if [ -n "$HT" ] && [ "$(openssl passwd -apr1 -salt "$SALT" "$P_RAW")" = "$HT" ]; then :; else
    warn "login NBI nginx lama BEDA dengan AcsPass — NBI ACS Rust memakai ${USER_J} / AcsPass (server billing tetap boleh tanpa login)"
  fi
  unset P_RAW
fi

# L2TP Summon -> daftar router ACS Rust. Router & password dari chap-secrets; subnet dari hook route lama
# (format "case PEERNAME" untuk banyak router) atau dari l2tp-summon.env (satu router).
L2TP=0; R_LINES=(); R_NAMES=""; OTHER_CHAP=""
HOOK_OLD=/etc/ppp/ip-up.d/billinghub-modem-routes
ip2int() { local a b c d; IFS=. read -r a b c d <<<"$1"; echo $(( (10#$a << 24) | (10#$b << 16) | (10#$c << 8) | 10#$d )); }
crange() { local ip="${1%/*}" p=32 m i; [[ "$1" == */* ]] && p="${1#*/}"; m=$(( (0xFFFFFFFF << (32 - 10#$p)) & 0xFFFFFFFF )); i=$(ip2int "$ip"); echo "$(( i & m )) $(( (i & m) | (~m & 0xFFFFFFFF) ))"; }
coverlap() { local a1 a2 b1 b2; read -r a1 a2 <<<"$(crange "$1")"; read -r b1 b2 <<<"$(crange "$2")"; (( a1 <= b2 && b1 <= a2 )); }
subs_ok() { local s; [ -n "$1" ] || return 1; for s in ${1//,/ }; do [[ "$s" =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}(/[0-9]{1,2})?$ ]] || return 1; done; }
if [ -f "$L2ENV" ]; then
  l2v() { sed -n "s/^$1=//p" "$L2ENV" | head -1 | tr -d '\r"'"'"; }
  L2_USER="$(l2v BH_L2TP_USER)"; L2_SUBS="$(l2v BH_MODEM_SUBNETS | tr -d ' ')"
  L2_NET="$(l2v BH_L2TP_LOCAL_IP | sed -n 's/^\([0-9]*\.[0-9]*\.[0-9]*\)\.[0-9]*$/\1/p')"
  declare -A CASE_SUB=(); CASE_DEF=""; HAS_CASE=0
  if [ -f "$HOOK_OLD" ] && grep -q 'case' "$HOOK_OLD"; then
    HAS_CASE=1
    while IFS=$'\t' read -r n s; do
      s="$(printf '%s' "$s" | tr -d ' ')"
      if [ "$n" = '*' ]; then CASE_DEF="$s"; else CASE_SUB[$n]="$s"; fi
    done < <(sed -nE 's/^[[:space:]]*([A-Za-z0-9_.*-]+)\)[[:space:]]*SUBNETS="([^"]*)".*/\1\t\2/p' "$HOOK_OLD")
  fi
  # kandidat: router yang disebut eksplisit di hook dulu, lalu sisanya (subnet default / env)
  mapfile -t CHAP < <(awk '!/^#/ && NF>=3 {gsub(/"/,"",$1); gsub(/"/,"",$3); print $1, $3}' /etc/ppp/chap-secrets 2>/dev/null)
  ORDERED=()
  for ln in "${CHAP[@]+"${CHAP[@]}"}"; do n="${ln%% *}"; [ -n "${CASE_SUB[$n]+x}" ] && ORDERED+=("$ln"); done
  for ln in "${CHAP[@]+"${CHAP[@]}"}"; do n="${ln%% *}"; [ -z "${CASE_SUB[$n]+x}" ] && ORDERED+=("$ln"); done
  CHOSEN_SUBS=""; BAD=0
  for ln in "${ORDERED[@]+"${ORDERED[@]}"}"; do
    n="${ln%% *}"; pw="${ln#* }"
    if [ -n "${CASE_SUB[$n]+x}" ]; then s="${CASE_SUB[$n]}"
    elif [ "$HAS_CASE" = 1 ]; then s="$CASE_DEF"
    elif [ "$n" = "$L2_USER" ]; then s="$L2_SUBS"
    else OTHER_CHAP="$OTHER_CHAP $n"; continue; fi
    if [ -z "$s" ]; then OTHER_CHAP="$OTHER_CHAP $n(tanpa-subnet)"; continue; fi
    if ! [[ "$n" =~ ^[A-Za-z0-9][A-Za-z0-9_.-]{0,31}$ ]] || ! [[ "$pw" =~ ^[A-Za-z0-9]{8,64}$ ]] || ! subs_ok "$s"; then
      warn "router L2TP '$n': nama/password/subnet tidak standar"; BAD=1; continue
    fi
    clash=""
    for a in ${s//,/ }; do for b in ${CHOSEN_SUBS//,/ }; do coverlap "$a" "$b" && clash="$a"; done; done
    if [ -n "$clash" ]; then OTHER_CHAP="$OTHER_CHAP $n(subnet-bentrok-$clash)"; continue; fi
    R_LINES+=("router $n $pw $s dari GenieACS"); R_NAMES="$R_NAMES $n"; CHOSEN_SUBS="${CHOSEN_SUBS:+$CHOSEN_SUBS,}$s"
  done
  if [ "$BAD" = 0 ] && [ "${#R_LINES[@]}" -gt 0 ] && [ -n "$L2_NET" ]; then
    L2TP=1
  else
    warn "L2TP Summon tidak bisa dipindah otomatis — L2TP lama DIBIARKAN, pindahkan manual lewat menu VPN L2TP"
    R_LINES=(); R_NAMES=""
  fi
fi

echo
say "GenieACS di server ini:"
echo "   device: $NDEV (bertag: $NTAG)   user web: $NUSERS"
echo "   ACS URL: $URL_RAW   periodic inform: ${INTERVAL:-?} detik   user CWMP/CR: $USER_J"
if [ "$L2TP" = 1 ]; then
  echo "   L2TP Summon: tunnel $L2_NET.1, router:"
  for r in "${R_LINES[@]}"; do set -- $r; echo "     - $2  subnet $4"; done
fi
[ -n "$EXTRA_PROV" ] && warn "provision tambahan (TIDAK ikut, ACS Rust punya versi bawaannya): $EXTRA_PROV"
[ -n "$OTHER_CHAP" ] && warn "user L2TP yang TIDAK dipindah (baris chap-secrets dibiarkan, tanpa route):$OTHER_CHAP"
echo
DRY="${BH_DRY_RUN:-}"
if [ "${BH_YES:-}" != 1 ] && [ "$DRY" != 1 ]; then
  [ -t 0 ] || die "jalankan interaktif, atau pakai BH_YES=1"
  read -r -p "Lanjut migrasi ke ACS Rust? GenieACS akan dimatikan (data MongoDB tetap). [y/N] " a
  [[ "$a" =~ ^[yY]$ ]] || die "dibatalkan"
fi

# ---------- 2. unduh paket dulu (sebelum GenieACS dimatikan) ----------
case "$(uname -m)" in
  x86_64|amd64) ARCH=x86_64 ;; aarch64|arm64) ARCH=aarch64 ;; armv7l|armv7*|armv8l) ARCH=armv7 ;;
  *) die "arsitektur $(uname -m) belum didukung" ;;
esac
TMP="$(mktemp -d)"; chmod 755 "$TMP"; trap 'rm -rf "$TMP"' EXIT
if [ -n "${BH_PKG_FILE:-}" ]; then
  cp "$BH_PKG_FILE" "$TMP/pkg.tar.gz"
else
  if [ -n "${BH_PKG_URL:-}" ]; then U="$BH_PKG_URL"
  elif [ "${BH_VERSION:-latest}" = latest ]; then U="https://github.com/$REPO/releases/latest/download/billinghub-acs-$ARCH.tar.gz"
  else U="https://github.com/$REPO/releases/download/$BH_VERSION/billinghub-acs-$ARCH.tar.gz"; fi
  say "mengunduh $U"
  curl -fL --retry 3 -o "$TMP/pkg.tar.gz" "$U"
fi
tar -xzf "$TMP/pkg.tar.gz" -C "$TMP"
PKG="$(dirname "$(find "$TMP" -maxdepth 3 -name install.sh -path '*billinghub-acs*' | head -1)")"
[ -x "$PKG/billinghub-acs" ] || die "paket tidak berisi binary billinghub-acs"
grep -q import-genieacs <<<"$("$PKG/billinghub-acs" --help 2>&1)" || die "versi paket belum punya import-genieacs — pakai versi lebih baru"

if [ "$DRY" = 1 ]; then
  if [ -f "$PKG/genieacs-export.js" ]; then cp "$PKG/genieacs-export.js" "$TMP/export.js"
  else curl -fsSL "https://raw.githubusercontent.com/$REPO/main/deploy/genieacs-export.js" -o "$TMP/export.js"; fi
  say "UJI (dry run): export + impor ke database sementara ..."
  t0=$(date +%s)
  "$MONGOSH" --quiet genieacs "$TMP/export.js" > "$TMP/export.ndjson"
  echo "   export: $(grep -c '"t":"dev"' "$TMP/export.ndjson" || true) device, $(grep -c '"t":"user"' "$TMP/export.ndjson" || true) user, $(du -h "$TMP/export.ndjson" | cut -f1), $(( $(date +%s) - t0 )) detik"
  BH_DB_PATH="$TMP/uji.db" "$PKG/billinghub-acs" import-genieacs "$TMP/export.ndjson"
  say "UJI selesai — tidak ada yang diubah. Jalankan tanpa BH_DRY_RUN untuk migrasi sungguhan."
  exit 0
fi

# ---------- 3. backup ----------
BK="/root/genieacs-migrasi-$(date +%Y%m%d-%H%M%S)"
install -d -m 700 "$BK"
say "backup ke $BK"
if command -v mongodump >/dev/null 2>&1; then
  mongodump --quiet --db genieacs --gzip --archive="$BK/genieacs.mongo.gz" || warn "mongodump gagal (data tetap ada di MongoDB)"
else
  warn "mongodump tidak ada — data tetap aman di MongoDB (tidak dihapus)"
fi
for f in "$GENV" "$L2ENV" /opt/genieacs/acs-credentials.env /etc/nginx/sites-available/genieacs-nbi /etc/nginx/.htpasswd-nbi \
         /etc/xl2tpd/xl2tpd.conf /etc/ppp/chap-secrets /etc/ppp/options.xl2tpd \
         /etc/ppp/ip-up.d/billinghub-modem-routes /etc/ppp/ip-down.d/billinghub-modem-routes; do
  [ -e "$f" ] && { install -d "$BK/files$(dirname "$f")"; cp -a "$f" "$BK/files$f"; }
done
NGINX_SITE=0
[ -e /etc/nginx/sites-enabled/genieacs-nbi ] && NGINX_SITE=1

cat > "$BK/rollback.sh" <<EOF
#!/usr/bin/env bash
# Kembali ke GenieACS (data GenieACS tidak pernah dihapus). Data ACS Rust disimpan ke $BK/rust-*.
set -u
systemctl disable --now billinghub-acs billinghub-l2tp.path 2>/dev/null
[ -f $DB ] && mv $DB $BK/rust-acs.db.\$(date +%s) && rm -f $DB-wal $DB-shm
[ -f $L2TP_STATE ] && mv $L2TP_STATE $BK/rust-routers.conf.\$(date +%s)
[ -x /usr/local/sbin/billinghub-l2tp ] && [ $L2TP = 1 ] && /usr/local/sbin/billinghub-l2tp uninstall
cd $BK/files && for f in \$(find . -type f | sed 's#^\.##'); do install -d "\$(dirname "\$f")"; cp -a ".\$f" "\$f"; done
[ $NGINX_SITE = 1 ] && ln -sf /etc/nginx/sites-available/genieacs-nbi /etc/nginx/sites-enabled/genieacs-nbi && systemctl enable nginx && systemctl restart nginx
[ $L2TP = 1 ] && systemctl enable xl2tpd && systemctl restart xl2tpd
systemctl enable --now $SVCS
echo "GenieACS aktif lagi."
EOF
chmod 700 "$BK/rollback.sh"

# ---------- 4. export (read-only), lalu matikan GenieACS ----------
EXPORT="$BK/genieacs-export.ndjson"
if [ -f "$PKG/genieacs-export.js" ]; then cp "$PKG/genieacs-export.js" "$TMP/export.js"
else curl -fsSL "https://raw.githubusercontent.com/$REPO/main/deploy/genieacs-export.js" -o "$TMP/export.js"; fi
grep -q '"dev"' "$TMP/export.js" || die "genieacs-export.js tidak didapat"
say "export data GenieACS ..."
"$MONGOSH" --quiet genieacs "$TMP/export.js" > "$EXPORT"
chmod 600 "$EXPORT"
NEXP="$(grep -c '"t":"dev"' "$EXPORT" || true)"
[ "$NEXP" -ge "$NDEV" ] || die "export hanya $NEXP dari $NDEV device — dibatalkan, GenieACS tidak diubah"

say "mematikan GenieACS ($SVCS) ..."
systemctl disable --now $SVCS 2>/dev/null || true
if [ "$NGINX_SITE" = 1 ]; then
  rm -f /etc/nginx/sites-enabled/genieacs-nbi
  if [ -z "$(ls -A /etc/nginx/sites-enabled 2>/dev/null)" ]; then systemctl disable --now nginx || true; else systemctl reload nginx || systemctl restart nginx; fi
fi
for p in 3000 7547 7557 7567; do
  for _ in 1 2 3 4 5 6 7 8 9 10; do grep -q LISTEN <<<"$(ss -ltn "sport = :$p")" || break; sleep 1; done
  grep -q LISTEN <<<"$(ss -ltn "sport = :$p")" && { warn "port $p masih dipakai: $(ss -ltnp "sport = :$p" | tail -1)"; die "port $p bentrok — jalankan $BK/rollback.sh"; }
done

# ---------- 5. config + impor + pasang ----------
id bhacs >/dev/null 2>&1 || useradd --system --home /var/lib/billinghub-acs --shell /usr/sbin/nologin bhacs
install -d -o bhacs -g bhacs -m 750 /var/lib/billinghub-acs /var/lib/billinghub-acs/files
install -d -m 755 /etc/billinghub-acs
[ -f "$CFG" ] && cp -a "$CFG" "$BK/config.toml.sebelumnya"
sq() { printf '%s' "$1" | sed -e 's/[\\&|]/\\&/g'; }   # aman untuk bagian pengganti sed
U_S="$(sq "$USER_J")"; P_S="$(sq "$PASS_J")"; URL_S="$(sq "$URL_J")"
ALLOW_TOML="$(printf '%s' "$NBI_ALLOW" | tr -d ' ' | awk -F, '{for(i=1;i<=NF;i++) if($i!="") printf "%s\"%s\"", (n++?", ":""), $i}')"
FS_HOST="$(printf '%s' "$HOST" | tr -cd 'A-Za-z0-9.-')"
sed -e "s|^fs_url      = .*|fs_url      = \"http://${FS_HOST}:7567\"|" \
    -e "s|^admin_username = .*|admin_username = $U_S|" \
    -e "s|^admin_password = .*|admin_password = $P_S|" \
    -e "s|^nbi_username = .*|nbi_username = $U_S|" \
    -e "s|^nbi_password = .*|nbi_password = $P_S|" \
    -e "s|^nbi_allow_ips = .*|nbi_allow_ips = [$ALLOW_TOML]   # boleh tanpa login NBI (server billing)|" \
    -e "s|^cwmp_username = .*|cwmp_username = $U_S|" \
    -e "s|^cwmp_password = .*|cwmp_password = $P_S|" \
    -e "s|^cwmp_auth_optional = .*|cwmp_auth_optional = true   # seperti GenieACS: ONT tanpa cred tetap dilayani|" \
    -e "s|^acs_url = .*|acs_url = $URL_S|" \
    -e "s|^cr_username = .*|cr_username = $U_S|" \
    -e "s|^cr_password = .*|cr_password = $P_S|" \
    -e "s|^periodic_inform_interval = .*|periodic_inform_interval = ${INTERVAL:-0}|" \
    "$PKG/config.example.toml" > "$CFG.new"
grep -q "^cwmp_auth_optional = true" "$CFG.new" && grep -q "^nbi_allow_ips" "$CFG.new" || die "config.example.toml di paket terlalu lama"
mv "$CFG.new" "$CFG"; chown root:bhacs "$CFG"; chmod 640 "$CFG"
printf 'username: %s\npassword: (sama dengan login GenieACS sebelumnya)\n' "$USER_J" > /root/billinghub-acs-admin.txt; chmod 600 /root/billinghub-acs-admin.txt

say "impor ke ACS Rust ..."
if ! runuser -u bhacs -- "$PKG/billinghub-acs" -c "$CFG" import-genieacs - < "$EXPORT" > "$BK/import.log" 2>&1; then
  cat "$BK/import.log"; rm -f "$DB" "$DB-wal" "$DB-shm"
  die "impor gagal — kembali ke GenieACS:  bash $BK/rollback.sh"
fi
cat "$BK/import.log"

if [ "$L2TP" = 1 ]; then
  say "pindahkan L2TP Summon ($R_NAMES ) ke menu VPN L2TP ..."
  install -d -o bhacs -g bhacs -m 750 "$(dirname "$L2TP_STATE")"
  {
    echo "# BillingHub ACS · L2TP Summon. Dikelola dari dashboard (menu VPN L2TP) atau billinghub-l2tp."
    echo "rev=1"; echo "connect="; echo "net=$L2_NET"
    for r in "${R_LINES[@]}"; do echo "$r"; done
  } > "$L2TP_STATE"
  chown bhacs:bhacs "$L2TP_STATE"; chmod 600 "$L2TP_STATE"
  # baris chap lama & hook route lama diganti blok/hook milik ACS Rust (hook lain, mis. rute custom, tidak disentuh)
  for n in $R_NAMES; do sed -i "/^\"\{0,1\}$n\"\{0,1\}[[:space:]]/d" /etc/ppp/chap-secrets; done
  rm -f /etc/ppp/ip-up.d/billinghub-modem-routes /etc/ppp/ip-down.d/billinghub-modem-routes
fi

say "memasang ACS Rust ..."
(cd "$PKG" && ./install.sh) || warn "install.sh keluar dengan error"

# ---------- 6. cek ----------
ok=1
for _ in $(seq 1 20); do curl -fs -o /dev/null http://127.0.0.1:3000/ && break; sleep 1; done
code() { curl -s -o /dev/null -w '%{http_code}' "$@"; }
echo
echo "   UI   :3000  -> $(code http://127.0.0.1:3000/)"
echo "   NBI  :7557  -> $(code http://127.0.0.1:7557/devices/?projection=_id) (dari localhost, tanpa login)"
echo "   CWMP :7547  -> $(code -X POST http://127.0.0.1:7547/)"
NOW="$(curl -s -D - -o /dev/null 'http://127.0.0.1:7557/devices/?projection=_id' | tr -d '\r' | sed -n 's/^total: //Ip')"
echo "   device di ACS Rust: ${NOW:-?} (GenieACS: $NDEV)"
[[ "${NOW:-}" =~ ^[0-9]+$ ]] && [ "$NOW" -ge "$NDEV" ] || ok=0
systemctl is-active --quiet billinghub-acs || ok=0
if [ "$L2TP" = 1 ]; then
  for _ in $(seq 1 30); do [ "$(sed -n 's/^xl2tpd=//p' /run/billinghub-l2tp/server 2>/dev/null)" = active ] && break; sleep 2; done
  echo "   L2TP : $(sed -n 's/^message=//p' /run/billinghub-l2tp/server 2>/dev/null || echo '?')"
fi
echo
if [ "$ok" = 1 ]; then
  say "SELESAI. Login web pakai akun & password GenieACS yang lama."
  echo "   Modem tetap inform ke $URL_RAW (port sama). MongoDB & data GenieACS tidak dihapus."
  echo "   Kembali ke GenieACS bila perlu:  bash $BK/rollback.sh"
else
  warn "ada yang tidak beres — cek: journalctl -u billinghub-acs -n 50"
  warn "kembali ke GenieACS:  bash $BK/rollback.sh"
  exit 1
fi
