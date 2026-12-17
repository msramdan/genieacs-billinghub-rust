# L2TP Summon — Agar ACS di VPS Bisa Menjangkau Modem

Panduan ini menyambungkan **MikroTik** ke **server ACS** lewat tunnel L2TP,
sehingga tombol **Summon** dan perintah langsung (ganti WiFi, reboot, dll.) sampai ke modem **saat itu juga**.

⬅ [Kembali ke Setelah instalasi](setelah-install.md)

1. [Perlu atau tidak?](#1-perlu-atau-tidak)
2. [Siapkan data](#2-siapkan-data)
3. [Langkah 1 — Buka UDP 1701 di provider VPS](#3-langkah-1--buka-udp-1701-di-provider-vps)
4. [Langkah 2 — Pasang L2TP di server ACS](#4-langkah-2--pasang-l2tp-di-server-acs)
5. [Langkah 3 — Tempel perintah di MikroTik](#5-langkah-3--tempel-perintah-di-mikrotik)
6. [Langkah 4 — Cek hasilnya](#6-langkah-4--cek-hasilnya)
7. [Perintah sehari-hari](#7-perintah-sehari-hari)
8. [Pemecahan masalah](#8-pemecahan-masalah)
9. [Pertanyaan umum](#9-pertanyaan-umum)

---

## 1. Perlu atau tidak?

Komunikasi ACS dan modem ada **dua arah**:

| Arah | Contoh | Butuh L2TP? |
|---|---|---|
| Modem → ACS | Modem melapor (*inform*), muncul di dashboard | ❌ Tidak. Modem cukup bisa membuka URL ACS. |
| ACS → Modem | **Summon**, perintah langsung | ✅ Ya, kalau ACS tidak bisa menjangkau IP modem |

IP modem biasanya IP privat (`10.x`, `172.16–31.x`, `192.168.x`) di balik MikroTik.
ACS di VPS **tidak bisa** menghubungi IP privat itu, sehingga Summon `timeout`.
Perintah tetap masuk antrian dan baru jalan saat modem melapor berikutnya (bisa beberapa menit).

L2TP membuat "jalan pintas" ACS → MikroTik → modem:

```
  ┌──────────────┐   tunnel L2TP (UDP 1701)   ┌───────────┐        ┌────────┐
  │  Server ACS  │ ◀────────────────────────▶ │ MikroTik  │ ─────▶ │ Modem  │
  │   (VPS)      │  10.255.255.1  ⇄  .2       │ l2tp-acs  │        │  ONT   │
  └──────────────┘                            └───────────┘        └────────┘
        ACS bisa langsung ping / Summon ke IP modem (mis. 10.195.0.25)
```

**Kesimpulan cepat:**

- ACS di **VPS / cloud** atau jaringan lain → **pasang L2TP**.
- ACS **lokal** (STB, PC, server) di jaringan yang sama dengan modem → **tidak perlu**.

> **Cara memastikan:** dari server ACS jalankan `ping <IP-modem>`.
> Kalau sudah ada balasan, L2TP **tidak perlu**.

---

## 2. Siapkan data

| Data | Contoh | Cara mencari |
|---|---|---|
| Akses SSH server ACS (root / sudo) | `ubuntu@103.10.20.30` | Dari provider VPS |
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
> Ini bisa bentrok dengan jaringan internal VPS (script akan menolak atau memperingatkan).

---

## 3. Langkah 1 — Buka UDP 1701 di provider VPS

MikroTik menyambung ke server ACS lewat **UDP port 1701**.

- Buka panel provider VPS (Tencent / AWS / Sumopod / Biznet / dll.), menu **Firewall** atau **Security Group**.
- Tambahkan aturan **Inbound: UDP 1701, sumber 0.0.0.0/0**, atau batasi ke IP publik MikroTik kalau IP-nya tetap.
- Kalau server memakai `ufw`, script akan membukanya otomatis.

---

## 4. Langkah 2 — Pasang L2TP di server ACS

Login SSH ke server ACS, lalu jalankan **satu per satu**.

**a. Ambil script** (cukup sekali):

```bash
sudo curl -fsSL -o /usr/local/sbin/billinghub-l2tp https://raw.githubusercontent.com/msramdan/genieacs-billinghub-rust/main/deploy/setup-l2tp.sh
sudo chmod +x /usr/local/sbin/billinghub-l2tp
```

> Kalau ACS dipasang dari paket versi baru, script ini sudah tersedia. Langkah a boleh dilewati.

**b. Pasang:**

```bash
sudo billinghub-l2tp
```

Script akan bertanya subnet modem. Isi dengan subnet dari langkah sebelumnya, pisahkan dengan koma:

```
Subnet modem: 10.195.0.0/23,10.200.0.0/22
```

**Hasil yang benar** (password-nya acak, punya Anda akan berbeda):

```
>> L2TP server aktif di UDP 1701 (IP tunnel ACS: 10.255.255.1)
>> router 'mikrotik1' ditambahkan, subnet modem: 10.195.0.0/23,10.200.0.0/22

================ PERINTAH UNTUK MIKROTIK "mikrotik1" ================
Buka MikroTik > New Terminal, salin SEMUA baris di bawah, tempel, Enter.
...
/interface l2tp-client remove [find name=l2tp-acs]
/ip firewall address-list remove [find list=bh-acs-modem]
/ip firewall filter remove [find comment="BillingHub ACS - Summon"]
/interface l2tp-client add name=l2tp-acs connect-to=103.10.20.30 user=mikrotik1 password=Xy7... use-ipsec=no ...
/ip firewall address-list add list=bh-acs-modem address=10.195.0.0/23 ...
/ip firewall address-list add list=bh-acs-modem address=10.200.0.0/22 ...
/ip firewall filter add chain=forward in-interface=l2tp-acs dst-address-list=bh-acs-modem action=accept ...
:do { /ip firewall filter move ... } on-error={}
=================================================================
```

Biarkan layar ini terbuka. Bagian **PERINTAH UNTUK MIKROTIK** dipakai di langkah berikutnya.

> **Tanpa pertanyaan** (misalnya untuk otomasi):
> `sudo BH_L2TP_SUBNETS=10.195.0.0/23,10.200.0.0/22 billinghub-l2tp`

---

## 5. Langkah 3 — Tempel perintah di MikroTik

1. Buka **Winbox** → menu **New Terminal**.
2. Salin **semua baris** perintah dari langkah 2, mulai dari `/interface l2tp-client remove` sampai baris `:do { ... }`.
3. Tempel di terminal (klik kanan → **Paste**), lalu tekan **Enter**.

Perintah ini sudah diuji di **RouterOS v6 dan v7**. Isinya:

| Baris | Fungsi |
|---|---|
| `... remove ...` (3 baris) | Menghapus pengaturan BillingHub lama, jadi **aman ditempel ulang** |
| `/interface l2tp-client add ...` | Membuat tunnel `l2tp-acs` ke server ACS. Internet pelanggan **tidak** lewat tunnel (`add-default-route=no`). |
| `/ip firewall address-list add ...` | Daftar subnet modem yang boleh dijangkau ACS (`bh-acs-modem`) |
| `/ip firewall filter add ...` + `:do { move ... }` | Mengizinkan ACS → modem, lalu menaruh rule ini di **paling atas** supaya tidak terblokir rule drop |

> Tidak ada pengaturan PPPoE, RADIUS, atau NAT pelanggan yang diubah.

---

## 6. Langkah 4 — Cek hasilnya

**Di MikroTik:**

```
/interface l2tp-client print where name=l2tp-acs
```

Di depan `l2tp-acs` harus ada huruf **R** (running), biasanya dalam 5–10 detik.
Di menu **IP → Addresses** muncul IP `10.255.255.x` pada interface `l2tp-acs`.

**Di server ACS:**

```bash
sudo billinghub-l2tp status
```

Hasil yang benar:

```
xl2tpd    : active
connect-to: 103.10.20.30   tunnel ACS: 10.255.255.1
router mikrotik1: TERSAMBUNG lewat ppp0 (IP MikroTik di tunnel: 10.255.255.2)
   subnet 10.195.0.0/23 -> 10.195.0.0/23 dev ppp0 scope link
   subnet 10.200.0.0/22 -> 10.200.0.0/22 dev ppp0 scope link
```

**Tes ke modem** (ganti dengan IP modem asli):

```bash
ping -c3 10.195.0.25
```

**Tes dari dashboard:** buka perangkat lalu klik **Summon**. Hasilnya harus langsung berhasil, bukan `timeout`.

---

## 7. Perintah sehari-hari

Semua dijalankan di server ACS dengan `sudo`:

| Kebutuhan | Perintah |
|---|---|
| Lihat status tunnel & route | `sudo billinghub-l2tp status` |
| Tampilkan lagi perintah MikroTik | `sudo billinghub-l2tp mikrotik mikrotik1` |
| Ganti / tambah subnet modem | `sudo billinghub-l2tp subnet mikrotik1 10.195.0.0/23,10.200.0.0/22,10.210.0.0/24` |
| Tambah **router MikroTik lain** | `sudo billinghub-l2tp add cabang2 192.168.50.0/24` |
| Hapus router | `sudo billinghub-l2tp remove cabang2` |
| Hapus L2TP dari server | `sudo billinghub-l2tp uninstall` |

**Setelah mengganti subnet**, route di server langsung berubah.
Tempel juga perintah dari `billinghub-l2tp mikrotik <nama>` ke MikroTik, supaya address-list di sana ikut berubah.
Perintahnya aman ditempel ulang.

**Banyak router (cabang).** Setiap router mendapat user dan password sendiri, dan setiap subnet diarahkan ke tunnel router pemiliknya.
Subnet antar-router **tidak boleh sama**.

---

## 8. Pemecahan masalah

| Gejala | Penyebab & solusi |
|---|---|
| `l2tp-acs` di MikroTik **tidak running** (tidak ada huruf R) | 1) UDP 1701 belum dibuka di provider VPS (langkah 1). 2) `connect-to` salah. Harus IP publik server ACS; kalau server pindah IP, tempel ulang perintah dari `billinghub-l2tp mikrotik <nama>`. 3) Password salah. Tempel ulang perintah terbaru. 4) Di server: `sudo journalctl -u xl2tpd -n 30`. |
| Sebelumnya jalan, tiba-tiba putus terus | Jalur UDP di modem/ISP MikroTik macet. Di MikroTik **disable** `l2tp-acs`, tunggu **3 menit**, lalu **enable** lagi. |
| Tunnel running, tapi **ping modem gagal** | 1) Subnet modem belum didaftarkan (`billinghub-l2tp status` menampilkan subnet apa saja). 2) Address-list di MikroTik belum sama, jadi tempel ulang perintah MikroTik. 3) Modem tersebut sedang mati. |
| Ping modem berhasil, **Summon tetap gagal** | 1) `timeout`: cek port Connection Request modem, misalnya `curl -m5 http://IP-modem:7547/`. 2) `401`: tunggu modem melapor sekali, karena ACS memasang password connection request otomatis. |
| Script menolak subnet: *mencakup gateway internet server* | Subnet terlalu luas (misalnya `10.0.0.0/8`) sehingga bisa memutus internet VPS. Pakai subnet yang lebih spesifik. |
| Peringatan *bertumpuk dengan jaringan lokal server* | IP internal VPS satu rentang dengan IP modem. Biasanya tetap jalan, karena route yang lebih spesifik menang. Cek dengan `ip route get <IP-modem>`: hasilnya harus `dev ppp...`. |
| Router kedua tersambung tapi router pertama ikut terganggu | Pastikan setiap router punya nama sendiri (`add`) dan subnetnya tidak sama. |

---

## 9. Pertanyaan umum

**Apakah internet pelanggan jadi lewat VPS?**
Tidak. Tunnel hanya dipakai untuk lalu lintas ACS ↔ modem (`add-default-route=no`), dan trafiknya sangat kecil.

**Apakah aman?**
Login tunnel memakai user dan password acak per router (CHAP). Di MikroTik, ACS **hanya** diizinkan menjangkau subnet di address-list `bh-acs-modem`.
Tunnel tidak memakai IPsec supaya mudah dan cocok di semua RouterOS. Isinya hanya perintah TR-069 yang tetap memakai password connection request.

**Apakah RADIUS / PPPoE perlu diubah?**
Tidak. User tunnel dibuat di server ACS, bukan di RADIUS pelanggan.

**MikroTik tidak punya IP publik, bisa?**
Bisa. MikroTik yang memulai koneksi ke VPS (seperti VPN client), jadi cukup bisa akses internet.

**Server ACS pindah ke VPS baru?**
Ulangi langkah 1–3 di server baru. IP publik baru terdeteksi otomatis dan password router juga dibuat baru,
jadi perintah MikroTik **wajib** ditempel ulang. Perintahnya otomatis menimpa tunnel lama.

**IP di `connect-to` salah terdeteksi?**
Misalnya VPS punya beberapa IP. Isi manual dengan `sudo BH_L2TP_CONNECT=<IP-publik> billinghub-l2tp`, lalu tempel ulang perintah MikroTik.
