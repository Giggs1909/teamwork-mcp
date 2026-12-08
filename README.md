# teamwork

![version](https://img.shields.io/badge/version-1.0.0-blue)
![license](https://img.shields.io/badge/license-MIT-green)
![language](https://img.shields.io/badge/engine-Rust-orange)
![protocol](https://img.shields.io/badge/MCP-stdio%20JSON--RPC-purple)

**MCP engine multi-agent untuk giliran device Android bersama** — antrean job FIFO, deteksi sesi-selesai, kontrol device terjaga, registry skill & plugin. Engine **Rust murni** (tanpa JavaScript), satu binary stdio untuk semua AI agent.

> 📖 Dokumentasi lengkap:
> 🇮🇩 [Bahasa Indonesia](README-ID.md) ·
> 🇬🇧 [English](README-EN.md)

Versi **dibekukan di 1.0.0** sampai dinyatakan stabil — perbaikan berikutnya tidak menaikkan nomor versi.

## Mulai cepat

```powershell
cd rust
cargo build --release
# daftarkan binary di config MCP agent-mu — snippet siap pakai di examples/
```

Snippet per agent (OpenCode, Claude Code, Codex, Hermes, Antigravity CLI, omp/phi/dll.): lihat [`examples/agents.md`](examples/agents.md).

Lisensi MIT — lihat [LICENSE](LICENSE).
