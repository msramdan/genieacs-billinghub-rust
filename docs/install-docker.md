# Instalasi dengan Docker

Cocok kalau server sudah memakai Docker atau Anda ingin ACS terisolasi.
Panduan ini bisa dipakai di server **Intel/AMD maupun ARM** (termasuk STB Armbian), karena image-nya tersedia untuk ketiganya.

Total waktu ± 10 menit. ⬅ [Kembali ke daftar panduan](INSTALL.md)

---

## Langkah 1 — Masuk ke server dan pasang Docker

SSH ke server ([caranya](INSTALL.md#persiapan-cara-masuk-ke-server-ssh)), lalu cek apakah Docker sudah terpasang:

```bash
docker --version
```

- Muncul `Docker version 2x.x.x` → Docker sudah ada, lompat ke langkah 2.
- Muncul `command not found` → pasang Docker dengan perintah resmi berikut:
  ```bash
  curl -fsSL https://get.docker.com | sh
  ```
  Tunggu 1–3 menit sampai selesai, lalu cek lagi dengan `docker --version`.

Pastikan juga `docker compose` tersedia:
```bash
docker compose version
```
✅ Hasil yang benar: `Docker Compose version v2.x.x`.

---

## Langkah 2 — Siapkan folder dan file pengaturan

Salin **seluruh blok** ini sekaligus:

```bash
mkdir -p /opt/billinghub-acs && cd /opt/billinghub-acs
curl -fsSLO https://raw.githubusercontent.com/msramdan/genieacs-billinghub-rust/main/docker-compose.yml
cat > .env <<EOF
BH_ADMIN_PASSWORD=$(head -c 24 /dev/urandom | base64 | tr -dc A-Za-z0-9 | head -c 16)
BH_CR_PASSWORD=$(head -c 24 /dev/urandom | base64 | tr -dc A-Za-z0-9 | head -c 20)
BH_FS_URL=http://$(curl -fsS https://api.ipify.org || hostname -I | awk '{print $1}'):7567
EOF
chmod 600 .env
cat .env
```

✅ **Hasil yang benar:** muncul 3 baris, misalnya:
```
BH_ADMIN_PASSWORD=Xa8kP2mQ...
BH_CR_PASSWORD=Hn3...
BH_FS_URL=http://103.x.x.x:7567
```
- `BH_ADMIN_PASSWORD` adalah **password login dashboard**. Catat.
- `BH_CR_PASSWORD` dipakai ACS untuk *summon* ONT. Tidak perlu dihafal.
- `BH_FS_URL` adalah alamat unduh firmware. Kalau punya domain, ubah nanti dengan `nano .env`.

> Password admin dari `.env` **hanya dipakai saat pertama kali jalan**.
> Setelah itu, ganti password lewat dashboard, bukan lewat `.env`.

---

## Langkah 3 — Jalankan

```bash
cd /opt/billinghub-acs
docker compose up -d
```

Docker akan mengunduh image (± 10 MB) lalu menjalankannya.

✅ **Hasil yang benar:**
```
 ✔ Container billinghub-acs  Started
```

Cek kondisinya:
```bash
docker compose ps
docker compose logs --tail 20
```
Status harus **`Up`**, dan di log ada tulisan **`BillingHub ACS 0.x.x ready`**.

❌ **Kalau gagal:**

| Pesan | Solusi |
|---|---|
| `port is already allocated` | Port sudah dipakai program lain, misalnya GenieACS lama di 7547/7557/3000. Matikan program itu dulu, atau ganti port kiri di `docker-compose.yml` (contoh `"17547:7547"`). |
| `isi BH_ADMIN_PASSWORD di file .env` | File `.env` belum dibuat. Ulangi langkah 2 dari folder `/opt/billinghub-acs`. |
| `pull access denied` / `denied` | Image belum diterbitkan atau masih privat. Pakai [build sendiri](#alternatif-build-image-sendiri) di bawah. |

---

## Langkah 4 — Buka port dan dashboard

1. **Firewall:** buka port **7547, 3000, 7557, 7567 (TCP)**, sama seperti
   [langkah 5 panduan Ubuntu](install-ubuntu.md#langkah-5--buka-port-di-firewall).
   Docker biasanya sudah membuka port di iptables sendiri, tetapi **security group di panel VPS tetap harus dibuka**.
2. Buka `http://IP_SERVER:3000` di browser. Login dengan username **`admin`** dan password `BH_ADMIN_PASSWORD` dari langkah 2. Lupa? Jalankan `cat /opt/billinghub-acs/.env`.

✅ **Selesai!** 👉 Lanjutkan ke **[Setelah instalasi](setelah-install.md)**.

---

## Perintah sehari-hari

Jalankan semua perintah dari folder `/opt/billinghub-acs`:

| Keperluan | Perintah |
|---|---|
| Status | `docker compose ps` |
| Log langsung (keluar dengan Ctrl+C) | `docker compose logs -f` |
| Restart | `docker compose restart` |
| Stop / start | `docker compose stop` / `docker compose start` |
| Lupa password admin | `docker compose exec acs billinghub-acs reset-password admin` |
| Versi | `docker compose exec acs billinghub-acs -V` |

## Update ke versi terbaru

```bash
cd /opt/billinghub-acs
docker compose pull
docker compose up -d
```
Data tetap aman karena tersimpan di volume `bhacs-data`, bukan di dalam container.

## Backup data

```bash
cd /opt/billinghub-acs
docker compose stop
docker run --rm -v billinghub-acs_bhacs-data:/data -v /root:/backup alpine tar czf /backup/backup-acs-$(date +%F).tgz -C /data .
docker compose start
cp .env /root/backup-env-$(date +%F)
```
ACS mati beberapa detik selama backup. Nama volume adalah *nama folder* + `_bhacs-data`. Cek dengan `docker volume ls`.

**Mengembalikan backup:**
```bash
cd /opt/billinghub-acs
docker compose stop
docker run --rm -v billinghub-acs_bhacs-data:/data -v /root:/backup alpine sh -c "rm -rf /data/* && tar xzf /backup/backup-acs-TANGGAL.tgz -C /data && chown -R 1000:1000 /data"
docker compose start
```

## Uninstall

```bash
cd /opt/billinghub-acs
docker compose down          # hapus container; data di volume tetap ada
# docker compose down -v     # ⚠️ hapus container DAN semua data
```

---

## Alternatif: tanpa compose (docker run)

```bash
docker volume create bhacs-data
docker run -d --name billinghub-acs --restart unless-stopped \
  -p 7547:7547 -p 7557:7557 -p 3000:3000 -p 7567:7567 \
  -v bhacs-data:/data \
  -e BH_ADMIN_PASSWORD='GANTI-password-admin' \
  -e BH_CR_USERNAME=bhacs -e BH_CR_PASSWORD='GANTI-password-acak' \
  -e BH_FS_URL=http://IP_PUBLIK:7567 \
  ghcr.io/msramdan/genieacs-billinghub-rust:latest
```

## Alternatif: build image sendiri

Kalau image dari GHCR tidak bisa diunduh, build sendiri dari source.
Proses ini butuh RAM minimal 2 GB dan waktu ± 5–15 menit.

```bash
apt install -y git
git clone https://github.com/msramdan/genieacs-billinghub-rust.git /opt/bhacs-src
cd /opt/bhacs-src
docker build -t ghcr.io/msramdan/genieacs-billinghub-rust:latest .
cd /opt/billinghub-acs && docker compose up -d
```

## Semua pengaturan lewat `.env`

Selain 3 isian di atas, Anda bisa menambahkan variabel berikut ke bagian `environment:` di `docker-compose.yml`:

| Variabel | Fungsi | Default |
|---|---|---|
| `BH_ADMIN_USERNAME` | Username admin pertama | `admin` |
| `BH_NBI_USERNAME` / `BH_NBI_PASSWORD` | Mengunci NBI dengan password | kosong (terbuka) |
| `BH_CWMP_USERNAME` / `BH_CWMP_PASSWORD` | Password yang wajib diisi ONT | kosong |
| `BH_ACS_URL` | Paksa ONT pindah ke URL ACS ini (migrasi) | kosong |
| `BH_PERIODIC_INFORM_INTERVAL` | Interval lapor ONT (detik) | bawaan ONT |

Sebagian besar pengaturan ini juga bisa diubah dari dashboard di menu **Koneksi CWMP & NBI**, tanpa restart.
