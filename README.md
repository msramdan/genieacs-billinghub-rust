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
- **Dashboard**:
  - Statistik online, sebaran "terakhir terlihat" 24 jam untuk mendeteksi gangguan massal, dan daftar model.
  - Pencarian serial, PPPoE, SSID, atau IP.
  - Kolom redaman RX.
  - Panel perangkat untuk ganti WiFi dan PPPoE, edit parameter langsung, reboot, factory reset, tag, serta riwayat task/fault.
- **Simulator ONT** (`cpe-sim`) untuk load test, dan test end-to-end lewat HTTP sungguhan.

## Build

```bash
cargo build --release                 # target/release/billinghub-acs
cargo test                            # unit + end-to-end (ACS + ONT simulasi)
docker build -t billinghub-acs .      # binary statis musl, jalan di Ubuntu 18.04+
```

## Install (Ubuntu/Debian, systemd)

```bash
# ambil binary statis dari image docker
docker create --name bh billinghub-acs && docker cp bh:/usr/local/bin/billinghub-acs . && docker rm bh
sudo ./deploy/install.sh ./billinghub-acs
cat /root/billinghub-acs-admin.txt     # password admin UI (acak)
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
