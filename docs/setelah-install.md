# Setelah Instalasi

Lanjutkan dari sini setelah dashboard `http://IP_SERVER:3000` bisa dibuka, apa pun cara instalasinya.
⬅ [Kembali ke daftar panduan](INSTALL.md)

1. [Login pertama dan amankan akun](#1-login-pertama-dan-amankan-akun)
2. [Isi alamat publik ACS](#2-isi-alamat-publik-acs)
3. [Sambungkan ONT](#3-sambungkan-ont)
4. [Sambungkan aplikasi billing](#4-sambungkan-aplikasi-billing)
5. [Kenali isi dashboard](#5-kenali-isi-dashboard)
6. [Pindah dari GenieACS lama](#6-pindah-dari-genieacs-lama)
7. [Pemecahan masalah](#7-pemecahan-masalah)
8. [Pertanyaan umum](#8-pertanyaan-umum)

---

## 1. Login pertama dan amankan akun

1. Buka `http://IP_SERVER:3000` dan login dengan username `admin` serta password dari hasil instalasi.
2. **Ganti password admin.** Klik **nama Anda di pojok kiri bawah** (di HP: tombol **Menu** → nama di bawah),
   isi password lama dan password baru, lalu simpan.
3. **Buat akun untuk tim** di menu **Pengguna** → **+ Tambah**. Ada 3 peran:

   | Peran | Bisa apa | Cocok untuk |
   |---|---|---|
   | **Viewer** | Hanya melihat | CS / NOC |
   | **Operator** | Ganti WiFi, PPPoE, WAN, reboot, summon, tag | Teknisi |
   | **Admin** | Semua, termasuk pengguna, pengaturan, factory reset, hapus perangkat | Pemilik / kepala teknisi |

   Semua tindakan tercatat di menu **Log aktivitas**: siapa, kapan, dan apa yang diubah.

---

## 2. Isi alamat publik ACS

Buka menu **Koneksi CWMP & NBI**, lalu gulir ke bagian pengaturan di bawah.

| Isian | Isi dengan | Contoh |
|---|---|---|
| **Host publik / domain** | Domain atau IP publik yang dipakai ONT untuk mengakses ACS | `acs.ispanda.id` atau `103.10.20.30` |
| **Periodic inform (detik)** | Seberapa sering ONT melapor. Disarankan `300` (5 menit). | `300` |

Klik **Simpan pengaturan**. Halaman ini langsung menampilkan:
- **ACS URL** yang harus diisi di ONT, siap disalin;
- **DHCP option 43** untuk OLT/MikroTik;
- **URL NBI** untuk billing, beserta contoh perintah.

> **Pakai domain?** Arahkan domain (A record) ke IP server di panel DNS Anda, misalnya Cloudflare dengan mode **DNS only / awan abu-abu**, bukan proxy.
> Dengan domain, server bisa pindah tanpa mengubah setting di ribuan ONT.

---

## 3. Sambungkan ONT

### Cara A — Satu per satu lewat web ONT (untuk mencoba)

1. Login ke web ONT (biasanya `192.168.1.1`) dengan akun admin/superadmin.
2. Cari menu **TR-069** atau **ACS**. Lokasinya biasanya di *Administration*, *Management*, *Network → Remote Management*, atau *Maintenance*.
3. Isi kolom berikut:

   | Kolom di ONT | Isi |
   |---|---|
   | Enable / TR-069 | ✅ Aktif |
   | **ACS URL** | `http://acs.ispanda.id:7547` (salin dari halaman Koneksi) |
   | ACS Username / Password | **Kosongkan**, kecuali Anda mengisi *CWMP auth* di halaman Koneksi |
   | Periodic Inform | ✅ Aktif, interval `300` |
   | Connection Request Username / Password | Biarkan. ACS akan mengisinya otomatis. |

4. Simpan, lalu reboot ONT.
5. Dalam 1–5 menit ONT muncul di menu **Perangkat** dengan titik hijau (Online).

> **Penting:** pastikan WAN TR-069 di ONT (biasanya VLAN manajemen dari OLT) **bisa menjangkau** IP/domain ACS.
> Kalau ONT memakai WAN khusus TR-069, uji dulu dari jaringan tersebut.

### Cara B — Massal lewat OLT atau DHCP (untuk ratusan ONT)

- **Lewat OLT:** banyak OLT (ZTE, Huawei, HSGQ, VSOL, dll.) punya profil **TR-069 / ACS** yang bisa dipasang ke banyak ONT sekaligus. Isi URL dengan ACS URL di atas.
- **Lewat DHCP option 43 di MikroTik:** halaman **Koneksi** sudah menampilkan nilai hex dan perintah MikroTik yang siap tempel, misalnya:
  ```
  /ip dhcp-server option add name=acs code=43 value=0x01...
  /ip dhcp-server network set [find address=10.10.0.0/16] dhcp-option=acs
  ```
  Ganti `10.10.0.0/16` dengan network DHCP untuk VLAN manajemen ONT. ONT menerapkan setting ini saat **reboot** atau perpanjangan DHCP.

### Cek ONT sudah masuk

Buka menu **Perangkat**, lalu klik salah satu ONT. Anda bisa:
- **Summon:** meminta ONT melapor saat itu juga;
- mengganti **WiFi** (SSID dan password) dan **PPPoE**;
- melihat **redaman (RX power)**, **uptime**, dan **klien WiFi/LAN**;
- di tab **WAN**: tambah, ubah, atau hapus koneksi WAN (PPPoE/IPoE/Bridge + VLAN);
- di tab **Parameter**: melihat dan mengubah semua parameter TR-069;
- **Reboot**, **Factory reset**, dan **kirim firmware**.

---

## 4. Sambungkan aplikasi billing

Aplikasi billing yang mendukung **GenieACS** bisa langsung dipakai.

1. Di aplikasi billing, buka pengaturan **GenieACS / ACS / TR-069**.
2. Ganti **URL GenieACS** menjadi:
   ```
   http://IP_ATAU_DOMAIN_ACS:7557
   ```
3. Username/password GenieACS: kosongkan, kecuali Anda mengisi **NBI auth** di halaman Koneksi.
   Kalau diisi, pakai username/password yang sama di billing.
4. Uji dari billing, misalnya cek status atau ganti SSID satu pelanggan.

Nama **VirtualParameters** sudah sama dengan GenieACS BillingHub, sehingga billing tidak perlu diubah:
`pppoeUsername`, `pppoeUsername2`, `pppoePassword`, `pppoeIP`, `pppoeMac`, `IPTR069`, `getSSID`, `SSID`, `WlanPassword`, `activedevices`, `MacAddress`, `displayMac`, `PonMac`, `RXPower`, `gettemp`, `getponmode`, `getdeviceuptime`, `getpppuptime`, `getSerialNumber`, `superAdmin`, `superPassword`, `userAdmin`, `userPassword`.
Daftar ini bisa dilihat dan diubah di menu **Preset & parameter virtual**.

> 🔒 **Keamanan NBI:** siapa pun yang bisa mengakses port 7557 dapat mengontrol ONT.
> Batasi port 7557 hanya untuk IP server billing (firewall / MikroTik `src-address`), **atau** isi **NBI auth** di halaman Koneksi.

---

## 5. Kenali isi dashboard

| Menu | Isi |
|---|---|
| **Ringkasan** | Jumlah ONT online/offline, grafik "terakhir terlihat" 24 jam (lonjakan = gangguan massal), sebaran redaman optik dan daftar ONT kritis, model dan firmware, task dan fault |
| **Perangkat** | Daftar ONT. Cari serial, PPPoE, SSID, IP, atau tag. Centang beberapa ONT untuk **aksi massal** (summon, reboot, tag, hapus). |
| **Antrian task** | Perintah yang menunggu ONT, misalnya ONT sedang offline. Akan otomatis dijalankan saat ONT online. |
| **Fault** | Perintah yang ditolak ONT beserta penyebabnya |
| **Koneksi CWMP & NBI** | ACS URL, option 43, URL NBI, pengaturan password |
| **Preset & parameter virtual** | Aturan otomatis saat ONT melapor (misalnya set interval inform) dan nama parameter untuk billing |
| **File & firmware** | Unggah firmware lalu kirim ke ONT |
| **Pengguna** / **Log aktivitas** | Akun tim dan riwayat tindakan |

**Arti warna redaman (RX):**

| Warna | Nilai | Arti |
|---|---|---|
| 🟢 Hijau | ≥ −24 dBm | Baik |
| 🟠 Oranye | −24 s/d −27 dBm | Waspada. Cek konektor dan kabel. |
| 🔴 Merah | < −27 dBm | Kritis. Pelanggan rawan putus-putus. |

Dashboard bisa dibuka dari HP, dan ada mode **terang/gelap** (tombol ☀/☾ di kanan atas).

---

## 6. Pindah dari GenieACS lama

1. Pasang BillingHub ACS di server baru, atau di server yang sama dengan port berbeda.
2. Arahkan ONT ke ACS baru dengan salah satu cara berikut:
   - **Lewat GenieACS lama:** jalankan task *setParameterValues* `InternetGatewayDevice.ManagementServer.URL`
     (atau `Device.ManagementServer.URL`) = `http://ACS_BARU:7547`.
   - **Lewat BillingHub ACS:** isi **ACS URL dipaksa ke ONT** di halaman Koneksi. Setiap ONT yang melapor ke ACS ini akan dikunci ke URL tersebut.
   - Ubah lewat OLT atau DHCP option 43 (lihat bagian 3).
3. Ganti URL GenieACS di billing ke port 7557 ACS baru.
4. ONT muncul otomatis saat melapor. **Tag dari GenieACS lama tidak ikut pindah.** Pasang ulang tag lewat aksi massal di menu Perangkat.

---

## 7. Pemecahan masalah

| Gejala | Kemungkinan penyebab dan solusi |
|---|---|
| **Dashboard tidak bisa dibuka** | Cek service (`systemctl status billinghub-acs` atau `docker compose ps`). Cek port 3000 di firewall dan security group VPS. |
| **ONT tidak muncul** | 1) Port 7547 tertutup (firewall, security group, atau diblokir ISP; coba port lain). 2) ACS URL di ONT salah ketik (harus `http://`, bukan `https://`, dan ada `:7547`). 3) WAN TR-069 ONT tidak bisa mengakses server. 4) ACS Username/Password di ONT terisi padahal *CWMP auth* kosong, atau sebaliknya. Lihat log: `journalctl -u billinghub-acs -f`. |
| **Summon gagal, `timeout`** | ACS tidak bisa menghubungi ONT, biasanya karena ONT di balik NAT. **Ini normal.** Perintah tetap masuk antrian dan dijalankan saat ONT melapor berikutnya. Percepat dengan *Periodic inform* `300`, atau supaya Summon langsung jalan, pakai menu 👉 [VPN L2TP](l2tp-summon.md) di dashboard. |
| **Summon gagal, `401`** | Password connection request belum terpasang di ONT. Tunggu satu kali inform, karena ACS memasangnya otomatis. |
| **Task gagal, kode `9005` / `9007`** | Nama parameter tidak ada atau nilai tidak valid untuk ONT tersebut. Cek nama yang benar di tab **Parameter** perangkat. |
| **Semua ONT tiba-tiba offline** | Cek jam server (`date`), terutama di STB. Cek juga koneksi internet server. |
| **Lupa password admin** | Ubuntu/STB: `sudo -u bhacs billinghub-acs -c /etc/billinghub-acs/config.toml reset-password admin`. Docker: `docker compose exec acs billinghub-acs reset-password admin`. Password baru langsung tampil. |
| **Billing error saat ambil data** | Cek URL NBI (port **7557**, bukan 3000). Kalau NBI auth diisi, billing juga harus memakai username/password yang sama. |

Cek cepat dari server:
```bash
curl -s http://127.0.0.1:7557/health
```
Hasil normal: `{"devices":123,"online15m":120,...,"status":"ok"}`.

---

## 8. Pertanyaan umum

**Perlu MongoDB?** Tidak. Data tersimpan di satu file SQLite.

**Berapa ONT yang sanggup ditangani?** Di VPS 1 core / 1 GB, ribuan ONT dengan inform 5 menit masih ringan.
Lihat hasil uji di [BENCHMARK.md](BENCHMARK.md).

**Bisa jalan berdampingan dengan GenieACS di server yang sama?** Bisa, asal port-nya berbeda.
Ubah `cwmp_listen`, `nbi_listen`, dan `ui_listen` di `/etc/billinghub-acs/config.toml`, lalu restart.

**Aman dipasang di STB?** Aman. Perhatikan jam (NTP), adaptor daya, dan backup rutin.

**Bagaimana mencoba tanpa ONT asli?** Gunakan simulator bawaan:
```bash
billinghub-cpe-sim --acs http://127.0.0.1:7547/ --count 20 --interval 300 --prefix TEST --duration 600
```
Simulator ini membuat 20 ONT virtual selama 10 menit. Setelah selesai, hapus perangkat `TEST...` lewat aksi massal di menu Perangkat.
