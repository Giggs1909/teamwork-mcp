# teamwork — MCP Server Giliran Perangkat untuk OpenCode

Satu HP Android dipakai bergantian oleh banyak sesi OpenCode. Masalahnya:
sesi yang selesai bekerja sering **tidak kembali ke home screen** —
aplikasinya (TikTok, Instagram, dll.) tertinggal di foreground. Sesi
berikutnya yang hanya melihat foreground akan mengira device masih sibuk
dan menunggu lama, padahal sesi sebelumnya sudah selesai.

Server MCP `teamwork` menyelesaikan itu: semua sesi mendapat tool yang
sama untuk (1) mengambil/melepas giliran lewat lock file bersama, dan
(2) **mengecek sendiri** apakah device benar-benar masih dipegang —
dengan empat sinyal sekaligus — sebelum mulai bekerja.

Tanpa dependensi. Node.js ≥ 18 saja. Transport stdio (JSON-RPC MCP).

## Cara kerja (yang dimaksud "auto tau")

```
Sesi B mau pakai HP
        │
        ▼
teamwork_peek / teamwork_wait_free
        │
        ├─ Ada holder lock? ──ya──► BUSY-HOLDER  (tunggu / acquire antri)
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

Sinyal yang dipakai:

| Sinyal | Sumber | Artinya |
|---|---|---|
| Holder lock | `~/.opencode/teamwork/locks/*.json` | Sesi lain memegang giliran secara eksplisit |
| Foreground | `dumpsys activity` → `topResumedActivity` | Aplikasi apa yang sedang di layar |
| Idle input | `dumpsys power` → `mLastUserActivityTime` vs `/proc/uptime` | Sentuhan & input suntikan sama-sama menggerakkannya; tidak bergerak lama = tidak ada yang mengendalikan |
| Driver proses | Proses host Windows (`screenrecord`, script record sesi lain) | Sesi lain sedang aktif menggerakkan HP dari PC ini |

Penting: heuristik idle bisa tertipu oleh **manusia yang sedang hadir**
(jeda menyentuh beberapa menit terlihat seperti idle). Karena itu skill
pendamping `device-turn` mewajibkan go-ahead eksplisit operator bila
operator sedang chatting/aktif — heuristik tidak pernah mengalahkan
instruksi manusia yang hadir.

## Tools

| Tool | Fungsi |
|---|---|
| `teamwork_status` | Mode teamwork, daftar holder per resource, snapshot device (foreground, idle, driver). Read-only. |
| `teamwork_peek` | Snapshot device + verdict: `free` / `free-idle` / `busy-holder` / `busy-active` / `busy-grace` / `no-device` beserta alasannya. Read-only. |
| `teamwork_acquire` | Ambil lock resource (default `device`), tunggu sampai bebas (default maks 900 dtk). TTL lock 15 menit, basi otomatis. |
| `teamwork_release` | Lepas lock milik sendiri. Untuk `device`, ikut mengirim HOME ke HP agar sesi berikutnya mulai dari home screen. |
| `teamwork_wait_free` | Blok sampai device bebas menurut sinyal-sinyal di atas, lalu return beserta bukti (`evidence`) poll terakhir. Read-only terhadap device (tidak pernah mengirim input). |

Format lock file sama persis dengan `cli.cjs` teamwork yang sudah ada
(`{resource, owner, since, ttl}` di `~/.opencode/teamwork/locks/`), jadi
MCP ini, CLI lama, dan skill `teamwork` bisa saling membaca state yang sama.

## Pasang (global, semua sesi)

Tambahkan ke konfigurasi global OpenCode (`~/.config/opencode/opencode.json`):

```json
{
  "mcp": {
    "teamwork": {
      "type": "local",
      "command": ["node", "/path/ke/teamwork-mcp/src/server.mjs"],
      "enabled": true
    }
  }
}
```

Contoh lengkap ada di [`examples/opencode.snippet.json`](examples/opencode.snippet.json).
Setelah itu **semua sesi baru** langsung punya tool `teamwork_*` — tidak
perlu lagi script penunggu per workspace. Sesi yang sedang berjalan perlu
di-restart/dibuat ulang untuk memuat MCP baru.

Variabel lingkungan (semua opsional):

- `TEAMWORK_HOME` — direktori state (default `~/.opencode/teamwork`)
- `ADB` — path binary adb (default `adb` dari PATH)
- `TEAMWORK_FREE_PKGS` — daftar package tambahan yang dianggap bebas, pisah koma

## Alur pakai yang dianjurkan untuk tiap sesi

1. `teamwork_status` — lihat mode, holder, dan keadaan device.
2. Bila perlu antrean eksplisit: `teamwork_acquire` device dengan nama
   sesi sebagai `owner`. Di mode teamwork (`mode: true`) langkah ini wajib.
3. Bila foreground sibuk: `teamwork_wait_free`. Sambil menunggu, kerjakan
   hal lain yang tidak menyentuh device — menunggu bukan berhenti.
4. Kerjakan tugas di device.
5. `teamwork_release` — lock lepas, HP kembali ke home screen.

## Pengembangan

```bash
npm test          # smoke test stdio: initialize → tools/list → teamwork_status
node src/server.mjs   # jalan manual (menunggu JSON-RPC di stdin)
```

Lisensi MIT.
