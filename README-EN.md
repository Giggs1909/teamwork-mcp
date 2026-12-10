# teamwork

![version](https://img.shields.io/badge/version-1.0.0-blue)
![license](https://img.shields.io/badge/license-MIT-green)
![language](https://img.shields.io/badge/engine-Rust-orange)
![protocol](https://img.shields.io/badge/MCP-stdio%20JSON--RPC-purple)

**Multi-agent MCP engine for shared Android device turns** — FIFO job queue, finished-session detection, guarded device control, skill & plugin registries. One stdio binary for every AI agent (OpenCode, Claude Code, Codex, Hermes, Antigravity CLI, omp, phi, etc.).

> 🇮🇩 Versi Bahasa Indonesia: [README-ID.md](README-ID.md)

## Contents

- [Problem solved](#problem-solved)
- [Architecture](#architecture)
- [How the verdict works](#how-the-verdict-works)
- [Multi-agent workflow](#multi-agent-workflow)
- [Tools](#tools)
- [Compact mode (token saving)](#compact-mode-token-saving)
- [Configuration](#configuration)
- [Per-agent installation](#per-agent-installation)
- [Build](#build)
- [Testing](#testing)
- [Troubleshooting](#troubleshooting)
- [Security & privacy](#security--privacy)
- [Changelog](#changelog)
- [License](#license)

## Problem solved

One Android phone is shared by many sessions from many AI agents; each session may have many jobs, but the goal is one: the same device. Three classic failures keep recurring:

1. **Sessions fighting** — two agents send input alternately; taps land in the wrong app.
2. **Finished but left behind** — an agent finishes its work, its app (TikTok, Instagram, etc.) stays in the foreground. The next session assumes the device is busy and waits forever.
3. **Nobody knows who is queuing** — without a queue, a late session can overtake or collide with the session currently working.

`teamwork` answers all three: a fair FIFO job queue, automatic detection of "done but left on screen", automatic HOME on finish, and device control that refuses automatically when the device is not yours.

## Architecture

```
 ┌──────────────────────────────┐        stdio JSON-RPC (MCP)
 │ AI agent (any session)       │ ───────────────────────────┐
 │ OpenCode · Claude Code ·     │                            ▼
 │ Codex · Hermes · Antigravity │              ┌─────────────────────────┐
 └──────────────────────────────┘              │ teamwork-mcp (Rust      │
         ▲                                     │ 22 tools)               │
         │ tools/call                          └────┬───────────┬────────┘
         └──────────────────────────────────────────┘           │
                                            ┌───────────────────┴───────────────────┐
                                            ▼                                       ▼
                              ~/.opencode/teamwork/                    adb (PATH / $ADB)
                              ├─ locks/<resource>.json  (15 min TTL)   ├─ dumpsys activity/power
                              ├─ queue.json             (FIFO, 30 min) ├─ input tap/swipe/keyevent
                              ├─ .fg-state.json         (fg stability) ├─ screencap / uiautomator
                              └─ state.json             (legacy, ignored)  └─ am start / monkey
```

Key design decisions:

- **One binary, every agent.** MCP is a universal protocol; the only per-agent difference is the config file where the binary is registered (see [Per-agent installation](#per-agent-installation)).
- **State on disk, not in the process.** Locks, queue, and foreground-stability notes are written to `~/.opencode/teamwork/` with names and formats compatible with OpenCode's built-in `cli.cjs` — the built-in CLI and the Rust server can be used interchangeably and see each other.
- **Fast operations sequential, waiting operations parallel.** Normal requests are handled in order on the reader thread (tool ordering is guaranteed: `enqueue` then `queue_status` is always consistent). Only long-blocking calls (`wait_free`, `wait_turn`, long `acquire`) run on their own threads so other calls stay responsive.
- **Polling inside the server, not the LLM.** A session calls one wait tool; the server monitors the device. No LLM tokens are burned on a checking loop.
- **Persistent foreground stability.** The note "this foreground has not changed since…" is stored in `.fg-state.json` and adopted by the next server process. A new session from any agent no longer repeats a 60-second `busy-grace` from zero.

## How the verdict works

`teamwork_peek` assesses the device with five signals at once:

| Signal | Source | Meaning |
|---|---|---|
| Lock holder | `locks/*.json` (active ones; >15 min = stale, ignored) | Another session explicitly holds the turn |
| Job queue | `queue.json` | FIFO tickets currently waiting |
| Driver processes | Host processes (`screenrecord`, other sessions' record scripts) | Another session is actively driving the phone from this PC |
| Input idle | `dumpsys power` → `mLastUserActivityTime(excludingAttention)` vs `/proc/uptime` | Touches and injected input both move it; long stillness = nobody is driving |
| Foreground | `dumpsys activity` → `topResumedActivity` + stability note | The app on screen & how long it has been unchanged |

Resulting verdicts:

| Verdict | Condition | Meaning |
|---|---|---|
| `free` | Foreground is launcher/home. The home package is resolved in layers: `cmd package resolve-activity` → `cmd shortcut get-default-launcher` → `pm resolve-activity` (60s cache), plus an activity-name heuristic (`launcher`/`home`/`.Home`), so built-in and third-party launchers (Lawnchair/Niagara etc.) read as `free` | Device is free |
| `free-idle` | Stable ≥60s **and** idle ≥180s **and** no holder/driver | Previous session finished, its app was left behind |
| `busy-holder` | An active lock holder exists | Wait / queue |
| `busy-active` | Another driver exists, or input <30s ago | Someone is touching it right now |
| `busy-grace` | No free condition met yet | Waiting for the idle window |
| `no-device` | adb does not answer | Device is not connected |

> **Note for human operators:** a pause of a few minutes between touches can look like idle. The verdict therefore never overrides a present human — if the operator says "go ahead, the phone is yours", the session may proceed even while the verdict is busy (see `force`).

## Multi-agent workflow

```
1. teamwork_turn {owner, agent, job}        → queue + wait + auto-lock
2. teamwork_tap / swipe / launch / dump     → guard-checked (see below)
3. teamwork_finish {owner}                  → release lock + leave queue
                                              + HOME on the device
```

Manual variant: `teamwork_enqueue` → `teamwork_wait_turn {ticket}` → work → `teamwork_finish`.
Queue-free variant: `teamwork_acquire` → work → `teamwork_release`.
Both respect the queue — while another ticket is ahead of you for the same resource, they wait.

**Control guard — ALWAYS ON, not a mode.** Control tools (`tap`, `swipe`, `drag`, `keyevent`, `launch`, `screenshot`, `ui_dump`) only run when one of these holds: you already hold the `device` lock, the device is provably free by verdict (the guard then auto-locks it for you), or `force=true`. Otherwise the call is **refused with evidence** (verdict + snapshot, holder and queue-ahead included) and `next: teamwork_turn` — it never silently touches someone else's screen. `force` is an operator override; use it only on explicit human instruction.

## Tools

| Tool | Function | Nature |
|---|---|---|
| `teamwork_status` | Holders, queue, device snapshot | read-only |
| `teamwork_peek` | Device verdict + reason + queue | read-only |
| `teamwork_acquire` | Take a turn directly (queues if needed) | mutation |
| `teamwork_release` | Release turn; device goes HOME (default) | mutation |
| `teamwork_finish` | Release lock + leave queue + HOME in one call | mutation |
| `teamwork_wait_free` | Block until the device is free | read-only |
| `teamwork_enqueue` | Join the FIFO queue, get a ticket | mutation |
| `teamwork_wait_turn` | Wait for your turn; lock taken automatically | mutation |
| `teamwork_turn` | One step: queue + wait + auto-lock | mutation |
| `teamwork_queue_status` | Position, owner, agent, job, wait time per ticket | read-only |
| `teamwork_dequeue` | Leave the queue (by ticket/owner) | mutation |
| `teamwork_tap` | Tap (x,y) | guard-controlled |
| `teamwork_swipe` | Swipe | guard-controlled |
| `teamwork_drag` | Drag-and-drop (slider/thumb) | guard-controlled |
| `teamwork_keyevent` | Allowlisted BACK/HOME/ENTER/etc. | guard-controlled |
| `teamwork_launch` | Launch an app by package (+optional activity) | guard-controlled |
| `teamwork_screenshot` | PNG screenshot (MCP image) | guard-controlled |
| `teamwork_ui_dump` | Parsed UI hierarchy + bounds + center points | guard-controlled |
| `teamwork_skills_list` | All installed user-level skills | read-only |
| `teamwork_skill_get` | One skill's content (known roots only, max 100k chars) | read-only |
| `teamwork_plugins_list` | Config plugins + registered MCP servers + plugin files | read-only |
| `teamwork_plugin_get` | One plugin file's content | read-only |

## Compact mode (token saving)

Verbose tools (`teamwork_peek`, `teamwork_status`, `teamwork_wait_free`, `teamwork_wait_turn`, `teamwork_queue_status`, `teamwork_skills_list`) accept `compact: true` for terse replies: verdict + foreground + idle + stability + owners only, no full snapshot, slim queue entries, and `skills_list` returns id+name only. Set env `TEAMWORK_COMPACT=1` in your agent's MCP configuration to make this the default for every tool — including guard-refusal evidence. Measured in the smoke test: peek 178 vs 281 characters; on `skills_list` (116 skills) the saving is many-fold because long descriptions are never sent.

### Token-saving recommendations

- Set `TEAMWORK_COMPACT=1` once in your agent's config — do not resend `compact: true` on every call.
- Prefer `teamwork_turn` (one call: queue + wait + lock) over `enqueue` then `wait_turn` (two calls).
- One `teamwork_peek` is enough before you start; never poll in a loop — let `teamwork_turn`/`teamwork_wait_free` block until the device is actually free.
- Call `teamwork_ui_dump` only when you need coordinates, then tap directly; call `teamwork_screenshot` only when you must see the screen.
- Always close with `teamwork_finish` instead of letting the lock run out its 15-minute TTL.

## Configuration

| Variable | Default | Function |
|---|---|---|
| `TEAMWORK_HOME` | `~/.opencode/teamwork` | State folder: locks, queue, foreground note |
| `ADB` | `adb` (from PATH) | adb binary path when not on PATH |
| `TEAMWORK_FREE_PKGS` | — | Extra packages (comma-separated) treated as free, e.g. a demo catalog app |
| `TEAMWORK_COMPACT` | off | When set, all verbose replies are terse (token saving) — see [Compact mode](#compact-mode-token-saving) |
| `TEAMWORK_LOG` | off | When set, diagnostic logs go to stderr (stdout stays pure JSON-RPC) |

Built-in thresholds (hardcoded, deliberately conservative):

| Threshold | Value | Context |
|---|---|---|
| Lock TTL | 15 minutes | Same as `cli.cjs`; acquire takes over stale locks |
| Ticket TTL | 30 minutes | Older tickets are dropped silently when the queue is read |
| `busy-active` | input <30s ago | Someone is touching the device |
| Foreground stability | ≥60s | `free-idle` requirement |
| Free idle | ≥180s (`idleFreeSec`) | `free-idle` requirement; overridable per call |

## Per-agent installation

Copy the built binary (see [Build](#build)) to a stable location, then register it with a snippet from [`examples/`](examples/agents.md):

| Agent | Config file | Snippet |
|---|---|---|
| OpenCode (global) | `~/.config/opencode/opencode.json` | `examples/opencode.snippet.json` |
| Claude Code | `~/.claude.json` or `claude mcp add -s user teamwork -- <binary-path>` | `examples/claude-code.json` |
| Codex CLI | `~/.codex/config.toml` | `examples/codex-config.toml` |
| Hermes Agent | `~/.hermes/config.yaml` → `mcp_servers` | `examples/hermes-config.yaml` |
| Antigravity CLI (`agy`) | `~/.gemini/config/mcp_config.json` or `agy mcp add teamwork <binary-path>` | `examples/antigravity-mcp_config.json` |
| Other MCP-stdio agents (omp, phi, etc.) | that agent's MCP config | generic pattern: `{"command": "<binary-path>", "args": []}` |

## Build

Prerequisite: [Rust](https://rustup.rs) (rustup; the minimal profile is enough — add the `rustfmt` component for formatting).

```powershell
cd rust
cargo build --release
```

Output: `rust/target/release/teamwork-mcp[.exe]` — fully static (Windows/GNU: add `-C target-feature=+crt-static`), no runtime dependencies.

**Windows without the Windows SDK:** the MSVC toolchain needs the Windows SDK installed. If you only have VS Build Tools without the SDK, use the GNU toolchain + MinGW (e.g. WinLibs):

```powershell
$env:RUSTFLAGS = "-C target-feature=+crt-static"
cargo +stable-x86_64-pc-windows-gnu build --release
```

## Testing

```powershell
# official smoke test (version, 22 tools, registries, isolated enqueue/dequeue)
powershell -ExecutionPolicy Bypass -File test\smoke-rust.ps1

# with a binary at another path:
$env:TEAMWORK_BIN = "C:\path\teamwork-mcp.exe"
powershell -ExecutionPolicy Bypass -File test\smoke-rust.ps1
```

The smoke test points state at a temp folder (`TEAMWORK_HOME` override) so your real queue & locks are never touched.

Multi-process queue concurrency test (5 servers enqueueing at once, zero tickets may be lost):

```powershell
powershell -ExecutionPolicy Bypass -File test\queue-concurrency.ps1
```

## Troubleshooting

- **`no-device`** — adb cannot find a device. Check `adb devices`, or set `ADB` to your adb path (e.g. from `winget install Google.PlatformTools`).
- **`busy-grace` despite long idle** — foreground stability has not reached 60s *according to the note*. The note persists across processes (`.fg-state.json`); a single 60-second wait the very first time is normal.
- **Another session "invisible"** — locks are a voluntary protocol: a session using raw adb without `acquire` leaves no holder. The idle-input and driver-process signals still catch its activity instead.
- **Leftover `queue.lock`** — a stale queue-lock file (>5s) is stolen automatically by the next waiter; no manual cleanup needed.
- **Slow peek** — peek runs three parallel `dumpsys` calls with an 8s timeout each; the driver-process list is cached for 3s. Beyond that, slowness almost always comes from adb/the device itself.

## Security & privacy

- **No network.** The server only talks to localhost (stdio) and to the device via adb. No telemetry, no update checks.
- **`teamwork_screenshot` and `teamwork_ui_dump` are guard-checked** — they need `owner` (or a provably free device, which the guard then locks for you). Their content is still the device owner's screen and private app data: treat it as sensitive, never forward it to third parties, and never quote private content (messages, social feeds) in replies.
- **`force=true`** on control tools bypasses every turn check. It is an operator override, not a session shortcut.
- The skill/plugin registries only read files inside known roots (`~/.config/opencode/skills`, `~/.agents/skills`, `.opencode/skills`, equivalent plugin folders) with `realpath` containment checks, capped at 100k characters per read.

## Changelog

### 1.0.0 — frozen until stable

The version is **frozen at 1.0.0**: subsequent stability fixes will not bump the version number until the release is declared stable. (The 2.x/3.0.0 numbers from early development iterations were pulled back to 1.0.0; git history is intact.)

- **Device rights no longer hang (livelock fix)**: the front-of-queue ticket can now also lock the device on a calm `busy-grace` verdict — idle ≥ 30 s and foreground stable ≥ 60 s. Previously the lock could only be taken on `free`/`free-idle`, so any app left in the foreground (including the session's own target app) that gets touched periodically could leave the front ticket waiting forever. `busy-active` (device recently touched / another session's driver running) and `no-device` stay blocked (fail-closed).

State of 1.0.0:

- **Pure Rust engine** (the JavaScript implementation was removed from the repo; the last JS code remains in git history) — one static stdio binary, no runtime.
- **Locks are ALWAYS ON** — the guard no longer reads the old mode flag. While one session holds `device`, every other session (including ones opened later) is refused and must queue; a provably free device is auto-locked for the caller. `force` stays an operator override.
- One-step `teamwork_turn` (queue + wait + auto-lock), and `screenshot`/`ui_dump` are now guard-checked too.
- Heartbeat + dead-owner takeover: the lock heartbeat is refreshed on every guarded call; a lock left by a dead process is taken over after 180s, short-lived CLI locks stay safe for 3 minutes, normal TTL is 15 minutes.
- Multi-agent FIFO job queue (`enqueue`/`wait_turn`/`queue_status`/`dequeue`), `teamwork_finish` (release lock + queue + HOME), stale locks never block, `acquire` respects the queue.
- `free-idle` detection (finished session left on screen) with foreground stability persisted across processes.
- Fail-safe launcher detection: the home package is resolved in layers (`cmd package resolve-activity` → `cmd shortcut get-default-launcher` → `pm resolve-activity`, 60s cache) plus an activity-name heuristic (`launcher`/`home`/`.Home`), so built-in and third-party launchers read as `free` immediately instead of waiting out the 60s stability window.
- Two-track transport: sequential fast path + threaded waits; panics answered with `-32603`, malformed JSON with `-32700`; every adb/driver call time-bounded (peek 8s, drivers 3s + cache).
- Token-saving compact mode (`compact` per call / env `TEAMWORK_COMPACT=1`), plus skill/plugin registries and guard-checked device control.
- Atomic state writes with per-process/thread unique temp names; per-call unique UI-dump temp files; the queue lock now waits until acquired (stale files are stolen automatically) — it never proceeds unlocked.

The state layout (locks/queue) has not changed since the beginning — existing data remains readable.

## License

MIT — see [LICENSE](LICENSE).
