# BillingHub ACS (Rust)

TR-069 / CWMP Auto Configuration Server untuk ISP: satu binary Rust dengan database SQLite.
Tidak butuh MongoDB atau Node.js. NBI-nya kompatibel dengan GenieACS, jadi aplikasi billing yang
sudah memakai GenieACS bisa langsung diarahkan ke sini.

| Listener | Port default | Fungsi |
|---|---|---|
| CWMP | 7547 | Sesi ONT/CPE (Inform, RPC) — isi ACS URL di ONT: `http://<domain>:7547` |
| NBI  | 7557 | REST API kompatibel GenieACS untuk billing |
| UI   | 3000 | Dashboard admin |
| FS   | 7567 | File firmware untuk RPC Download |

## Fitur

- **CWMP**: Inform (event BOOTSTRAP/BOOT/PERIODIC/CONNECTION REQUEST), GetParameterValues, GetParameterNames,
  SetParameterValues, AddObject, DeleteObject, Reboot, FactoryReset, Download, TransferComplete, GetRPCMethods,
  SOAP Fault (termasuk detail SetParameterValuesFault). Mendukung data model IGD (TR-098) maupun TR-181 (`Device.`).
- **Discovery otomatis**: saat pertama kali kontak atau BOOTSTRAP, seluruh parameter dibaca (GPN + GPV bertahap).
  Subtree ringkasan (DeviceInfo, ManagementServer, WAN, WLAN, Hosts) di-refresh berkala.
- **Provisioning**: kredensial Connection Request, PeriodicInformInterval, dan paksa `ManagementServer.URL`
  (untuk migrasi domain) dikirim otomatis saat bootstrap atau saat nilainya diganti di config.
- **Connection Request (summon)** dengan HTTP Digest (qop=auth) dan Basic.
- **NBI kompatibel GenieACS**:
  - `GET /devices?query=&projection=&sort=&skip=&limit=`, dengan header `total`
  - `POST /devices/{id}/tasks?connection_request&timeout=`: 200 bila selesai, 202 bila masih antri
  - `DELETE /devices/{id}`, tag (`POST/DELETE /devices/{id}/tags/{tag}`)
  - `GET/DELETE /tasks`, `POST /tasks/{id}/retry`, `GET/DELETE /faults`
  - `GET/PUT/DELETE /files`
  - Query ala Mongo: `$eq $ne $gt $gte $lt $lte $in $nin $regex $options $exists $not $and $or $nor`,
    berlaku untuk parameter, `_tags`, `_lastInform`, `_deviceId.*`.
- **Virtual parameter & preset** (deklaratif, tanpa JavaScript): nama VP sama dengan GenieACS BillingHub
  (`pppoeUsername`, `pppoePassword`, `getSSID`, `WlanPassword`, `activedevices`, `IPTR069`, `RXPower`, `superAdmin`, …),
  bisa dipakai di query/projection/setParameterValues NBI. Preset format GenieACS (`value`) bisa di-PUT langsung.
- **Tambah WAN satu task**: `addObject` + `then` (WANConnectionDevice → WANPPPConnection/WANIPConnection → nilai).
- **Multi-pengguna**: peran admin / operator / viewer, password argon2, log aktivitas (audit), pengaturan koneksi bisa diubah dari UI tanpa restart.
- **Dashboard** (desktop & mobile, mode terang/gelap):
  - Ringkasan: status jaringan, "terakhir terlihat" 24 jam, sebaran redaman optik per 1 dB + daftar ONT kritis, model, versi firmware, perangkat baru, task 24 jam, fault terbanyak.
  - Perangkat: cari (serial/PPPoE/SSID/IP/tag), filter status & tag, aksi massal (summon, sinkron, reboot, tag, hapus).
  - Detail ONT: summon, WiFi, PPPoE, kelola WAN (tambah/ubah/hapus), host LAN, pohon parameter (refresh/tambah/hapus instance), kirim firmware, riwayat.
  - Koneksi CWMP & NBI: ACS URL siap salin, DHCP option 43, contoh NBI, pengaturan auth.
- **Simulator ONT** (`cpe-sim`) untuk load test, dan test end-to-end lewat HTTP sungguhan.

**Panduan instalasi lengkap (Linux langsung, Docker, STB Armbian): [docs/INSTALL.md](docs/INSTALL.md).**

## Build

```bash
cargo build --release                 # target/release/billinghub-acs
cargo test                            # unit + end-to-end (ACS + ONT simulasi)
docker build -t billinghub-acs .      # binary statis musl, jalan di Ubuntu 18.04+
```

## Install singkat

```bash
./deploy/build-release.sh              # dist/billinghub-acs-<ver>-{x86_64,aarch64,armv7}.tar.gz
# di server/STB:
tar xzf billinghub-acs-*-x86_64.tar.gz && cd billinghub-acs-*-x86_64 && sudo ./install.sh
cat /root/billinghub-acs-admin.txt     # akun admin awal (acak)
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

Lisensi: MIT.
