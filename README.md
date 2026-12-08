# teamwork — MCP Engine multi-agent (giliran device + antrean job + kontrol + skills + plugins)

Satu HP Android dipakai bergantian oleh **banyak sesi dari banyak AI agent**
(OpenCode, Claude Code, Codex, Hermes, Antigravity CLI, omp, phi, dll.).
Job per sesi bisa banyak; tujuannya satu: device yang sama.

Masalah klasiknya: sesi yang selesai bekerja sering **tidak kembali ke home
screen** — aplikasinya (TikTok, Instagram, dll.) tertinggal di foreground.
Sesi berikutnya yang hanya melihat foreground akan mengira device masih
sibuk, padahal sesi sebelumnya sudah selesai.

Server MCP `teamwork` menyelesaikan itu:

1. **Antrean job FIFO** — sesi/agent mana pun mendaftar (`teamwork_enqueue`,
   dapat ticket + posisi), menunggu gilirannya (`teamwork_wait_turn`), lalu
   lock device diambil otomatis.
2. **Deteksi "selesai tapi tertinggal"** — sesi lama yang aplikasinya masih
   di layar tapi sudah lama tanpa input terdeteksi sebagai `free-idle`.
3. **Selesai langsung HOME** — `teamwork_finish` melepas lock, keluar dari
   antrean, dan mengirim HOME ke device. Giliran berikutnya selalu mulai
   dari home screen.
4. **Kontrol device terjaga** — tap/swipe/drag/launch hanya jalan bila kamu
   pemegang lock atau device terbukti bebas; ditolak (dengan bukti) bila
   dipegang sesi lain atau sedang aktif disentuh.
5. **Registry** — daftar & isi skill user-level, daftar plugin dan MCP
   server terdaftar di config.

Engine-nya **Rust** (satu binary stdio, tanpa runtime Node). Format lock &
folder state kompatibel dengan `cli.cjs` bawaan OpenCode
(`~/.opencode/teamwork/locks/*.json`, TTL 15 menit), jadi CLI dan MCP bisa
dipakai bergantian. Versi JS lama (`src/server.mjs`, v1.1.0) dipertahankan
sebagai fallback di repo ini.

## Cara kerja (yang dimaksud "auto tau")

```
Sesi B mau pakai HP
        │
        ▼
teamwork_peek / teamwork_wait_free / teamwork_wait_turn
        │
        ├─ Ada holder lock aktif? ──ya──► BUSY-HOLDER  (antre / tunggu)
        │
        ├─ Ada proses driver sesi lain? ──ya──► BUSY-ACTIVE
        │
        ├─ Input terakhir < 30 dtk? ──ya──► BUSY-ACTIVE (ada yang menyentuh)
        │
        ├─ Foreground launcher/catalog? ──ya──► FREE
        │
        └─ Foreground sama ≥60 dtk DAN idle ≥180 dtk DAN tanpa holder/driver
                        └──► FREE-IDLE (sesi lama selesai, aplikasi tertinggal)
```

| Sinyal | Sumber | Artinya |
|---|---|---|
| Holder lock | `~/.opencode/teamwork/locks/*.json` | Sesi lain memegang giliran (yang basi >15 mnt otomatis tidak menghalangi) |
| Antrean job | `~/.opencode/teamwork/queue.json` | Ticket FIFO per resource; yang menunggu tampil di `teamwork_queue_status` |
| Foreground | `dumpsys activity` → `topResumedActivity` | Aplikasi apa yang sedang di layar |
| Idle input | `dumpsys power` → `mLastUserActivityTime(excludingAttention)` vs `/proc/uptime` | Sentuhan & input suntikan sama-sama menggerakkannya |
| Driver proses | Proses host (`screenrecord`, script record sesi lain) | Sesi lain sedang aktif menggerakkan HP dari PC ini |

Penting: heuristik idle bisa tertipu oleh **manusia yang sedang hadir**
(jeda menyentuh beberapa menit terlihat seperti idle). Karena itu skill
pendamping `device-turn` mewajibkan go-ahead eksplisit operator bila
operator sedang chatting/aktif — heuristik tidak pernah mengalahkan
instruksi manusia yang hadir.

## Alur banyak job, satu device

```
1. teamwork_enqueue {owner, agent, job}        → dapat ticket + posisi
2. teamwork_wait_turn {ticket}                 → blok sampai giliranmu,
                                                 lock diambil otomatis
3. teamwork_tap / swipe / launch / ...         → terjaga oleh guard
4. teamwork_finish {owner}                     → lepas lock + keluar antrean
                                                 + HOME ke device
```

`teamwork_acquire` tetap tersedia untuk giliran langsung (tanpa antrean),
dan ia menghormati antrean: selama ada ticket lain di depanmu untuk
resource yang sama, acquire menunggu.

## Tools (21)

| Tool | Fungsi |
|---|---|
| `teamwork_status` | Mode teamwork, holder, ukuran antrean, snapshot device. Read-only. |
| `teamwork_peek` | Verdict device: `free` / `free-idle` / `busy-holder` / `busy-active` / `busy-grace` / `no-device` + alasannya. Read-only. |
| `teamwork_acquire` | Ambil giliran langsung (antre bila perlu), TTL 15 menit. |
| `teamwork_release` | Lepas giliran; untuk device langsung HOME (`home=true` default). |
| `teamwork_finish` | Selesai kerja: lepas lock + keluar antrean + HOME. |
| `teamwork_wait_free` | Blok sampai device bebas (termasuk deteksi free-idle). Read-only. |
| `teamwork_enqueue` | Masuk antrean job FIFO, dapat ticket. |
| `teamwork_wait_turn` | Tunggu ticket jadi giliran lalu lock diambil otomatis. |
| `teamwork_queue_status` | Lihat antrean: posisi, owner, agent, job, lama menunggu. |
| `teamwork_dequeue` | Keluar antrean (by ticket/owner). |
| `teamwork_tap` / `teamwork_swipe` / `teamwork_drag` | Input sentuh terjaga guard. |
| `teamwork_keyevent` | Keyevent dari allowlist (BACK, HOME, ENTER, dst.). |
| `teamwork_launch` | Buka aplikasi by package (activity opsional). |
| `teamwork_screenshot` | Screenshot PNG (gambar MCP). Read-only. |
| `teamwork_ui_dump` | Hirarki UI ter-parse (teks/deskripsi/klik + bounds + titik tengah). Read-only. |
| `teamwork_skills_list` / `teamwork_skill_get` | Registry skill user-level. |
| `teamwork_plugins_list` / `teamwork_plugin_get` | Plugin config + MCP server terdaftar + file plugin. |

## Semua agent, satu binary

MCP itu protokol universal: daftarkan binary yang sama di config tiap
agent. Snippet siap pakai ada di [`examples/`](examples/agents.md)
(OpenCode, Claude Code, Codex, Hermes, Antigravity CLI, dan pola generik
untuk omp/phi/agent MCP-stdio lain).

## Build

Butuh Rust (rustup). Windows:

```powershell
cd rust
cargo build --release
# bila toolchain MSVC-mu tak punya Windows SDK, pakai GNU + MinGW:
$env:RUSTFLAGS = "-C target-feature=+crt-static"
cargo +stable-x86_64-pc-windows-gnu build --release
```

Hasil: `rust/target/release/teamwork-mcp.exe` (statis, tanpa runtime).
Salin ke tempat stabil, misalnya `~/.opencode/teamwork/bin/`, lalu
daftarkan di config agent (lihat `examples/`).

Smoke test:

```powershell
powershell -ExecutionPolicy Bypass -File test\smoke-rust.ps1
```

## Environment variables

| Var | Fungsi |
|---|---|
| `TEAMWORK_HOME` | Folder state (default `~/.opencode/teamwork`) |
| `ADB` | Path adb bila bukan `adb` di PATH |
| `TEAMWORK_FREE_PKGS` | Package tambahan (koma) yang dianggap bebas |

## Lisensi

MIT
