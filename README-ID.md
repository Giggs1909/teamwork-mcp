# teamwork

![version](https://img.shields.io/badge/version-1.0.0-blue)
![license](https://img.shields.io/badge/license-MIT-green)
![language](https://img.shields.io/badge/engine-Rust-orange)
![protocol](https://img.shields.io/badge/MCP-stdio%20JSON--RPC-purple)

> 🇬🇧 English version: [README-EN.md](README-EN.md)

**MCP engine multi-agent untuk giliran device Android bersama** — antrean job FIFO, deteksi sesi-selesai, kontrol device terjaga, registry skill & plugin. Satu binary stdio untuk semua AI agent (OpenCode, Claude Code, Codex, Hermes, Antigravity CLI, omp, phi, dll.).

## Daftar isi

- [Masalah yang diselesaikan](#masalah-yang-diselesaikan)
- [Arsitektur](#arsitektur)
- [Cara kerja verdict](#cara-kerja-verdict)
- [Alur kerja multi-agent](#alur-kerja-multi-agent)
- [Tools](#tools)
- [Konfigurasi](#konfigurasi)
- [Instalasi per agent](#instalasi-per-agent)
- [Build](#build)
- [Pengujian](#pengujian)
- [Troubleshooting](#troubleshooting)
- [Keamanan & privasi](#keamanan--privasi)
- [Changelog](#changelog)
- [Lisensi](#lisensi)

## Masalah yang diselesaikan

Satu HP Android dipakai bergantian oleh banyak sesi dari banyak AI agent; job tiap sesi bisa banyak, tujuannya satu: device yang sama. Tiga kegagalan klasik terjadi berulang:

1. **Sesi rebutan** — dua agent mengirim input bergantian; tap mendarat di aplikasi yang salah.
2. **Sesi selesai tapi tertinggal** — agent selesai bekerja, aplikasinya (TikTok, Instagram, dll.) tetap di foreground. Sesi berikutnya mengira device sibuk dan menunggu tanpa akhir.
3. **Tidak ada yang tahu siapa antre** — tanpa antrean, sesi yang datang belakangan bisa menyalip atau menabrak sesi yang sedang bekerja.

`teamwork` menjawab ketiganya: antrean job FIFO yang adil, deteksi otomatis "sudah selesai tapi tertinggal di layar", HOME otomatis saat selesai, dan kontrol device yang ditolak otomatis bila device tidak sedang milikmu.

## Arsitektur

```
 ┌──────────────────────────────┐        stdio JSON-RPC (MCP)
 │ AI agent (sesi mana pun)     │ ───────────────────────────┐
 │ OpenCode · Claude Code ·     │                            ▼
 │ Codex · Hermes · Antigravity │              ┌─────────────────────────┐
 └──────────────────────────────┘              │ teamwork-mcp (Rust      │
         ▲                                     │ 22 tools)               │
         │ tools/call                          └────┬───────────┬────────┘
         └──────────────────────────────────────────┘           │
                                            ┌───────────────────┴───────────────────┐
                                            ▼                                       ▼
                              ~/.opencode/teamwork/                    adb (PATH / $ADB)
                              ├─ locks/<resource>.json  (TTL 15 mnt)   ├─ dumpsys activity/power
                              ├─ queue.json             (FIFO, 30 mnt) ├─ input tap/swipe/keyevent
                              ├─ .fg-state.json         (stabilitas fg)├─ screencap / uiautomator
                              └─ state.json             (legacy, diabaikan)  └─ am start / monkey
```

Keputusan desain penting:

- **Satu binary, semua agent.** MCP adalah protokol universal; bedanya antar-agent hanya file config tempat binary didaftarkan (lihat [Instalasi per agent](#instalasi-per-agent)).
- **State di folder bersama, bukan di proses.** Lock, antrean, dan catatan stabilitas foreground ditulis ke disk (`~/.opencode/teamwork/`) dengan nama & format yang kompatibel dengan `cli.cjs` bawaan OpenCode — CLI bawaan dan server Rust bisa dipakai bergantian dan saling melihat.
- **Operasi cepat sekuensial, operasi tunggu paralel.** Request normal ditangani berurutan di thread utama (urutan antar-tool terjaga: `enqueue` lalu `queue_status` selalu konsisten). Hanya panggilan yang memang memblokir lama (`wait_free`, `wait_turn`, `acquire` dengan tunggu panjang) yang berjalan di thread sendiri agar panggilan lain tetap responsif.
- **Polling di dalam server, bukan di LLM.** Sesi memanggil satu tool tunggu; server yang memantau device. Tidak ada token LLM yang terbuang untuk loop pengecekan.
- **Stabilitas foreground persisten.** Catatan "foreground ini tidak berubah sejak kapan" disimpan di `.fg-state.json` dan diadopsi proses server berikutnya. Sesi baru dari agent mana pun tidak lagi mengulang masa `busy-grace` 60 detik dari nol.

## Cara kerja verdict

`teamwork_peek` menilai device dengan lima sinyal sekaligus:

| Sinyal | Sumber | Makna |
|---|---|---|
| Holder lock | `locks/*.json` (yang aktif; >15 mnt = basi, diabaikan) | Sesi lain memegang giliran secara eksplisit |
| Antrean job | `queue.json` | Ticket FIFO yang sedang menunggu |
| Driver proses | Proses host Windows/Unix (`screenrecord`, script record sesi lain) | Sesi lain sedang aktif menggerakkan HP dari PC ini |
| Idle input | `dumpsys power` → `mLastUserActivityTime(excludingAttention)` vs `/proc/uptime` | Sentuhan & input suntikan menggerakkannya; diam lama = tidak ada pengendali |
| Foreground | `dumpsys activity` → `topResumedActivity` + catatan stabilitas | Aplikasi di layar & sudah berapa lama tidak berubah |

Verdict yang dihasilkan:

| Verdict | Syarat | Arti |
|---|---|---|
| `free` | Foreground launcher/home. Paket home di-resolve berlapis: `cmd package resolve-activity` → `cmd shortcut get-default-launcher` → `pm resolve-activity` (cache 60 dtk), plus heuristik activity (`launcher`/`home`/`.Home`), jadi launcher bawaan maupun pihak ketiga (Lawnchair/Niagara/dll.) terbaca `free` | Device bebas |
| `free-idle` | Stabil ≥60 dtk **dan** idle ≥180 dtk **dan** tanpa holder/driver | Sesi sebelumnya selesai, aplikasinya tertinggal |
| `busy-holder` | Ada holder lock aktif | Tunggu / antre |
| `busy-active` | Ada driver lain, atau input <30 dtk lalu | Ada yang sedang menyentuh |
| `busy-grace` | Belum ada syarat bebas yang terpenuhi | Menunggu jendela idle |
| `no-device` | adb tidak menjawab | Device tidak terhubung |

> **Catatan untuk operator manusia:** jeda menyentuh beberapa menit bisa terlihat seperti idle. Karena itu verdict tidak pernah mengalahkan instruksi manusia yang hadir — bila operator berkata "gas, HP ini buatmu", sesi boleh lanjut meski verdict masih sibuk (lihat `force`).

## Alur kerja multi-agent

```
1. teamwork_turn {owner, agent, job}        → antre + tunggu + lock otomatis
2. teamwork_tap / swipe / launch / dump     → terjaga guard (lihat bawah)
3. teamwork_finish {owner}                  → lepas lock + keluar antrean
                                              + HOME ke device
```

Varian manual (kalau mau memegang giliran lebih lama): `teamwork_enqueue`
→ `teamwork_wait_turn {ticket}` → bekerja → `teamwork_finish`. Atau
`teamwork_acquire` → bekerja → `teamwork_release`; `acquire` tetap
menghormati antrean.

**Guard kontrol — SELALU AKTIF, bukan mode.** Tool pengendali (`tap`,
`swipe`, `drag`, `keyevent`, `launch`, `screenshot`, `ui_dump`) hanya
berjalan bila salah satu benar: kamu pemegang lock `device`, device
terbukti bebas menurut verdict (guard lalu **mengambil lock otomatis**
untukmu), atau `force=true`. Bila sesi lain memegang device, atau ada
ticket lain di depanmu dalam antrean, panggilan **ditolak dengan bukti**
(verdict + holder + snapshot) dan `next: teamwork_turn` — sesi itu dan
semua sesi berikutnya wajib menunggu. Tidak pernah diam-diam menyentuh
layar orang. `force` adalah override operator; pakai hanya atas perintah
eksplisit manusia.

## Tools

| Tool | Fungsi | Sifat |
|---|---|---|
| `teamwork_status` | Holder, antrean, snapshot device | read-only |
| `teamwork_peek` | Verdict device + alasan + antrean | read-only |
| `teamwork_acquire` | Ambil giliran langsung (antre bila perlu) | mutasi |
| `teamwork_release` | Lepas giliran; device langsung HOME (default) | mutasi |
| `teamwork_finish` | Lepas lock + keluar antrean + HOME, sekali panggil | mutasi |
| `teamwork_wait_free` | Blok sampai device bebas | read-only |
| `teamwork_enqueue` | Masuk antrean FIFO, dapat ticket | mutasi |
| `teamwork_wait_turn` | Tunggu giliran, lock diambil otomatis | mutasi |
| `teamwork_turn` | Satu langkah: antre + tunggu + lock otomatis | mutasi |
| `teamwork_queue_status` | Posisi, owner, agent, job, lama menunggu tiap ticket | read-only |
| `teamwork_dequeue` | Keluar antrean (by ticket/owner) | mutasi |
| `teamwork_tap` | Tap (x,y) | terkontrol guard |
| `teamwork_swipe` | Geser/sapu | terkontrol guard |
| `teamwork_drag` | Drag-and-drop (slider/thumb) | terkontrol guard |
| `teamwork_keyevent` | BACK/HOME/ENTER/dll. dari allowlist | terkontrol guard |
| `teamwork_launch` | Buka aplikasi by package (+activity opsional) | terkontrol guard |
| `teamwork_screenshot` | Screenshot PNG (gambar MCP) | terkontrol guard |
| `teamwork_ui_dump` | Hirarki UI ter-parse + bounds + titik tengah | terkontrol guard |
| `teamwork_skills_list` | Semua skill user-level terpasang | read-only |
| `teamwork_skill_get` | Isi satu skill (dibatasi root dikenal, maks 100 rb karakter) | read-only |
| `teamwork_plugins_list` | Plugin config + MCP server + file plugin | read-only |
| `teamwork_plugin_get` | Isi satu file plugin | read-only |

## Mode compact (hemat token)

Tool verbose (`teamwork_peek`, `teamwork_status`, `teamwork_wait_free`,
`teamwork_wait_turn`, `teamwork_queue_status`, `teamwork_skills_list`)
menerima parameter `compact: true` untuk balasan ringkas: verdict +
foreground + idle + stabilitas + owner saja, tanpa snapshot penuh,
entri antrean ramping, dan `skills_list` hanya id+nama. Set env
`TEAMWORK_COMPACT=1` di konfigurasi MCP agent-mu untuk membuat mode ini
default di semua tool — termasuk bukti (evidence) pada penolakan guard.
Perbandingan terukur di smoke test: peek 178 vs 281 karakter; pada
`skills_list` (116 skill) hematnya berlipat-lipat karena deskripsi panjang
tidak ikut terkirim.

### Rekomendasi hemat token

- Set `TEAMWORK_COMPACT=1` sekali di config agent; jangan kirim `compact:true` berulang.
- Pakai `teamwork_turn` (satu panggilan: antre + tunggu + lock), bukan `enqueue` lalu `wait_turn` (dua panggilan).
- Satu `teamwork_peek` cukup untuk memutuskan; jangan polling — biarkan `teamwork_turn`/`teamwork_wait_free` yang menunggu (blocking, nol token tambahan selama menunggu).
- `teamwork_ui_dump` hanya saat butuh koordinat; kalau sudah punya koordinat, langsung `tap`. Ambil `screenshot` hanya bila perlu melihat layar.
- Tutup giliran dengan `teamwork_finish`; jangan biarkan lock menggantung sampai TTL.

## Konfigurasi

| Variabel | Default | Fungsi |
|---|---|---|
| `TEAMWORK_HOME` | `~/.opencode/teamwork` | Folder state: lock, antrean, catatan foreground |
| `ADB` | `adb` (dari PATH) | Path binary adb bila tidak di PATH |
| `TEAMWORK_FREE_PKGS` | — | Package tambahan (pisah koma) yang dianggap bebas, mis. app catalog demo |
| `TEAMWORK_COMPACT` | nonaktif | Bila diset, semua balasan verbose otomatis ringkas (hemat token) — lihat [Mode compact](#mode-compact-hemat-token) |
| `TEAMWORK_LOG` | nonaktif | Bila diset, log diagnostik ditulis ke stderr (stdout tetap murni JSON-RPC) |

Ambang bawaan (hardcode, dipilih konservatif):

| Ambang | Nilai | Konteks |
|---|---|---|
| TTL lock | 15 menit | Sama dengan `cli.cjs`; acquire mengambil alih yang basi |
| TTL ticket antrean | 30 menit | Ticket lebih tua dibuang diam-diam saat antrean dibaca |
| `busy-active` | input <30 dtk | Ada yang sedang menyentuh |
| Stabilitas foreground | ≥60 dtk | Syarat `free-idle` |
| Idle bebas | ≥180 dtk (`idleFreeSec`) | Syarat `free-idle`; dapat dioverride per panggilan |

## Instalasi per agent

Salin binary hasil build (lihat [Build](#build)) ke tempat stabil, lalu
daftarkan dengan snippet dari [`examples/`](examples/agents.md):

| Agent | File config | Snippet |
|---|---|---|
| OpenCode (global) | `~/.config/opencode/opencode.json` | `examples/opencode.snippet.json` |
| Claude Code | `~/.claude.json` atau `claude mcp add -s user teamwork -- <path-binary>` | `examples/claude-code.json` |
| Codex CLI | `~/.codex/config.toml` | `examples/codex-config.toml` |
| Hermes Agent | `~/.hermes/config.yaml` → `mcp_servers` | `examples/hermes-config.yaml` |
| Antigravity CLI (`agy`) | `~/.gemini/config/mcp_config.json` atau `agy mcp add teamwork <path-binary>` | `examples/antigravity-mcp_config.json` |
| Agent MCP-stdio lain (omp, phi, dst.) | config MCP agent itu | pola generik: `{"command": "<path-binary>", "args": []}` |

## Build

Prasyarat: [Rust](https://rustup.rs) (rustup, profile minimal cukup; tambahkan komponen `rustfmt` untuk format).

```powershell
cd rust
cargo build --release
```

Hasil: `rust/target/release/teamwork-mcp[.exe]` — statis penuh (Windows/GNU: tambahkan `-C target-feature=+crt-static`), tanpa dependensi runtime.

**Windows tanpa Windows SDK:** toolchain MSVC butuh Windows SDK terpasang. Bila hanya punya VS Build Tools tanpa SDK, gunakan toolchain GNU + MinGW (mis. WinLibs):

```powershell
$env:RUSTFLAGS = "-C target-feature=+crt-static"
cargo +stable-x86_64-pc-windows-gnu build --release
```

## Pengujian

```powershell
# smoke test resmi (versi, 22 tool, registry, enqueue/dequeue terisolasi)
powershell -ExecutionPolicy Bypass -File test\smoke-rust.ps1

# pakai binary di path lain:
$env:TEAMWORK_BIN = "C:\path\teamwork-mcp.exe"
powershell -ExecutionPolicy Bypass -File test\smoke-rust.ps1
```

Smoke test mengarahkan state ke folder temp (`TEAMWORK_HOME` sementara) sehingga antrean & lock aslimu tidak tersentuh.

Uji konkurensi antrean multi-proses (5 server enqueue bersamaan, nol ticket boleh hilang):

```powershell
powershell -ExecutionPolicy Bypass -File test\queue-concurrency.ps1
```

## Troubleshooting

- **`no-device`** — adb tidak menemukan device. Cek `adb devices`, atau set `ADB` ke path adb-mu (mis. hasil `winget install Google.PlatformTools`).
- **`busy-grace` padahal idle lama** — stabilitas foreground belum mencapai 60 dtk *menurut catatan*. Catatan itu persisten antar-proses (`.fg-state.json`); bila baru pertama kali, satu kali masa tunggu 60 dtk adalah hal yang wajar.
- **Sesi lain "tidak terlihat"** — lock adalah protokol sukarela: sesi yang memakai adb mentah tanpa `acquire` tidak meninggalkan holder. Sebagai gantinya, sinyal idle-input dan driver-proses tetap menangkap aktivitasnya.
- **`queue.lock` tersisa** — file kunci antrean yang tertinggal (>5 dtk) dicuri otomatis oleh penunggu berikutnya; tidak perlu dihapus manual.
- **Server terasa lambat saat peek** — peek menjalankan tiga `dumpsys` paralel dengan timeout 8 dtk masing-masing; daftar driver proses di-cache 3 dtk. Di luar itu, perlambatan hampir selalu dari adb/device-nya sendiri.

## Keamanan & privasi

- **Tidak ada jaringan.** Server hanya berbicara ke localhost (stdio) dan ke device lewat adb. Tidak ada telemetri, tidak ada update-check.
- **`teamwork_screenshot` dan `teamwork_ui_dump` terjaga guard** — sama seperti tool kontrol lain, keduanya butuh `owner` pemegang giliran (atau device terbukti bebas, yang membuat guard mengambil lock otomatis). Isinya tetap layar pemilik device: perlakukan sebagai data sensitif; jangan teruskan ke pihak ketiga.
- **`force=true`** pada tool kontrol melewati semua pemeriksaan giliran. Itu override operator, bukan jalan pintas sesi.
- Registry skill/plugin hanya membaca file di dalam root yang dikenal (`~/.config/opencode/skills`, `~/.agents/skills`, `.opencode/skills`, folder plugin setara) dengan pemeriksaan containment `realpath`, dibatasi 100 rb karakter per baca.

## Changelog

### 1.0.0 — dibekukan sampai stabil

Versi **dibekukan di 1.0.0**: perbaikan stabilitas berikutnya tidak menaikkan nomor versi sampai dinyatakan stabil. (Nomor 2.x/3.0.0 dari iterasi pengembangan awal ditarik kembali ke 1.0.0; riwayat commit tetap utuh di git.)

- **Hak device tidak lagi menggantung (fix livelock)**: tiket di depan antrean kini bisa mengunci device juga saat verdict `busy-grace` yang tenang — idle ≥ 30 dtk dan foreground stabil ≥ 60 dtk. Sebelumnya lock hanya bisa diambil pada verdict `free`/`free-idle`, jadi aplikasi apa pun yang tertinggal di foreground (termasuk aplikasi target sesi itu sendiri) yang disentuh berkala bisa membuat tiket di depan menunggu selamanya. `busy-active` (device baru disentuh / driver sesi lain jalan) dan `no-device` tetap terblokir (fail-closed).

Keadaan 1.0.0:

- Engine **Rust murni** (implementasi JavaScript dihapus dari repo; kode JS terakhir tetap ada di riwayat git) — satu binary stdio statis, tanpa runtime.
- **Lock SELALU AKTIF** — guard tidak lagi membaca mode pill: selama ada holder `device`, semua sesi lain (termasuk sesi yang baru dibuka) ditolak dan harus antre; bila device terbukti bebas, guard mengambil lock otomatis untuk pemanggil.
- **`teamwork_turn`** — satu langkah antre + tunggu + lock; tool kontrol `screenshot` dan `ui_dump` kini ikut dijaga (butuh `owner`/`force`).
- **Heartbeat + pemulihan pemilik mati** — holder diperbarui tiap panggilan terjaga; lock milik proses yang sudah mati diambil alih setelah 180 dtk (lock CLI yang berumur pendek tetap aman 3 menit), TTL normal tetap 15 menit.
- Antrean job FIFO multi-agent (`enqueue`/`wait_turn`/`queue_status`/`dequeue`), `teamwork_finish` (lepas lock + antrean + HOME), lock basi tidak menghalangi, `acquire` menghormati antrean.
- Deteksi `free-idle` (sesi selesai tapi tertinggal di layar) dengan stabilitas foreground persisten antar-proses.
- Deteksi launcher tahan-gagal: paket home di-resolve berlapis (`cmd package resolve-activity` → `cmd shortcut get-default-launcher` → `pm resolve-activity`, cache 60 dtk) ditambah heuristik nama activity (`launcher`/`home`/`.Home`), jadi launcher bawaan maupun pihak ketiga langsung `free` tanpa menunggu jendela stabil 60 dtk.
- Transport dua jalur: operasi cepat sekuensial, panggilan tunggu di thread sendiri; panic dibalas `-32603`, JSON rusak `-32700`; semua panggilan adb/driver ber-timeout (peek 8 dtk, driver 3 dtk + cache).
- Mode compact hemat token (`compact` per panggilan / env `TEAMWORK_COMPACT=1`), termasuk registry skill/plugin dan kontrol device berjaga guard.
- Penulisan state atomik dengan nama temp unik per proses/thread; file temp UI dump unik per panggilan; kunci antrean kini menunggu sampai terambil (file basi dicuri otomatis) — tidak pernah lanjut tanpa kunci.

Jalur state (lock/antrean) tidak berubah sejak awal — data lama tetap terbaca.

## Lisensi

MIT — lihat [LICENSE](LICENSE).
