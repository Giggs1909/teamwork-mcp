---
name: device-turn
description: One shared Android device, many AI sessions (OpenCode, Claude Code, Codex, Hermes, Antigravity, dll). Locks are ALWAYS ON — not tied to any mode toggle. Use before any device action (tap, swipe, drag, keyevent, launch, screenshot, ui_dump, adb), when the foreground is another app, when the user says giliran, antre, jangan rebutan, tunggu bukan berhenti, or another session may be controlling the phone.
---

# Device Turn — always-on, semua sesi

Satu HP dipakai banyak sesi AI sekaligus. Aturannya keras: **satu device,
satu pemilik pada satu waktu**. Tidak ada mode yang perlu dinyalakan.
Sesi yang memegang device memblokir semua sesi lain — sekarang maupun
sesi yang baru lahir nanti.

## Mulai kerja device (satu langkah)

```
teamwork_turn { owner: "<id sesi unik>", agent: "opencode|claude-code|codex|hermes|antigravity", job: "<singkat>" }
```

Ini memasukkanmu ke antrean, menunggu giliran, lalu mengunci device atas
namamu. Kalau device bebas, langsung dapat dalam hitungan detik. Kalau
sesi lain memegang, ia menunggu sampai giliranmu.

Alternatif manual: `teamwork_enqueue` → `teamwork_wait_turn(ticket)`.
`teamwork_acquire` hanya untuk satu resource tanpa antrean.

## Selama memegang

- Kendalikan device HANYA lewat `teamwork_tap`, `teamwork_swipe`,
  `teamwork_drag`, `teamwork_keyevent`, `teamwork_launch`,
  `teamwork_screenshot`, `teamwork_ui_dump`. Semuanya wajib `owner`.
- **Jangan pakai adb mentah** saat sesi lain memegang device — guard MCP
  tidak bisa menghentikan shell, jadi ini bagian yang harus kamu patuhi.
- Lock diperpanjang otomatis tiap tool dipakai (heartbeat). TTL 15 menit;
  lock milik proses yang mati diambil alih setelah 3 menit.
- Intip tanpa menyentuh: `teamwork_peek { compact: true }`.
  Antrean: `teamwork_queue_status { compact: true }`.

## Selesai

```
teamwork_finish { owner: "<id sesi>" }
```

Melepas lock, menghapus tiket antreanmu, dan mengirim HOME supaya sesi
berikutnya mulai dari home screen — bukan dari aplikasi yang kamu
tinggalkan. Jangan pernah biarkan app-mu nangkring di foreground.

## Yang otomatis ditolak

Tool kontrol menolak dengan `refused: true` bila:
- device dipegang sesi lain (`device dipegang <owner> — semua sesi lain wajib menunggu`),
- ada sesi lebih dulu mengantre,
- device sedang disentuh manusia (`busy-active`) atau belum stabil,
- device tidak terhubung.

Kalau device bebas, tool pertama otomatis mengambil lock untukmu, jadi
sesi lain langsung menunggu. `force: true` hanya atas perintah eksplisit
operator.

## Kalau MCP teamwork tidak tersedia

Pakai skrip waiter di root proyek (read-only, tidak menyerobot):

```powershell
powershell -ExecutionPolicy Bypass -File .\device-turn.ps1
```

Verifikasi manual: `dumpsys activity activities` (foreground) dan
`dumpsys power` (`lastUserActivityTime` vs `/proc/uptime`). Foreground
launcher/systemui = bebas. Foreground app lain yang stabil ≥ 60s dan idle
≥ 180s = sesi sebelumnya selesai, aman lanjut.

Kalau operator manusia sedang ada dan mengobrol, izin eksplisitnya
mengalahkan semua heuristik — orang bisa diam lama di antara sentuhan.
Ragu = tanya, jangan serobot.
