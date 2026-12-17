# Panduan Instalasi BillingHub ACS

Panduan ini ditulis untuk pemula. Tidak perlu paham pemrograman: cukup **salin perintah, tempel, lalu tekan Enter**.
Setiap langkah juga menjelaskan hasil yang benar dan apa yang harus dilakukan kalau gagal.

## Pilih cara instalasi

| Kondisi Anda | Pilih panduan | Waktu |
|---|---|---|
| Punya **VPS / server Ubuntu atau Debian** (paling umum) | 👉 [Ubuntu / Debian](install-ubuntu.md) | ± 5 menit |
| Server sudah memakai **Docker**, atau ingin terisolasi | 👉 [Docker](install-docker.md) | ± 10 menit |
| Memakai **STB bekas** (HG680P, B860H, dll.) dengan Armbian | 👉 [STB Armbian](install-stb.md) | ± 30 menit (termasuk pasang Armbian) |

Setelah instalasi selesai, lanjutkan ke 👉 **[Setelah instalasi](setelah-install.md)**:
login pertama, menyambungkan ONT, menyambungkan billing, MikroTik, backup, dan pemecahan masalah.

---

## Kenalan dulu: apa yang dipasang?

BillingHub ACS adalah server **TR-069 (CWMP)** untuk mengelola ONT/modem pelanggan dari jarak jauh,
misalnya ganti WiFi, ganti PPPoE, reboot, cek redaman, dan tambah WAN.
Aplikasi billing yang sudah terhubung ke **GenieACS** bisa langsung diarahkan ke sini tanpa diubah.

ACS ini memakai **4 port**:

| Port | Nama | Dipakai oleh | Wajib dibuka ke internet? |
|---|---|---|---|
| **7547** | CWMP | ONT pelanggan, untuk lapor dan menerima perintah | ✅ Ya |
| **3000** | UI | Anda, untuk membuka dashboard di browser | ✅ Ya, atau batasi ke IP kantor |
| **7557** | NBI | Aplikasi billing | ⚠️ Hanya untuk IP server billing |
| **7567** | File | ONT mengunduh firmware | Hanya jika memakai fitur upgrade firmware |
| **1701/udp** | L2TP | VPN dari MikroTik untuk Summon (menu VPN L2TP, [panduan](l2tp-summon.md)) | Hanya jika ACS di VPS dan memakai VPN L2TP |

Kebutuhan minimal:

| | Minimal | Untuk ± 5.000 ONT |
|---|---|---|
| CPU | 1 core (Intel/AMD, atau ARM 64/32-bit) | 2 core |
| RAM | 512 MB (ACS sendiri hanya memakai ± 30 MB) | 1 GB |
| Disk kosong | 1 GB | 5 GB |
| Sistem | Ubuntu 18.04+, Debian 10+, Armbian | sama |

Tidak perlu MongoDB, Node.js, atau database lain. Semua data tersimpan dalam satu file.

---

## Persiapan: cara masuk ke server (SSH)

Semua panduan dimulai dari **terminal SSH** yang tersambung ke server.

**Dari Windows 10/11:**
1. Tekan tombol **Windows**, ketik `PowerShell`, lalu tekan Enter.
2. Ketik perintah berikut. Ganti `IP_SERVER` dengan IP VPS/STB Anda.
   ```powershell
   ssh root@IP_SERVER
   ```
3. Kalau muncul pertanyaan `Are you sure you want to continue connecting (yes/no)?`, ketik `yes` lalu Enter.
4. Masukkan password server. **Saat mengetik password, tulisannya memang tidak muncul.** Ketik saja, lalu tekan Enter.
5. Berhasil masuk kalau muncul tulisan seperti `root@namaserver:~#`.

> Kalau login VPS Anda bukan `root` (misalnya `ubuntu`), ganti menjadi `ssh ubuntu@IP_SERVER`,
> lalu setelah masuk ketik `sudo -i` agar menjadi root.

**Tips menempel perintah:** di PowerShell, klik kanan = paste. Di PuTTY juga klik kanan.
Tempel **satu blok perintah** setiap kali, lalu tunggu sampai selesai sebelum menempel blok berikutnya.

---

## Untuk developer

```bash
git clone https://github.com/msramdan/genieacs-billinghub-rust.git && cd genieacs-billinghub-rust
cargo test                                # unit + end-to-end
./deploy/build-release.sh                 # paket statis x86_64/aarch64/armv7 di dist/
git tag v0.1.1 && git push origin v0.1.1  # GitHub Actions: test, rilis paket, image Docker ghcr.io
```
