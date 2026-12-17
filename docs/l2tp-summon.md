# VPN L2TP — Agar ACS di VPS Bisa Menjangkau Modem

Panduan ini menyambungkan **MikroTik** ke **server ACS** lewat VPN L2TP,
sehingga tombol **Summon** dan perintah langsung (ganti WiFi, reboot, dll.) sampai ke modem **saat itu juga**.

Semuanya dikelola dari dashboard ACS, menu **VPN L2TP**:
**Tambah router → salin script → tempel di Terminal MikroTik.** Script berlaku untuk **RouterOS v6 dan v7**.

![Menu VPN L2TP di dashboard ACS](assets/l2tp-1-halaman.webp)

⬅ [Kembali ke Setelah instalasi](setelah-install.md)

1. [Perlu atau tidak?](#1-perlu-atau-tidak)
2. [Siapkan data](#2-siapkan-data)
3. [Langkah 1 — Buka UDP 1701 di provider VPS](#3-langkah-1--buka-udp-1701-di-provider-vps)
4. [Langkah 2 — Tambah router di dashboard](#4-langkah-2--tambah-router-di-dashboard)
5. [Langkah 3 — Tempel script di MikroTik](#5-langkah-3--tempel-script-di-mikrotik)
6. [Langkah 4 — Cek hasilnya](#6-langkah-4--cek-hasilnya)
7. [Kelola router](#7-kelola-router)
8. [Pemecahan masalah](#8-pemecahan-masalah)
9. [Pertanyaan umum](#9-pertanyaan-umum)
10. [Lewat terminal (opsional)](#10-lewat-terminal-opsional)

---

## 1. Perlu atau tidak?

Komunikasi ACS dan modem ada **dua arah**:

| Arah | Contoh | Butuh VPN? |
|---|---|---|
| Modem → ACS | Modem melapor (*inform*), muncul di dashboard | ❌ Tidak. Modem cukup bisa membuka URL ACS. |
| ACS → Modem | **Summon**, perintah langsung | ✅ Ya, kalau ACS tidak bisa menjangkau IP modem |

IP modem biasanya IP privat (`10.x`, `172.16–31.x`, `192.168.x`) di balik MikroTik.
ACS di VPS **tidak bisa** menghubungi IP privat itu, sehingga Summon `timeout`.
Perintah tetap masuk antrian dan baru jalan saat modem melapor berikutnya (bisa beberapa menit).

VPN L2TP membuat "jalan pintas" ACS → MikroTik → modem:

```
  ┌──────────────┐   VPN L2TP (UDP 1701)      ┌───────────┐        ┌────────┐
  │  Server ACS  │ ◀────────────────────────▶ │ MikroTik  │ ─────▶ │ Modem  │
  │   (VPS)      │  10.255.255.1  ⇄  .2       │ l2tp-acs  │        │  ONT   │
  └──────────────┘                            └───────────┘        └────────┘
        ACS bisa langsung ping / Summon ke IP modem (mis. 10.195.0.25)
```

**Kesimpulan cepat:**

- ACS di **VPS / cloud** atau jaringan lain → **pakai VPN L2TP**.
- ACS **lokal** (STB, PC, server) di jaringan yang sama dengan modem → **tidak perlu**.

> **Cara memastikan:** menu **VPN L2TP → Tes ke modem**, isi IP modem, klik **Ping**.
> Kalau sudah ada balasan tanpa VPN, VPN **tidak perlu**.

**Berat tidak?** Tidak. Server baru memasang `xl2tpd` saat router pertama ditambahkan.
Pemakaian sekitar 2 MB RAM, ditambah ±6 MB per router yang tersambung.
Yang lewat VPN hanya perintah ACS ↔ modem (beberapa KB), bukan internet pelanggan.

---

## 2. Siapkan data

| Data | Contoh | Cara mencari |
|---|---|---|
| Login dashboard ACS sebagai **Admin** | | Menu VPN L2TP hanya untuk admin |
| Akses MikroTik (Winbox / WebFig) | | User **full** |
| **Subnet IP modem** | `10.195.0.0/23`, `10.200.0.0/22` | Lihat di bawah |

**Mencari subnet modem.** Yang dicari adalah IP yang tertulis di *Connection Request URL* modem.
Di dashboard ACS buka sebuah perangkat, lalu tab **Parameter**, cari `ConnectionRequestURL`,
misalnya `http://10.195.0.25:7547/` → IP modem `10.195.0.25`.

Biasanya IP itu berasal dari salah satu ini di MikroTik:

```
/ip address print           (subnet VLAN TR-069 / manajemen ONT)
/ip pool print              (pool PPPoE / DHCP pelanggan)
```

Masukkan **semua** subnet yang dipakai modem: subnet WAN TR-069 **dan** pool PPPoE kalau modem melapor lewat PPPoE.

> Jangan memasukkan subnet yang terlalu luas seperti `10.0.0.0/8`.
> Dashboard menolak subnet yang bisa memutus internet VPS.

---

## 3. Langkah 1 — Buka UDP 1701 di provider VPS

MikroTik menyambung ke server ACS lewat **UDP port 1701**. Cukup sekali per server.

- Buka panel provider VPS (Tencent / AWS / Sumopod / Biznet / dll.), menu **Firewall** atau **Security Group**.
- Tambahkan aturan **Inbound: UDP 1701, sumber 0.0.0.0/0**, atau batasi ke IP publik MikroTik kalau IP-nya tetap.
- **NAT VPS** (SSH memakai port aneh seperti 20217): minta provider meneruskan **UDP 1701** ke VPS.
- Kalau server memakai `ufw`, port dibuka otomatis.

---

## 4. Langkah 2 — Tambah router di dashboard

1. Login dashboard ACS → menu **VPN L2TP**.
2. Cek kartu **Server L2TP**:
   - **Status** `Aktif` atau `Belum dipakai` = siap.
   - **Alamat server** harus IP publik VPS (terdeteksi otomatis).
     Kalau salah (misalnya VPS di balik NAT), klik ikon ✏️ dan isi IP publik / domain.
3. Klik **Tambah router**, lalu isi:

   | Kolom | Contoh | Keterangan |
   |---|---|---|
   | Nama router | `mt-pusat` | Tanpa spasi. Menjadi username VPN di MikroTik. |
   | Subnet IP modem | `10.195.0.0/23` dan `10.200.0.0/22` | Satu per baris, atau dipisah koma |
   | Catatan | `Kantor pusat` | Opsional |

   ![Dialog Tambah router](assets/l2tp-2-tambah.webp)

4. Klik **Buat akun VPN**. Password dibuat acak otomatis.
   Jendela **Script MikroTik** langsung muncul. Langkah berikutnya memakai script ini.

> **Router pertama di server ini?** Server memasang paket `xl2tpd` sendiri (sekitar 10–60 detik).
> Status menampilkan **Memasang xl2tpd…** lalu berubah menjadi **Aktif**.

> **Status "Helper belum aktif"?** ACS masih versi lama. Perbarui ACS (jalankan ulang `install.sh` dari paket terbaru),
> atau jalankan sekali di server: `sudo billinghub-l2tp init`.

---

## 5. Langkah 3 — Tempel script di MikroTik

1. Di jendela **Script MikroTik**, klik **Salin script**.
   Script bisa dibuka lagi kapan saja lewat tombol **Script MikroTik** di kartu router.
2. Buka **Winbox / WebFig** → menu **New Terminal**.
3. Tempel (klik kanan → **Paste**), lalu tekan **Enter**.

![Dialog Script MikroTik](assets/l2tp-3-script.webp)

Script yang **sama** berlaku untuk **RouterOS v6 dan v7** (sudah diuji di 6.49 dan 7.16). Contoh:

```
/interface l2tp-client remove [find name=l2tp-acs]
/ip firewall address-list remove [find list=bh-acs-modem]
/ip firewall filter remove [find comment="BillingHub ACS - Summon"]
/interface l2tp-client add name=l2tp-acs connect-to=103.10.20.30 user=mt-pusat password=Xy7... use-ipsec=no ...
/ip firewall address-list add list=bh-acs-modem address=10.195.0.0/23 comment="BillingHub ACS - Summon"
/ip firewall address-list add list=bh-acs-modem address=10.200.0.0/22 comment="BillingHub ACS - Summon"
/ip firewall filter add chain=forward in-interface=l2tp-acs dst-address-list=bh-acs-modem action=accept ...
:do { /ip firewall filter move [find comment="BillingHub ACS - Summon"] destination=([find dynamic=no]->0) } on-error={}
```

Isinya:

| Baris | Fungsi |
|---|---|
| `... remove ...` (3 baris) | Menghapus pengaturan BillingHub lama, jadi **aman ditempel ulang** |
| `/interface l2tp-client add ...` | Membuat VPN `l2tp-acs` ke server ACS. Internet pelanggan **tidak** lewat VPN (`add-default-route=no`). |
| `/ip firewall address-list add ...` | Daftar subnet modem yang boleh dijangkau ACS (`bh-acs-modem`) |
| `/ip firewall filter add ...` + `:do { move ... }` | Mengizinkan ACS → modem, lalu menaruh rule ini di **paling atas** supaya tidak terblokir rule drop |

> Tidak ada pengaturan PPPoE, RADIUS, atau NAT pelanggan yang diubah.

---

## 6. Langkah 4 — Cek hasilnya

**Di dashboard** (menu VPN L2TP): kartu router berubah menjadi **Tersambung** dalam 5–10 detik.
Kartu itu menampilkan interface (`ppp0`), IP tunnel, jam tersambung, dan traffic.

**Di MikroTik:**

```
/interface l2tp-client print where name=l2tp-acs
```

Di depan `l2tp-acs` harus ada huruf **R** (running). Di **IP → Addresses** muncul IP `10.255.255.x`.

**Tes ke modem:** di menu VPN L2TP bagian **Tes ke modem**, isi IP modem lalu klik **Ping**.
Hasil `✓ Modem membalas` berarti Summon bisa jalan.

**Tes Summon:** menu **Perangkat** → buka modem → klik **Summon**. Hasilnya harus langsung berhasil, bukan `timeout`.

---

## 7. Kelola router

Semua dari kartu router di menu **VPN L2TP**:

| Kebutuhan | Caranya |
|---|---|
| Tampilkan lagi script MikroTik | Tombol **Script MikroTik** |
| Ganti / tambah subnet modem | Ikon ✏️ → ubah subnet → simpan. Route di server langsung berubah. **Tempel ulang** script di MikroTik supaya address-list ikut sama. |
| Ganti password VPN | Ikon 🔑 → password baru → **tempel ulang** script di MikroTik |
| Tambah **router MikroTik lain** (cabang) | **Tambah router** lagi. Setiap router punya user & password sendiri. |
| Hapus router | Ikon 🗑️. VPN yang tersambung langsung diputus. Dashboard menampilkan script untuk membersihkan MikroTik-nya (opsional). |
| Ganti alamat server | Ikon ✏️ di **Alamat server**, lalu tempel ulang script di semua MikroTik |

Subnet antar-router **tidak boleh sama**. Dashboard menolak kalau bentrok.
Semua perubahan tercatat di **Log aktivitas**.

---

## 8. Pemecahan masalah

| Gejala | Penyebab & solusi |
|---|---|
| Status **Helper belum aktif** | ACS versi lama. Perbarui ACS, atau jalankan `sudo billinghub-l2tp init` di server. |
| Status **Ada error** | Pesan error ditampilkan di atas halaman. Misalnya `gagal memasang xl2tpd`: server tidak ada internet atau apt sedang dipakai. Coba di server: `sudo apt-get install -y xl2tpd ppp`, lalu ubah apa saja di dashboard (atau `sudo billinghub-l2tp sync`). |
| `l2tp-acs` di MikroTik **tidak running** (tidak ada huruf R) | 1) UDP 1701 belum dibuka di provider VPS (langkah 1). 2) **Alamat server** salah. Harus IP publik server ACS; perbaiki lalu tempel ulang script. 3) Password lama. Tempel ulang script terbaru. 4) Di server: `sudo journalctl -u xl2tpd -n 30`. |
| Sebelumnya jalan, tiba-tiba putus terus | Jalur UDP di modem/ISP MikroTik macet. Di MikroTik **disable** `l2tp-acs`, tunggu **3 menit**, lalu **enable** lagi. |
| Tersambung, tapi **ping modem gagal** | 1) Subnet modem belum didaftarkan di router itu. 2) Address-list di MikroTik belum sama: tempel ulang script. 3) Modem tersebut sedang mati. |
| Ping modem berhasil, **Summon tetap gagal** | 1) `timeout`: cek port Connection Request modem. 2) `401`: tunggu modem melapor sekali, karena ACS memasang password connection request otomatis. |
| Subnet ditolak: *mencakup gateway internet server* | Subnet terlalu luas (misalnya `10.0.0.0/8`) sehingga bisa memutus internet VPS. Pakai subnet yang lebih spesifik. |
| Router kedua tersambung tapi router pertama ikut terganggu | Pastikan setiap router punya akun sendiri (bukan satu akun dipakai dua MikroTik). |

---

## 9. Pertanyaan umum

**Apakah internet pelanggan jadi lewat VPS?**
Tidak. VPN hanya dipakai untuk lalu lintas ACS ↔ modem (`add-default-route=no`), dan trafiknya sangat kecil.

**Apakah aman?**
Login VPN memakai user dan password acak per router (CHAP). Di MikroTik, ACS **hanya** diizinkan menjangkau subnet di address-list `bh-acs-modem`.
VPN tidak memakai IPsec supaya mudah dan cocok di semua RouterOS. Isinya hanya perintah TR-069 yang tetap memakai password connection request.
Dashboard ACS tetap berjalan tanpa hak root. Perubahan diterapkan oleh helper kecil di server (`billinghub-l2tp`) yang memeriksa ulang semua isian.

**Apakah RADIUS / PPPoE perlu diubah?**
Tidak. User VPN dibuat di server ACS, bukan di RADIUS pelanggan.

**MikroTik tidak punya IP publik, bisa?**
Bisa. MikroTik yang memulai koneksi ke VPS (seperti VPN client), jadi cukup bisa akses internet.

**Server ACS pindah ke VPS baru?**
Buka UDP 1701 di VPS baru, tambah router lagi di dashboard baru, lalu tempel script barunya di MikroTik.
Script otomatis menimpa VPN lama.

---

## 10. Lewat terminal (opsional)

Untuk yang lebih suka SSH, perintah berikut memakai data yang **sama** dengan dashboard
(router yang ditambah di terminal juga muncul di dashboard, dan sebaliknya):

| Kebutuhan | Perintah |
|---|---|
| Setup cepat + router pertama (ditanya subnet) | `sudo billinghub-l2tp` |
| Lihat status VPN & route | `sudo billinghub-l2tp status` |
| Tampilkan script MikroTik | `sudo billinghub-l2tp mikrotik mt-pusat` |
| Tambah router | `sudo billinghub-l2tp add cabang2 192.168.50.0/24` |
| Ganti subnet | `sudo billinghub-l2tp subnet mt-pusat 10.195.0.0/23,10.200.0.0/22` |
| Hapus router | `sudo billinghub-l2tp remove cabang2` |
| Aktifkan helper dashboard | `sudo billinghub-l2tp init` |
| Hapus VPN L2TP dari server | `sudo billinghub-l2tp uninstall` |

`billinghub-l2tp` terpasang otomatis bersama ACS. Untuk ACS lama yang belum punya:

```bash
sudo curl -fsSL -o /usr/local/sbin/billinghub-l2tp https://raw.githubusercontent.com/msramdan/genieacs-billinghub-rust/main/deploy/setup-l2tp.sh
sudo chmod +x /usr/local/sbin/billinghub-l2tp
sudo billinghub-l2tp init
```

> Menu dashboard tetap butuh ACS versi baru. Tanpa itu, kelola lewat terminal saja.
