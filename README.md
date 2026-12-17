# BillingHub ACS (Rust)

TR-069 / CWMP Auto Configuration Server untuk ISP: satu binary Rust dengan database SQLite.
Tidak butuh MongoDB atau Node.js. NBI-nya kompatibel dengan GenieACS, jadi aplikasi billing yang
sudah memakai GenieACS bisa langsung diarahkan ke sini.

## 🚀 Instalasi

**1. Pilih panduan sesuai tempat pasang.** Setiap panduan berisi langkah demi langkah dan ramah pemula:

| Tempat pasang | Panduan |
|---|---|
| 🐧 VPS / server **Ubuntu / Debian** | [docs/install-ubuntu.md](docs/install-ubuntu.md) |
| 📦 **STB Armbian** (HG680P, B860H, dll.) | [docs/install-stb.md](docs/install-stb.md) |
| 🐳 **Docker** | [docs/install-docker.md](docs/install-docker.md) |

**2. Setelah terpasang**, ikuti [docs/setelah-install.md](docs/setelah-install.md): login, menyambungkan ONT dan billing, MikroTik, dan troubleshooting.

**3. ACS di VPS dan Summon sering `timeout`?** Pakai menu **VPN L2TP** di dashboard: tambah router, salin script ke MikroTik (RouterOS v6 & v7). Panduan: [docs/l2tp-summon.md](docs/l2tp-summon.md).

> 💡 **Sudah biasa pakai Linux?** Untuk Ubuntu/Debian/Armbian, intinya cuma satu perintah ini
> (sama dengan langkah 3 di panduan Ubuntu & STB):
> ```bash
> curl -fsSL https://raw.githubusercontent.com/msramdan/genieacs-billinghub-rust/main/deploy/get.sh | sudo sh
> ```

### Port yang dipakai

| Listener | Port default | Fungsi |
|---|---|---|
| CWMP | 7547 | Sesi ONT/CPE (Inform, RPC) — isi ACS URL di ONT: `http://<domain>:7547` |
| NBI  | 7557 | REST API kompatibel GenieACS untuk billing |
| UI   | 3000 | Dashboard admin |
| FS   | 7567 | File firmware untuk RPC Download |
| L2TP | 1701/udp | Opsional — tunnel dari MikroTik agar **Summon** ke modem di balik NAT langsung jalan ([panduan](docs/l2tp-summon.md)) |

## ⚡ Benchmark vs GenieACS 1.2.16

Diuji di 2 core yang sama dengan 2.000 ONT simulasi ([detail & cara ulang](docs/BENCHMARK.md)):

| | ACS Rust | GenieACS + MongoDB | |
|---|---|---|---|
| RAM idle | 7,6 MB | 562 MB | **±74× lebih kecil** |
| Onboarding 2.000 ONT | 6 dtk | 62 dtk | **±10× lebih cepat** |
| Summon (connection request) NBI | 419 req/dtk | 18,5 req/dtk | **±23× lebih cepat** |
| CPU saat 200 inform/dtk | 10% | 75% | **±7× lebih hemat** |
| Kapasitas inform maks | 687/dtk | 229/dtk | **±3× lebih banyak** |
| Ukuran instalasi (Docker) | 42 MB | 1,1 GB | **±26× lebih kecil** |

Kalah di: list banyak perangkat via NBI (GenieACS ±2,5× lebih cepat) dan ukuran database (MongoDB terkompresi).

## Fitur

- **CWMP**: Inform (event BOOTSTRAP/BOOT/PERIODIC/CONNECTION REQUEST), GetParameterValues, GetParameterNames,
  SetParameterValues, AddObject, DeleteObject, Reboot, FactoryReset, Download, TransferComplete, GetRPCMethods,
  SOAP Fault (termasuk detail SetParameterValuesFault). Mendukung data model IGD (TR-098) maupun TR-181 (`Device.`).
- **Discovery otomatis**: saat pertama kali kontak atau BOOTSTRAP, seluruh parameter dibaca (GPN + GPV bertahap).
  Subtree ringkasan (DeviceInfo, ManagementServer, WAN, WLAN, Hosts) di-refresh tiap jam; nilai yang cepat berubah
  (redaman, suhu, uptime, IP PPPoE, jumlah klien WiFi, host LAN) tiap ±3 menit (`live_refresh_secs`), dan host / klien
  WiFi baru atau yang hilang dicari tiap 15 menit (`hosts_refresh_secs`), seperti provision `default` GenieACS BillingHub.
- **Provisioning** (setara provision `inform` GenieACS BillingHub): `ManagementServer.Username/Password` (kredensial
  CWMP), kredensial Connection Request, PeriodicInformInterval, dan paksa `ManagementServer.URL` (migrasi domain)
  dikirim saat bootstrap, saat nilainya diganti, dan dicek ulang tiap hari. Nilai yang ditolak ONT dikirim satu per satu
  sehingga yang lain tetap terpasang. MikroTik tidak diberi kredensial Connection Request.
- **Connection Request (summon)** dengan HTTP Digest (qop=auth) dan Basic.
- **NBI kompatibel GenieACS**:
  - `GET /devices?query=&projection=&sort=&skip=&limit=`, dengan header `total`
  - `POST /devices/{id}/tasks?connection_request&timeout=`: 200 bila selesai, 202 bila masih antri
  - `DELETE /devices/{id}`, tag (`POST/DELETE /devices/{id}/tags/{tag}`)
  - `GET/DELETE /tasks`, `POST /tasks/{id}/retry`, `GET/DELETE /faults`
  - `GET/PUT/DELETE /files`
  - Query ala Mongo: `$eq $ne $gt $gte $lt $lte $in $nin $regex $options $exists $not $and $or $nor`,
    berlaku untuk parameter, `VirtualParameters.*`, `_tags` (per elemen), `_ip`, `_lastInform`, `_deviceId.*`;
    `sort` beberapa kunci sesuai urutan (mis. `{"_lastInform":-1,"_id":1}`), id fault `<device>:task_<id>`.
- **Virtual parameter & preset** (deklaratif, tanpa JavaScript): nama, urutan path, dan hasil VP sama dengan script
  GenieACS BillingHub (`pppoeUsername`, `pppoeUsername2`, `pppoePassword`, `pppoeIP`, `pppoeMac`, `IPTR069`, `getSSID`, `SSID`, `WlanPassword`, `activedevices`, `MacAddress`, `displayMac`, `PonMac`, `RXPower`, `gettemp`, `getponmode`, `getdeviceuptime`, `getpppuptime`, `getSerialNumber`, `superAdmin`, `superPassword`, `userAdmin`, `userPassword`),
  termasuk lewati WAN bridge, slot WiFi utama, konversi redaman/suhu/serial, dan nilai default (`N/A`, `Ethernet`).
  Bisa dipakai di query/projection/setParameterValues NBI. Preset format GenieACS (`value`) bisa di-PUT langsung;
  `PUT /virtual_parameters/<nama>` berisi script JavaScript (perintah `genieacs:setup-search` billing) diterima tanpa
  menimpa definisi bawaan.
- **Tambah WAN satu task**: `addObject` + `then` (WANConnectionDevice → WANPPPConnection/WANIPConnection → nilai).
- **Multi-pengguna**: peran admin / operator / viewer, password argon2, log aktivitas (audit), pengaturan koneksi bisa diubah dari UI tanpa restart.
- **Dashboard** (desktop & mobile, mode terang/gelap):
  - Ringkasan: status jaringan, "terakhir terlihat" 24 jam, sebaran redaman optik per 1 dB + daftar ONT kritis, model, versi firmware, perangkat baru, task 24 jam, fault terbanyak.
  - Perangkat: cari (serial/PPPoE/SSID/IP/tag), filter status & tag, aksi massal (summon, sinkron, reboot, tag, hapus).
  - Detail ONT: summon, WiFi, PPPoE, kelola WAN (tambah/ubah/hapus), host LAN, pohon parameter (refresh/tambah/hapus instance), kirim firmware, riwayat.
  - Koneksi CWMP & NBI: ACS URL siap salin, DHCP option 43, contoh NBI, pengaturan auth.
- **Simulator ONT** (`cpe-sim`) untuk load test, dan test end-to-end lewat HTTP sungguhan.

## Build

```bash
cargo build --release                 # target/release/billinghub-acs
cargo test                            # unit + end-to-end (ACS + ONT simulasi)
docker build -t billinghub-acs .      # binary statis musl, jalan di Ubuntu 18.04+
```

## Paket rilis

```bash
./deploy/build-release.sh              # dist/billinghub-acs-{x86_64,aarch64,armv7}.tar.gz + SHA256SUMS
git tag v0.1.0 && git push origin v0.1.0   # GitHub Actions: test, rilis paket, image ghcr.io (amd64/arm64/armv7)
```

Config ada di `/etc/billinghub-acs/config.toml` (lihat `config.example.toml`); setiap kunci juga bisa
di-override env `BH_*`. Data tersimpan di `/var/lib/billinghub-acs/acs.db`. Backup cukup salin file itu, atau pakai
`sqlite3 acs.db ".backup bak.db"` saat service berjalan.

## Contoh NBI

```bash
# cari berdasarkan serial
curl -s 'http://acs:7557/devices/?query={"_deviceId._SerialNumber":"48575443ABCD1234"}&projection=_id,_lastInform'

# ganti SSID dan summon langsung
curl -s -X POST 'http://acs:7557/devices/00259E-EG8145V5-48575443ABCD1234/tasks?connection_request&timeout=3000' \
  -d '{"name":"setParameterValues","parameterValues":[["InternetGatewayDevice.LANDevice.1.WLANConfiguration.1.SSID","PELANGGAN-01","xsd:string"]]}'

# reboot
curl -s -X POST 'http://acs:7557/devices/<id>/tasks?connection_request' -d '{"name":"reboot"}'
```

## Load test

```bash
billinghub-acs &                                            # ACS lokal
cpe-sim --acs http://127.0.0.1:7547/ --count 500 --interval 60 --duration 120
```

## Arsitektur

```
ONT ──CWMP/HTTP──► cwmp.rs (sesi, antrian RPC) ──► db.rs (SQLite WAL)
                     ▲                               ▲
billing ──NBI──► nbi.rs / tasks.rs ──summon──► cr.rs (Digest)
admin  ──UI───► ui.rs + web/index.html
```

## ☕ Traktir kopi

Repo ini gratis dan open source. Kalau ACS ini bikin kerjaan NOC kamu lebih santai,
ONT nggak perlu didatengin satu-satu, atau server jadi lebih adem, boleh banget traktir kopi biar kami makin
semangat ngoprek fitur baru. Seikhlasnya aja, nggak traktir juga tetap boleh pakai sepuasnya 😄

<p align="center">
  <img src="docs/assets/qris-billinghub.webp" alt="QRIS BillingHub.id" width="300">
</p>

<p align="center"><sub>QRIS a.n. <b>BILLINGHUB.ID, DIGITAL &amp; KREATIF</b> · bisa scan dari GoPay, m-banking, atau e-wallet apa aja yang support QRIS</sub></p>

Nemu bug atau punya ide fitur? Langsung buka [issue](https://github.com/msramdan/genieacs-billinghub-rust/issues) aja, santai.

Lisensi: MIT.
