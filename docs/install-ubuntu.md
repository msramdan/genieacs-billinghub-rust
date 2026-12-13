# Instalasi di Ubuntu / Debian (VPS)

Cocok untuk VPS (Biznet, IDCloudHost, Tencent, AWS, DigitalOcean, dll.) maupun server fisik
dengan **Ubuntu 18.04 / 20.04 / 22.04 / 24.04** atau **Debian 10 ke atas**.

Total waktu ± 5 menit. ⬅ [Kembali ke daftar panduan](INSTALL.md)

---

## Langkah 1 — Masuk ke server

Buka PowerShell di Windows lalu SSH ke server
([caranya di sini](INSTALL.md#persiapan-cara-masuk-ke-server-ssh)):

```bash
ssh root@IP_SERVER
```

Pastikan tulisan di layar sudah berubah menjadi seperti `root@namaserver:~#`.

---

## Langkah 2 — Pastikan jam server benar

Status online/offline ONT dihitung dari jam server, jadi jamnya harus tepat:

```bash
timedatectl set-timezone Asia/Jakarta
timedatectl set-ntp true
date
```

✅ **Hasil yang benar:** tanggal dan jam yang tampil sama dengan jam di HP Anda (WIB).

---

## Langkah 3 — Pasang BillingHub ACS (satu perintah)

Salin perintah ini **satu baris penuh**, tempel, lalu tekan Enter:

```bash
curl -fsSL https://raw.githubusercontent.com/msramdan/genieacs-billinghub-rust/main/deploy/get.sh | sudo sh
```

Perintah ini otomatis:
1. mendeteksi jenis server (Intel/AMD atau ARM);
2. mengunduh paket yang sesuai;
3. membuat service yang **otomatis hidup lagi** setelah server restart;
4. membuat **password admin acak**.

✅ **Hasil yang benar:** di bagian akhir muncul tulisan seperti:
```
akun admin awal disimpan di /root/billinghub-acs-admin.txt
● billinghub-acs.service - BillingHub ACS (TR-069, Rust)
     Active: active (running)
UI   : http://10.0.0.5:3000   (login: lihat /root/billinghub-acs-admin.txt)
CWMP : http://10.0.0.5:7547   (ACS URL di ONT)
NBI  : http://10.0.0.5:7557   (URL GenieACS untuk billing)
```
Yang penting adalah tulisan **`active (running)`**.

❌ **Kalau gagal:**

| Pesan error | Solusi |
|---|---|
| `curl: command not found` | Jalankan `apt update && apt install -y curl`, lalu ulangi langkah 3. |
| `curl: (22) ... 404` | Paket rilis belum diterbitkan. Pakai [cara manual](#cara-manual-tanpa-internet-dari-server) di bawah. |
| `jalankan sebagai root` | Ketik `sudo -i` dulu, lalu ulangi langkah 3. |
| `Arsitektur ... belum didukung` | Server 32-bit lama (i386) tidak didukung. |

---

## Langkah 4 — Lihat password admin

```bash
cat /root/billinghub-acs-admin.txt
```

Akan muncul:
```
username: admin
password: Xa8kP2...  (acak)
```
**Catat password ini.** Anda bisa menggantinya nanti dari dashboard.

---

## Langkah 5 — Buka port di firewall

### 5a. Firewall di dalam server (ufw)

Cek dulu apakah firewall aktif:
```bash
ufw status
```
- Kalau hasilnya **`Status: inactive`**, langsung lompat ke 5b.
- Kalau hasilnya **`Status: active`**, jalankan:
  ```bash
  ufw allow 22/tcp
  ufw allow 7547/tcp
  ufw allow 3000/tcp
  ufw allow 7557/tcp
  ufw allow 7567/tcp
  ```

> ⚠️ Jangan pernah menjalankan `ufw enable` tanpa `ufw allow 22/tcp` lebih dulu.
> Kalau lupa, SSH Anda akan terkunci.

### 5b. Firewall di panel VPS (security group)

Banyak penyedia VPS punya firewall tambahan di **panel web**, misalnya AWS (*Security Group*), Tencent/Alibaba (*Firewall / Security Group*), atau Biznet/IDCloudHost (*Firewall*).
Buka panel tersebut dan tambahkan aturan **Inbound / Masuk** untuk **TCP** port: `7547`, `3000`, `7557`, `7567`.

---

## Langkah 6 — Buka dashboard

Di browser laptop/HP, buka:

```
http://IP_SERVER:3000
```

Login dengan username **`admin`** dan password dari langkah 4.

✅ **Selesai!** Anda akan melihat halaman **Ringkasan**. Isinya masih kosong karena belum ada ONT yang tersambung.

👉 Lanjutkan ke **[Setelah instalasi](setelah-install.md)** untuk menyambungkan ONT dan billing.

---

## Perintah sehari-hari

| Keperluan | Perintah |
|---|---|
| Cek status | `systemctl status billinghub-acs` |
| Lihat log langsung (keluar dengan Ctrl+C) | `journalctl -u billinghub-acs -f` |
| Restart | `systemctl restart billinghub-acs` |
| Stop / start | `systemctl stop billinghub-acs` / `systemctl start billinghub-acs` |
| Lupa password admin | `sudo -u bhacs billinghub-acs -c /etc/billinghub-acs/config.toml reset-password admin` |
| Lihat versi | `billinghub-acs -V` |

## Update ke versi terbaru

Jalankan perintah instalasi yang sama:
```bash
curl -fsSL https://raw.githubusercontent.com/msramdan/genieacs-billinghub-rust/main/deploy/get.sh | sudo sh
```
Data, pengaturan, dan password **tidak berubah**. Hanya programnya yang diganti. ACS mati ± 2 detik selama update.

## Backup data

Semua data ada di satu file `/var/lib/billinghub-acs/acs.db`. Backup bisa dilakukan saat ACS sedang berjalan:

```bash
apt install -y sqlite3
sqlite3 /var/lib/billinghub-acs/acs.db ".backup /root/backup-acs-$(date +%F).db"
cp /etc/billinghub-acs/config.toml /root/backup-config-$(date +%F).toml
```

Unduh file backup ke laptop dengan perintah ini di **PowerShell laptop** (bukan di server):
```powershell
scp root@IP_SERVER:/root/backup-acs-*.db .
```

**Mengembalikan backup** (misalnya ke server baru setelah ACS terpasang):
```bash
systemctl stop billinghub-acs
cp /root/backup-acs-TANGGAL.db /var/lib/billinghub-acs/acs.db
rm -f /var/lib/billinghub-acs/acs.db-wal /var/lib/billinghub-acs/acs.db-shm
chown bhacs:bhacs /var/lib/billinghub-acs/acs.db
systemctl start billinghub-acs
```

## Mengubah pengaturan lewat file (opsional)

Sebagian besar pengaturan bisa diubah dari dashboard (menu **Koneksi CWMP & NBI**).
Pengaturan port dan lokasi data ada di file config:
```bash
nano /etc/billinghub-acs/config.toml
systemctl restart billinghub-acs
```
Di `nano`, simpan dengan **Ctrl+O** lalu Enter, dan keluar dengan **Ctrl+X**.

## Uninstall

```bash
systemctl disable --now billinghub-acs
rm -f /etc/systemd/system/billinghub-acs.service /usr/local/bin/billinghub-acs /usr/local/bin/billinghub-cpe-sim
systemctl daemon-reload
```
Data dan config **tidak ikut terhapus** (`/var/lib/billinghub-acs`, `/etc/billinghub-acs`).
Hapus manual hanya kalau Anda yakin tidak memerlukannya lagi.

---

## Cara manual (tanpa internet dari server)

Pakai cara ini kalau server tidak bisa mengunduh dari GitHub.

1. Di laptop, buka https://github.com/msramdan/genieacs-billinghub-rust/releases lalu unduh paket yang sesuai:
   - `billinghub-acs-x86_64.tar.gz` untuk VPS/PC biasa (Intel/AMD);
   - `billinghub-acs-aarch64.tar.gz` untuk ARM 64-bit;
   - `billinghub-acs-armv7.tar.gz` untuk ARM 32-bit.

   Tidak yakin? Jalankan `uname -m` di server. Hasil `x86_64` berarti paket x86_64, `aarch64` berarti paket aarch64, `armv7l` berarti paket armv7.
2. Kirim paket ke server. Jalankan di **PowerShell laptop**, dari folder tempat file diunduh:
   ```powershell
   scp billinghub-acs-x86_64.tar.gz root@IP_SERVER:/root/
   ```
3. Di server:
   ```bash
   cd /root
   tar xzf billinghub-acs-x86_64.tar.gz
   cd billinghub-acs-x86_64
   sudo ./install.sh
   ```
4. Lanjutkan dari [langkah 4](#langkah-4--lihat-password-admin).
