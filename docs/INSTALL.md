# Panduan instalasi BillingHub ACS (Rust)

BillingHub ACS berjalan di **Linux** (64-bit x86 atau ARM). Binary-nya statis (musl), jadi tidak butuh
MongoDB, Node.js, atau library tambahan, dan jalan di Ubuntu 18.04 ke atas, Debian, CentOS/Alma, Armbian, dan Alpine.

| Kebutuhan | Minimal | Untuk ±5.000 ONT |
|---|---|---|
| CPU | 1 core (x86_64, aarch64, atau armv7) | 2 core |
| RAM | 128 MB bebas | 512 MB |
| Disk | 200 MB | 2 GB (DB ±150 KB per ONT dengan parameter lengkap) |
| Port masuk | 7547 (CWMP), 7557 (NBI), 3000 (UI), 7567 (file firmware) | sama |

Ada tiga cara instalasi. Pilih salah satu:

- **A. Linux langsung (systemd).** Paling ringan dan paling direkomendasikan untuk VPS.
- **B. Docker.** Cocok kalau server sudah memakai Docker.
- **C. STB Armbian** (HG680P, B860H, dan sejenisnya). Caranya sama dengan A, ditambah persiapan khusus STB.

---

## 0. Siapkan paket rilis

Paket rilis berisi binary, `install.sh`, service systemd, contoh config, dan dokumen ini.
Ada satu paket untuk tiap arsitektur:

| `uname -m` di server | Paket |
|---|---|
| `x86_64` | `billinghub-acs-<versi>-x86_64.tar.gz` |
| `aarch64` / `arm64` (hampir semua STB Armbian) | `billinghub-acs-<versi>-aarch64.tar.gz` |
| `armv7l` | `billinghub-acs-<versi>-armv7.tar.gz` |

Membuat paket dari source (cukup sekali, di PC mana pun yang ada Docker):

```bash
git clone <repo> billinghub-acs-rust && cd billinghub-acs-rust
./deploy/build-release.sh                # hasil di dist/ + SHA256SUMS
ARCHS="aarch64" ./deploy/build-release.sh  # hanya satu arsitektur
```

---

## A. Linux langsung (Ubuntu/Debian/CentOS, systemd)

1. **Kirim paket ke server.**
   ```bash
   scp dist/billinghub-acs-*-x86_64.tar.gz root@SERVER:/root/
   ```
2. **Ekstrak lalu pasang.**
   ```bash
   ssh root@SERVER
   tar xzf billinghub-acs-*-x86_64.tar.gz
   cd billinghub-acs-*-x86_64
   sudo ./install.sh
   ```
   Saat pertama kali dijalankan, installer melakukan hal berikut:
   - membuat user sistem `bhacs` dan folder data `/var/lib/billinghub-acs`;
   - menulis `/etc/billinghub-acs/config.toml` dengan password admin acak, kredensial connection request acak (agar **summon** langsung jalan), dan `fs_url`;
   - menyimpan akun admin di **`/root/billinghub-acs-admin.txt`**;
   - mengaktifkan service `billinghub-acs`.
3. **Buka port firewall** (jika `ufw` aktif):
   ```bash
   ufw allow 7547/tcp && ufw allow 7557/tcp && ufw allow 3000/tcp && ufw allow 7567/tcp
   ```
   Di VPS cloud (AWS/Tencent/dll.), buka port yang sama di **security group**.
4. **Login.** Buka `http://SERVER:3000`, masuk sebagai `admin` dengan password dari
   `cat /root/billinghub-acs-admin.txt`. Setelah itu:
   - **Pengguna**: buat akun operator/viewer untuk tim, lalu ganti password admin (klik nama di kiri bawah).
   - **Koneksi CWMP & NBI**: isi *Host publik / domain*. Halaman ini menampilkan ACS URL untuk ONT, nilai DHCP option 43, URL NBI untuk billing, dan contoh `curl`.
5. **Arahkan ONT.** Isi ACS URL `http://DOMAIN:7547` di ONT/OLT, atau pakai DHCP option 43 (nilai hex ada di halaman Koneksi).
   ONT muncul di menu **Perangkat** setelah inform pertama.
6. **Arahkan billing.** Ganti URL GenieACS di aplikasi billing ke `http://DOMAIN:7557`.
   Endpoint, format query, dan nama `VirtualParameters` (`pppoeUsername`, `getSSID`, `WlanPassword`, `RXPower`, dll.) kompatibel dengan GenieACS.

**Upgrade.** Ekstrak paket versi baru, lalu jalankan `sudo ./install.sh` lagi. Config dan database tidak disentuh.

**Perintah berguna:**
```bash
systemctl status billinghub-acs
journalctl -u billinghub-acs -f            # log live
nano /etc/billinghub-acs/config.toml && systemctl restart billinghub-acs
apt install -y sqlite3   # sekali, untuk backup
sqlite3 /var/lib/billinghub-acs/acs.db ".backup /root/acs-backup.db"   # backup online
```

**Uninstall:**
```bash
systemctl disable --now billinghub-acs
rm /etc/systemd/system/billinghub-acs.service /usr/local/bin/billinghub-acs
# data & config (hapus hanya jika yakin): /var/lib/billinghub-acs /etc/billinghub-acs
```

> Berbeda dengan GenieACS, ACS ini tidak memakai MongoDB, sehingga masalah *needrestart / unattended-upgrades*
> yang me-restart mongod tidak berlaku. Service tetap otomatis hidup lagi (`Restart=always`).

---

## B. Docker

### B1. Docker compose (disarankan)

```bash
git clone <repo> billinghub-acs-rust && cd billinghub-acs-rust
cat > .env <<EOF
BH_ADMIN_PASSWORD=$(head -c 24 /dev/urandom | base64 | tr -dc A-Za-z0-9 | head -c 16)
BH_CR_PASSWORD=$(head -c 24 /dev/urandom | base64 | tr -dc A-Za-z0-9 | head -c 20)
BH_FS_URL=http://DOMAIN_ATAU_IP:7567
EOF
chmod 600 .env
docker compose up -d --build
grep BH_ADMIN_PASSWORD .env       # password login admin
```

Data (SQLite + firmware) disimpan di volume `bhacs-data`. Untuk upgrade, jalankan `git pull && docker compose up -d --build`.

### B2. docker run

```bash
docker build -t billinghub-acs .
docker run -d --name billinghub-acs --restart unless-stopped \
  -p 7547:7547 -p 7557:7557 -p 3000:3000 -p 7567:7567 \
  -v bhacs-data:/data \
  -e BH_ADMIN_PASSWORD='<password-admin>' \
  -e BH_CR_USERNAME=bhacs -e BH_CR_PASSWORD='<password-cr>' \
  -e BH_FS_URL=http://DOMAIN:7567 \
  billinghub-acs
```

Semua kunci di `config.example.toml` bisa diatur lewat env `BH_*`: `BH_NBI_USERNAME`, `BH_NBI_PASSWORD`,
`BH_CWMP_USERNAME`, `BH_ACS_URL`, `BH_PERIODIC_INFORM_INTERVAL`, dan seterusnya. Pengaturan koneksi juga bisa diubah dari UI.

**Backup:**
```bash
docker run --rm -v bhacs-data:/data -v $PWD:/b alpine tar czf /b/bhacs-backup.tgz -C /data .
```

---

## C. STB Armbian (HG680P, B860H, dan sejenisnya)

STB dengan Armbian cukup untuk ribuan ONT; ACS ini hanya memakai ±15–40 MB RAM.
Untuk STB, cara A (systemd) lebih ringan daripada Docker.

### C1. Persiapan STB

1. **Pasang Armbian** (Ubuntu/Debian base) ke eMMC atau SD card, lalu login SSH sebagai root.
2. **Cek arsitektur.**
   ```bash
   uname -m          # aarch64 -> paket aarch64 · armv7l -> paket armv7
   ```
3. **Set jam & zona waktu.** STB tidak punya baterai RTC, jadi jam bisa kacau setelah mati listrik; status online/offline bergantung pada jam ini.
   ```bash
   timedatectl set-timezone Asia/Jakarta
   timedatectl set-ntp true
   timedatectl          # pastikan "System clock synchronized: yes"
   ```
4. **Pasang IP statis** (contoh `192.168.88.10`) lewat `nmtui` atau `/etc/netplan/`, atau DHCP lease static di MikroTik.
5. **Kurangi tulis ke eMMC/SD** dengan membatasi ukuran log:
   ```bash
   sed -i 's/^#\?SystemMaxUse=.*/SystemMaxUse=50M/' /etc/systemd/journald.conf && systemctl restart systemd-journald
   ```

### C2. Instal

Ikuti langkah A. Bedanya hanya di nama paket:
```bash
scp dist/billinghub-acs-*-aarch64.tar.gz root@192.168.88.10:/root/
ssh root@192.168.88.10
tar xzf billinghub-acs-*-aarch64.tar.gz && cd billinghub-acs-*-aarch64
BH_PUBLIC_HOST=IP_PUBLIK_ATAU_DOMAIN ./install.sh
```
`BH_PUBLIC_HOST` dipakai untuk `fs_url`, alamat yang dipakai ONT untuk mengunduh firmware.

### C3. Buka akses dari internet lewat MikroTik

STB biasanya berada di belakang router, jadi teruskan port publik ke STB:
```
/ip firewall nat
add chain=dstnat in-interface=<WAN> protocol=tcp dst-port=7547 action=dst-nat to-addresses=192.168.88.10 to-ports=7547 comment="ACS CWMP"
add chain=dstnat in-interface=<WAN> protocol=tcp dst-port=7557 action=dst-nat to-addresses=192.168.88.10 to-ports=7557 comment="ACS NBI"
add chain=dstnat in-interface=<WAN> protocol=tcp dst-port=3000 action=dst-nat to-addresses=192.168.88.10 to-ports=3000 comment="ACS UI"
add chain=dstnat in-interface=<WAN> protocol=tcp dst-port=7567 action=dst-nat to-addresses=192.168.88.10 to-ports=7567 comment="ACS firmware"
```
Catatan:
- Kalau router berada di belakang NAT ISP (IP WAN bukan publik), gunakan `dst-address=<IP publik>` dan pastikan port diteruskan dari upstream.
- Kalau ONT dan STB berada di LAN yang sama dengan router, tambahkan **hairpin NAT** (srcnat masquerade dari subnet ONT ke STB), atau isi ACS URL ONT langsung dengan IP lokal STB.
- Port 7547 sering diblokir ISP. Jika ONT di jaringan lain tidak bisa inform, pakai port publik lain (misal 17547 → 7547) dan sesuaikan ACS URL.
- **Batasi NBI (7557) dan UI (3000)** hanya untuk IP server billing atau IP kantor dengan `src-address-list`. Alternatifnya, set NBI auth di halaman Koneksi.

### C4. Docker di STB (opsional)

Compile Rust di STB lambat, jadi build image ARM di PC dari binary rilis lalu kirim ke STB:
```bash
./deploy/build-release.sh
docker buildx build --platform linux/arm64 -f Dockerfile.dist -t billinghub-acs:arm64 --load .
docker save billinghub-acs:arm64 | ssh root@STB docker load
# di STB: docker run ... billinghub-acs:arm64   (opsi sama dengan bagian B2)
```

---

## Uji tanpa ONT asli (simulator)

Paket rilis menyertakan simulator CPE (`cpe-sim`, terpasang sebagai `billinghub-cpe-sim`):
```bash
billinghub-cpe-sim --acs http://127.0.0.1:7547/ --count 50 --interval 300 --prefix TEST --duration 600
```
Simulator membuat 50 ONT virtual (Huawei/ZTE) yang melakukan inform, menerima summon, dan bisa diubah WiFi/PPPoE/WAN-nya dari UI.
Hapus perangkat `TEST*` setelah selesai lewat aksi massal di menu Perangkat.

## Pemecahan masalah

| Gejala | Penyebab umum |
|---|---|
| ONT tidak muncul | Port 7547 tertutup (firewall/security group/ISP), ACS URL salah, atau CWMP auth di UI tidak sama dengan di ONT. Cek `journalctl -u billinghub-acs -f`. |
| Summon gagal `401` | Kredensial connection request belum terpasang ke ONT. Pastikan `cr_username`/`cr_password` terisi, lalu tunggu inform berikutnya (ACS memasangnya otomatis). |
| Summon gagal `timeout` | ACS tidak bisa menjangkau IP ONT (ONT di balik NAT). Task tetap masuk antrian dan dijalankan saat inform berikutnya. Turunkan *periodic inform* (misal 300 detik) di halaman Koneksi. |
| Task `Gagal` 9005/9007 | Nama parameter vendor berbeda. Lihat tab **Parameter** di detail perangkat untuk nama yang benar. |
| Jam/“terakhir terlihat” aneh | Jam server tidak sinkron (khususnya STB). Jalankan `timedatectl set-ntp true`. |
