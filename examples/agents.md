# Pasang teamwork MCP di semua AI agent

Satu binary yang sama (`teamwork-mcp.exe`, transport stdio) untuk semua
agent. Bedanya cuma file config tempat binary itu didaftarkan.
Ganti path di bawah bila binary-mu di tempat lain.

| Agent | File config | Snippet |
|---|---|---|
| OpenCode (global) | `~/.config/opencode/opencode.json` | `opencode.snippet.json` |
| Claude Code | `~/.claude.json` (atau `claude mcp add`) | `claude-code.json` |
| Codex CLI | `~/.codex/config.toml` | `codex-config.toml` |
| Hermes Agent | `~/.hermes/config.yaml` | `hermes-config.yaml` |
| Antigravity CLI (`agy`) | `~/.gemini/config/mcp_config.json` | `antigravity-mcp_config.json` |
| Agent MCP-stdio lain (omp, phi/pi, dll.) | file config MCP agent itu | pola generik di bawah |

## Claude Code via CLI (tanpa edit JSON)

```powershell
claude mcp add -s user teamwork -- "C:\Users\Administrator\.opencode\teamwork\bin\teamwork-mcp.exe"
```

## Hermes via CLI

```powershell
hermes mcp add teamwork --command "C:\Users\Administrator\.opencode\teamwork\bin\teamwork-mcp.exe"
```

## Antigravity CLI via CLI

```powershell
agy mcp add teamwork "C:\Users\Administrator\.opencode\teamwork\bin\teamwork-mcp.exe"
```

## Pola generik (omp / phi / agent MCP lain)

Agent apa pun yang mendukung MCP stdio pada dasarnya butuh dua hal:

```json
{ "command": "<path ke teamwork-mcp.exe>", "args": [] }
```

Daftarkan dengan nama server `teamwork`. Di dalam sesi, agent cukup
memanggil tool-nya: `teamwork_enqueue` → `teamwork_wait_turn` →
bekerja → `teamwork_finish` (device langsung HOME).

## Environment variables (opsional)

| Var | Fungsi |
|---|---|
| `TEAMWORK_HOME` | Folder state (default `~/.opencode/teamwork`) — lock, antrean, mode |
| `ADB` | Path adb bila bukan `adb` di PATH |
| `TEAMWORK_FREE_PKGS` | Daftar package tambahan (pisah koma) yang dianggap bebas, mis. app catalog demo |
