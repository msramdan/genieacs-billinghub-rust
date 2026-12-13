# Benchmark: BillingHub ACS (Rust) vs GenieACS 1.2.16

Ringkasan jujur: unggul di hampir semua sisi, kalah di dua hal (list perangkat via NBI dan ukuran database).

## Cara uji (adil untuk dua-duanya)

| | |
|---|---|
| Mesin | Intel i3-9100F (4 core), RAM 8 GB, Docker Desktop (WSL2) |
| ACS yang diuji | **dikunci ke 2 core yang sama** (cpuset 0,1). GenieACS: `genieacs-cwmp` + `genieacs-nbi` (2 worker masing-masing) + MongoDB 7 di core yang sama |
| Simulator & penguji | core lain (cpuset 2,3), jadi tidak berebut CPU dengan ACS |
| Perangkat | 2.000 ONT simulasi (`cpe-sim`, campuran model HG8245H5, EG8145V5, F670L, F663NV3a). Satu koneksi keep-alive per sesi seperti ONT asli |
| Discovery | Task NBI yang sama untuk keduanya: `refreshObject InternetGatewayDevice` |
| Pengukuran | CPU dari cgroup (`cpuacct.usage`), RAM = total RSS semua proses di container (untuk GenieACS: Node + MongoDB) |

Ulangi sendiri: `bash bench/run-in-docker.sh rust` lalu `bash bench/run-in-docker.sh genieacs`.
Hasil mentah ada di `bench/results/*/summary.jsonl`.

## Hasil

| Uji | ACS Rust | GenieACS + MongoDB | Selisih |
|---|---|---|---|
| RAM saat idle | **7,6 MB** | 562 MB | **±74× lebih kecil** |
| CPU saat idle | 0,0% | 0,8% | lebih hemat |
| Waktu start | 0,8 dtk | 3,1 dtk | ±3,8× lebih cepat |
| Onboarding 2.000 ONT baru | **6,0 dtk**, 2,4 dtk-CPU | 61,7 dtk, 25,7 dtk-CPU | **±10× lebih cepat, ±11× lebih hemat CPU** |
| RAM saat onboarding | 42 MB | 641 MB | ±15× lebih kecil |
| Full discovery 2.000 ONT | 80 dtk, **8,9 dtk-CPU** | 67 dtk, 47,5 dtk-CPU | waktu setara*, **±5× lebih hemat CPU** |
| Antri task via NBI | **1.285 req/dtk** | 291 req/dtk | ±4,4× lebih cepat |
| Summon / connection request NBI | **419 req/dtk**, p50 11 ms | 18,5 req/dtk, p50 534 ms | **±23× lebih cepat** |
| Lookup 1 perangkat (by serial) | 365 req/dtk, 6,8 dtk-CPU | 310 req/dtk, 13 dtk-CPU | ±1,2× lebih cepat, ±1,9× lebih hemat CPU |
| List 100 perangkat per halaman | 95 req/dtk | **239 req/dtk** | GenieACS ±2,5× lebih cepat |
| Inform 200 ONT/dtk | CPU 10%, respons 94 ms | CPU 75%, respons 971 ms | **±7× lebih hemat CPU, ±10× lebih cepat** |
| Inform 400 ONT/dtk | sanggup 374/dtk, CPU 21%, 109 ms | mentok 237/dtk, CPU 86%, 3,4 dtk | ±1,6× throughput, ±31× lebih cepat |
| Inform 1.000 ONT/dtk (diminta) | sanggup 687/dtk, CPU 23% | mentok 229/dtk, CPU 85% | **±3× throughput** |
| RAM puncak | 136 MB | 914 MB | ±6,7× lebih kecil |
| Ukuran database (2.000 ONT penuh) | 44 MB (SQLite) | **3,5 MB** (MongoDB terkompresi; 14 MB tanpa kompresi) | GenieACS lebih kecil |
| Ukuran image Docker | 42 MB (termasuk simulator) | 223 MB + MongoDB 875 MB = 1,1 GB | ±26× lebih kecil |

\* Waktu discovery dibatasi interval inform (60 dtk): task dikerjakan saat ONT inform berikutnya. Di ACS Rust,
2.000 ONT terdaftar dalam 6 detik sehingga semuanya inform di detik yang sama tiap menit (antre ke satu database).
Di jaringan asli waktu inform ONT tersebar, jadi antrean ini tidak terjadi.

## Catatan

- Inform 1.000/dtk: yang mentok di ACS Rust adalah simulatornya (CPU ACS masih 23%), bukan ACS-nya.
- List perangkat lebih lambat karena pencarian dilakukan di memori per permintaan. Ini kandidat optimasi berikutnya.
- Database lebih besar karena SQLite menyimpan path parameter apa adanya (tanpa kompresi) plus indeks path untuk
  pencarian NBI. 2.000 ONT penuh = 44 MB, masih kecil untuk STB sekalipun.
