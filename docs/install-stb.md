# Instalasi di STB (Armbian)

STB Android TV bekas seperti **ZTE B860H, Fiberhome HG680P**, dan sejenisnya yang sudah dipasangi **Armbian**
bisa menjadi server ACS yang hemat listrik (± 5 watt) dan cukup untuk ribuan ONT.
ACS ini hanya memakai ± 30 MB RAM.

Total waktu ± 30 menit (termasuk memasang Armbian). ⬅ [Kembali ke daftar panduan](INSTALL.md)

> Panduan ini untuk STB dengan **Armbian** (berbasis Ubuntu/Debian).
> STB yang menjalankan **OpenWrt** atau masih Android tidak didukung oleh panduan ini.

---

## Yang perlu disiapkan

- STB yang sudah terpasang Armbian (lihat langkah 0 kalau belum).
- Kabel LAN dari STB ke router/MikroTik. **Jangan pakai WiFi.**
- Adaptor daya asli STB.
- Laptop di jaringan yang sama untuk SSH.

---

## Langkah 0 — (Kalau belum) pasang Armbian ke STB

Kalau STB sudah memakai Armbian, lompat ke langkah 1.

Gambaran umumnya:
1. Unduh image Armbian khusus STB Amlogic, misalnya dari proyek komunitas **ophub/amlogic-s9xxx-armbian** di GitHub.
   Pilih image yang sesuai chip STB:
   - HG680P dan B860H umumnya **S905X**;
   - beberapa varian B860H memakai **S905X2**.
2. Tulis image ke **microSD/flashdisk** memakai **balenaEtcher** atau **Rufus** di laptop.
3. Masukkan ke STB, lalu nyalakan. Banyak STB perlu ditekan tombol **reset** (lubang kecil di port AV) saat dicolok listrik agar booting dari SD/USB.
4. Cari IP STB di MikroTik (**IP → DHCP Server → Leases**), lalu SSH. Login awal image ophub biasanya `root` / `1234`, dan Anda akan diminta membuat password baru.
5. (Opsional, disarankan) Pindahkan Armbian ke eMMC internal agar tidak bergantung pada SD card. Untuk image ophub, perintahnya `armbian-install`.

> Langkah ini berbeda-beda tiap model STB. Ikuti petunjuk dari penyedia image Armbian yang Anda pakai.

---

## Langkah 1 — Masuk ke STB dan cek jenisnya

```bash
ssh root@IP_STB
uname -m
```

| Hasil `uname -m` | Artinya |
|---|---|
| `aarch64` | ARM 64-bit. Paling umum dan didukung. |
| `armv7l` | ARM 32-bit. Didukung. |

---

## Langkah 2 — Atur jam (PENTING untuk STB)

STB **tidak punya baterai jam**. Setiap kali listrik mati, jam bisa kembali ke tahun lama,
sehingga semua ONT terlihat "offline". Aktifkan sinkronisasi jam otomatis dari internet:

```bash
timedatectl set-timezone Asia/Jakarta
timedatectl set-ntp true
timedatectl
```

✅ **Hasil yang benar:** ada baris `System clock synchronized: yes` dan jamnya sesuai jam HP Anda.

Kalau masih `no`, pasang layanan jam lalu cek lagi:
```bash
apt update && apt install -y systemd-timesyncd
systemctl enable --now systemd-timesyncd
timedatectl
```

---

## Langkah 3 — Beri STB IP tetap

IP STB tidak boleh berubah-ubah, karena ONT dan MikroTik mengarah ke IP ini.
Cara paling mudah adalah lewat **MikroTik**:

1. Winbox → **IP → DHCP Server → Leases**.
2. Cari IP STB, klik kanan, lalu pilih **Make Static**.

Catat IP-nya. Contoh di panduan ini: **`192.168.88.10`**.

---

## Langkah 4 — Kurangi penulisan ke eMMC / SD card

eMMC dan SD card bisa cepat rusak kalau terus-menerus ditulisi log. Batasi ukuran log:

```bash
sed -i 's/^#\?SystemMaxUse=.*/SystemMaxUse=50M/' /etc/systemd/journald.conf
systemctl restart systemd-journald
```

---

## Langkah 5 — Pasang BillingHub ACS (satu perintah)

Ganti `acs.domainanda.id` dengan **domain atau IP publik** yang nanti dipakai ONT untuk mengakses STB:

```bash
curl -fsSL https://raw.githubusercontent.com/msramdan/genieacs-billinghub-rust/main/deploy/get.sh | sudo BH_PUBLIC_HOST=acs.domainanda.id sh
```

Belum punya domain? Jalankan tanpa `BH_PUBLIC_HOST=...`, lalu atur belakangan dari dashboard:
```bash
curl -fsSL https://raw.githubusercontent.com/msramdan/genieacs-billinghub-rust/main/deploy/get.sh | sudo sh
```

✅ **Hasil yang benar:** muncul **`active (running)`** dan alamat UI/CWMP/NBI.

Lihat password admin:
```bash
cat /root/billinghub-acs-admin.txt
```

❌ **Kalau gagal:**

| Pesan | Solusi |
|---|---|
| `curl: command not found` | Jalankan `apt update && apt install -y curl`, lalu ulangi. |
| `SSL certificate problem` / `certificate is not yet valid` | Jam STB salah. Ulangi langkah 2, lalu ulangi langkah 5. |
| `systemctl: command not found` | Sistem di STB bukan Armbian (kemungkinan OpenWrt). Tidak didukung. |

---

## Langkah 6 — Buka dashboard

Dari laptop di jaringan yang sama, buka `http://192.168.88.10:3000`, lalu login dengan `admin` dan password dari langkah 5.

✅ Kalau halaman Ringkasan terbuka, ACS sudah berjalan di STB.

---

## Langkah 7 — Agar ONT dari luar bisa masuk (NAT di MikroTik)

STB berada di jaringan lokal, jadi port dari internet harus **diteruskan (dst-nat)** ke STB.
Buka **Winbox → New Terminal**, lalu tempel perintah berikut. Ganti `ether1` dengan interface WAN/internet Anda, dan `192.168.88.10` dengan IP STB:

```
/ip firewall nat
add chain=dstnat in-interface=ether1 protocol=tcp dst-port=7547 action=dst-nat to-addresses=192.168.88.10 to-ports=7547 comment="ACS CWMP"
add chain=dstnat in-interface=ether1 protocol=tcp dst-port=3000 action=dst-nat to-addresses=192.168.88.10 to-ports=3000 comment="ACS UI"
add chain=dstnat in-interface=ether1 protocol=tcp dst-port=7557 action=dst-nat to-addresses=192.168.88.10 to-ports=7557 comment="ACS NBI"
add chain=dstnat in-interface=ether1 protocol=tcp dst-port=7567 action=dst-nat to-addresses=192.168.88.10 to-ports=7567 comment="ACS firmware"
```

Kalau WAN memakai **PPPoE** (misalnya IndiHome bisnis), ganti `in-interface=ether1` dengan nama interface PPPoE, misalnya `in-interface=pppoe-out1`.

Hal yang perlu diperhatikan:
- **ONT di jaringan lokal yang sama dengan STB?** Isi ACS URL di ONT dengan **IP lokal STB** (`http://192.168.88.10:7547`). Cara ini paling mudah dan tidak butuh NAT.
- **IP WAN MikroTik bukan IP publik** (berada di balik NAT ISP)? Minta ISP meneruskan port, atau gunakan VPS + VPN.
- **Port 7547 diblokir ISP?** Gunakan port luar lain, misalnya `dst-port=17547 ... to-ports=7547`, dan isi ACS URL ONT dengan `http://IP_PUBLIK:17547`.
- **Keamanan:** NBI (7557) sebaiknya hanya bisa diakses server billing. Tambahkan `src-address=IP_SERVER_BILLING` pada baris NBI.

---

## Selesai

👉 Lanjutkan ke **[Setelah instalasi](setelah-install.md)** untuk menyambungkan ONT dan billing.

Perintah sehari-hari, update, backup, dan uninstall **sama persis dengan Ubuntu**.
Lihat [bagian perintah sehari-hari](install-ubuntu.md#perintah-sehari-hari).

### Tips agar STB awet
- Pakai **adaptor asli**. Adaptor lemah bisa membuat STB restart sendiri dan merusak data.
- Taruh STB di tempat yang berventilasi. Kalau perlu, tambahkan heatsink kecil di chip.
- Pasang **UPS** atau colokkan ke UPS router, supaya data tidak rusak saat listrik mati.
- Lakukan **backup rutin** (lihat [backup](install-ubuntu.md#backup-data)) dan simpan salinannya di luar STB.
