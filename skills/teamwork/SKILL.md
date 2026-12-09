---
name: Teamwork
description: Shared devices, terminals, builds, or files across many AI sessions (OpenCode, Claude Code, Codex, Hermes, Antigravity, dll). Locks are ALWAYS ON — no mode toggle. Use before touching a phone over adb, a shared emulator, a build directory, or any resource another session may be using, and whenever the user says teamwork, giliran, antre, jangan rebutan, or another session is working.
---

# Teamwork

Satu mesin, banyak sesi AI. Apa pun yang dipakai bersama — HP, emulator,
terminal, folder build — harus antre. Aturannya selalu aktif; tidak ada
mode yang perlu dinyalakan dulu.

## Ambil giliran

Satu nama resource per hal yang dipakai bersama:

- `device` — HP USB, adb, emulator, uiautomator, screenshot.
- `repo:<path>` — checkout yang mungkin diedit/dibangun sesi lain.
- `build` — build server atau build panjang.

Cara utama (MCP teamwork, satu langkah):

```
teamwork_turn { owner: "<id sesi>", agent: "<opencode|claude-code|codex|hermes|antigravity>", job: "<singkat>" }
```

Untuk resource non-device, sebut `resource: "build"` atau `repo:<path>`;
tool kontrol device otomatis memakai `device`.

Fallback CLI bila MCP tidak tersedia:

```powershell
node "C:\Users\Administrator\.opencode\teamwork\cli.cjs" acquire device --owner "sesi streak" --wait 900
```

- `0` — punyamu. Kerjakan sekarang.
- `3` — waktu tunggu habis. Berhenti dan beri tahu user siapa yang
  memegang. Jangan akali lock, jangan retry berulang tanpa bertanya.
- Lock hidup 15 menit, diperpanjang otomatis selama tool dipakai.
  Lock milik proses yang mati diambil alih setelah 3 menit.

## Selesai

```powershell
node "C:\Users\Administrator\.opencode\teamwork\cli.cjs" release device --owner "sesi streak"
```

Atau lewat MCP: `teamwork_finish { owner }` — melepas lock, menghapus
tiket antrean, dan mengirim HOME ke HP supaya sesi berikutnya mulai bersih.

Beberapa resource: ambil berurutan (device, lalu repo, lalu build) supaya
tidak deadlock; lepas dengan urutan terbalik.

## Aturan

- Jangan pernah menjalankan adb, build, atau menulis ke checkout bersama
  sementara sesi lain memegang resource itu.
- Kendalikan device hanya lewat tool MCP terjaga (`teamwork_tap`,
  `teamwork_swipe`, `teamwork_drag`, `teamwork_keyevent`,
  `teamwork_launch`, `teamwork_screenshot`, `teamwork_ui_dump`) — semuanya
  butuh `owner` dan menolak bila giliran bukan milikmu.
- Sambil menunggu, kerjakan hal lain yang tidak menyentuh resource itu.
  Kalau tidak ada, tunggu dan laporkan pemegangnya.
- Jangan melepas lock milik owner lain kecuali user memintanya eksplisit.
- Lock basi dibersihkan otomatis; jangan hapus file lock manual.
- Laporkan giliran di balasanmu: apa yang diambil, ditunggu, dan dilepas.
