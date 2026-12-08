#!/usr/bin/env node
// teamwork MCP server: shared turn queue + device-idle detection for
// OpenCode sessions sharing one Android phone (and other resources).
// Lock files are byte-compatible with ~/.opencode/teamwork/cli.cjs:
//   <teamwork-home>/state.json            { "mode": bool }
//   <teamwork-home>/locks/<resource>.json { resource, owner, since, ttl }
// Zero dependencies: Node >= 18, stdio transport, newline-delimited JSON-RPC.
import { execFile } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const SERVER_NAME = "teamwork";
const SERVER_VERSION = "1.1.0";
const PROTOCOL = "2024-11-05";
const TTL_MS = 900000;
const ROOT = process.env.TEAMWORK_HOME || path.join(os.homedir(), ".opencode", "teamwork");
const LOCK_DIR = path.join(ROOT, "locks");
const STATE_FILE = path.join(ROOT, "state.json");
const ADB = process.env.ADB || "adb";
const FREE_PKGS = new Set([
  "com.android.systemui",
  "com.transsion.launcher",
  "com.google.android.apps.nexuslauncher",
  "com.sec.android.app.launcher",
  "com.miui.home",
]);
// App-specific free foregrounds are added by callers via env if needed.
for (const p of (process.env.TEAMWORK_FREE_PKGS || "").split(",").map((s) => s.trim()).filter(Boolean)) {
  FREE_PKGS.add(p);
}

// ---------------------------------------------------------------- locks
const sanitize = (r) => String(r).replace(/[^a-zA-Z0-9._-]/g, "_");
const lockFile = (resource) => path.join(LOCK_DIR, sanitize(resource) + ".json");
const ensureDirs = () => fs.mkdirSync(LOCK_DIR, { recursive: true });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function readMode() {
  try {
    return JSON.parse(fs.readFileSync(STATE_FILE, "utf8")).mode === true;
  } catch {
    return false;
  }
}
function readLock(file) {
  try {
    const lock = JSON.parse(fs.readFileSync(file, "utf8"));
    if (!lock || typeof lock.since !== "number") return null;
    return lock;
  } catch {
    return null;
  }
}
function listLocks() {
  ensureDirs();
  const out = [];
  for (const name of fs.readdirSync(LOCK_DIR)) {
    if (!name.endsWith(".json")) continue;
    const file = path.join(LOCK_DIR, name);
    const lock = readLock(file);
    if (!lock) continue;
    const ttl = lock.ttl || TTL_MS;
    if (Date.now() - lock.since > ttl) {
      try { fs.rmSync(file, { force: true }); } catch {}
      continue;
    }
    out.push({
      resource: lock.resource,
      owner: lock.owner,
      ageSec: Math.round((Date.now() - lock.since) / 1000),
      expiresInSec: Math.max(0, Math.round((lock.since + ttl - Date.now()) / 1000)),
    });
  }
  return out;
}
async function acquireLock(resource, owner, waitSec) {
  ensureDirs();
  const file = lockFile(resource);
  const deadline = Date.now() + waitSec * 1000;
  const started = Date.now();
  for (;;) {
    try {
      const fd = fs.openSync(file, "wx");
      fs.writeSync(fd, JSON.stringify({ resource, owner, since: Date.now(), ttl: TTL_MS }));
      fs.closeSync(fd);
      return { acquired: true, resource, owner, waitedSec: Math.round((Date.now() - started) / 1000) };
    } catch (e) {
      if (e.code !== "EEXIST") throw e;
    }
    const lock = readLock(file);
    if (!lock || Date.now() - lock.since > (lock.ttl || TTL_MS)) {
      try { fs.rmSync(file, { force: true }); } catch {}
      continue;
    }
    if (Date.now() >= deadline) {
      return {
        acquired: false, resource, owner, waitedSec: Math.round((Date.now() - started) / 1000),
        holder: lock.owner, reason: "wait timeout; lock still held",
      };
    }
    await sleep(3000);
  }
}
async function releaseLock(resource, owner, force) {
  const file = lockFile(resource);
  const lock = readLock(file);
  if (!lock) return { released: false, alreadyFree: true, resource };
  if (!force && lock.owner !== owner) {
    return { released: false, resource, holder: lock.owner, error: "lock held by another owner; refusing to release" };
  }
  fs.rmSync(file, { force: true });
  const out = { released: true, resource, previousOwner: lock.owner, homeSent: false };
  if (resource === "device") {
    // A finished device turn leaves the phone on the home screen (best effort).
    try {
      await runAdb(["shell", "input", "keyevent", "KEYCODE_HOME"], 5000);
      out.homeSent = true;
    } catch (e) {
      out.homeError = String(e.message || e);
    }
  }
  return out;
}

// --------------------------------------------------------------- device
function runAdb(args, timeoutMs = 20000) {
  return new Promise((resolve, reject) => {
    execFile(ADB, args, { timeout: timeoutMs, windowsHide: true, shell: false }, (err, stdout) => {
      if (err) reject(err);
      else resolve(String(stdout || ""));
    });
  });
}
let fgState = { key: "", since: Date.now() };
function trackForeground(pkg, act) {
  const key = `${pkg}/${act}`;
  if (key !== fgState.key) fgState = { key, since: Date.now() };
  return Math.round((Date.now() - fgState.since) / 1000);
}
async function peekDevice() {
  const [fgRaw, powRaw, upRaw] = await Promise.all([
    runAdb(["shell", "dumpsys", "activity", "activities"]).catch(() => ""),
    runAdb(["shell", "dumpsys", "power"]).catch(() => ""),
    runAdb(["shell", "cat", "/proc/uptime"]).catch(() => ""),
  ]);
  let pkg = "?", act = "?";
  const lineIdx = fgRaw.indexOf("topResumedActivity");
  if (lineIdx >= 0) {
    const m = fgRaw.slice(lineIdx).match(/u0 ([^/\s]+)\/([^\s]+)/);
    if (m) { pkg = m[1]; act = m[2]; }
  }
  let idleSec = -1;
  const lm = powRaw.match(/mLastUserActivityTime\(excludingAttention\)=(\d+)/);
  const upSec = parseFloat(String(upRaw).trim().split(/\s+/)[0]);
  if (lm && Number.isFinite(upSec)) idleSec = Math.round(upSec - Number(lm[1]) / 1000);
  const stableSec = trackForeground(pkg, act);
  return { package: pkg, activity: act, idleSec, stableSec };
}
async function listDrivers() {
  if (process.platform !== "win32") return [];
  const script =
    "Get-CimInstance Win32_Process | Where-Object { $_.CommandLine -match 'screenrecord|record-human|record-catalog' -and $_.CommandLine -notmatch 'server\\.mjs|device-turn' } | Select-Object ProcessId, Name | ConvertTo-Json -Compress";
  try {
    const out = await new Promise((resolve, reject) => {
      execFile("powershell.exe", ["-NoProfile", "-Command", script],
        { timeout: 15000, windowsHide: true }, (err, stdout) => (err ? reject(err) : resolve(String(stdout || ""))));
    });
    const parsed = out.trim() ? JSON.parse(out) : [];
    return [].concat(parsed).map((d) => ({ pid: d.ProcessId, name: d.Name }));
  } catch {
    return [];
  }
}
function verdict(holders, device, drivers, idleFreeSec) {
  if (device.package === "?" && device.idleSec < 0) {
    return { verdict: "no-device", reason: "adb tidak terhubung ke device apa pun" };
  }
  if (holders.length) {
    return { verdict: "busy-holder", reason: `lock dipegang: ${holders.map((h) => `${h.resource} oleh ${h.owner}`).join(", ")}` };
  }
  if (FREE_PKGS.has(device.package)) {
    return { verdict: "free", reason: `foreground ${device.package} (launcher/systemui)` };
  }
  if (drivers.length) {
    return { verdict: "busy-active", reason: `proses driver sesi lain jalan: ${drivers.map((d) => d.name).join(", ")}` };
  }
  if (device.idleSec >= 0 && device.idleSec < 30) {
    return { verdict: "busy-active", reason: `input terakhir ${device.idleSec}s lalu (ada yang sedang menyentuh/mengirim)` };
  }
  if (device.idleSec >= idleFreeSec && device.stableSec >= 60) {
    return {
      verdict: "free-idle",
      reason: `sesi sebelumnya selesai: foreground tertinggal di ${device.package}, idle ${device.idleSec}s, stabil ${device.stableSec}s, tanpa holder/driver`,
    };
  }
  return {
    verdict: "busy-grace",
    reason: `menunggu jendela idle (idle ${device.idleSec}s/${idleFreeSec}s, stabil ${device.stableSec}s/60s)`,
  };
}
async function snapshot(idleFreeSec = 180) {
  const holders = listLocks();
  const device = await peekDevice().catch(() => ({ package: "?", activity: "?", idleSec: -1, stableSec: 0 }));
  const drivers = await listDrivers();
  const v = verdict(holders, device, drivers, idleFreeSec);
  return {
    mode: readMode(),
    holders,
    device: { foreground: device, otherDrivers: drivers },
    ...v,
  };
}

// ------------------------------------------------- skills & plugins
const SKILL_ROOTS = [
  path.join(os.homedir(), ".config", "opencode", "skills"),
  path.join(os.homedir(), ".agents", "skills"),
  path.join(process.cwd(), ".opencode", "skills"),
];
const PLUGIN_DIRS = [
  path.join(os.homedir(), ".config", "opencode", "plugins"),
  path.join(os.homedir(), ".opencode", "plugins"),
  path.join(process.cwd(), ".opencode", "plugins"),
];
function parseSkillFile(file) {
  const text = fs.readFileSync(file, "utf8");
  let name = "", description = "";
  const m = text.match(/^---\r?\n([\s\S]*?)\r?\n---/);
  if (m) {
    for (const line of m[1].split(/\r?\n/)) {
      const kv = line.match(/^([A-Za-z_-]+):\s*(.*)$/);
      if (!kv) continue;
      if (kv[1] === "name") name = kv[2].trim();
      else if (kv[1] === "description") description = kv[2].trim();
    }
  }
  return { name, description };
}
function listSkills() {
  const out = [];
  for (const root of [...new Set(SKILL_ROOTS)]) {
    if (!fs.existsSync(root)) continue;
    for (const entry of fs.readdirSync(root, { withFileTypes: true })) {
      if (entry.isDirectory()) {
        const file = path.join(root, entry.name, "SKILL.md");
        if (fs.existsSync(file)) {
          const meta = parseSkillFile(file);
          out.push({ id: entry.name, name: meta.name || entry.name, description: meta.description, path: file, root });
        }
      } else if (entry.isFile() && entry.name.endsWith(".md")) {
        const file = path.join(root, entry.name);
        const meta = parseSkillFile(file);
        out.push({ id: entry.name.replace(/\.md$/, ""), name: meta.name || entry.name, description: meta.description, path: file, root });
      }
    }
  }
  return out.sort((a, b) => a.id.localeCompare(b.id));
}
function getSkill(id) {
  const found = listSkills().find((s) => s.id === id || s.name === id);
  if (!found) throw new Error(`skill tidak ditemukan: ${id}`);
  const real = fs.realpathSync(found.path);
  const realRoot = fs.realpathSync(found.root);
  if (!real.startsWith(realRoot)) throw new Error("path skill di luar root yang diizinkan");
  const content = fs.readFileSync(real, "utf8").slice(0, 100000);
  return { id: found.id, name: found.name, description: found.description, path: real, content };
}
function listPlugins() {
  const cfgPath = path.join(os.homedir(), ".config", "opencode", "opencode.json");
  let cfg = {};
  try { cfg = JSON.parse(fs.readFileSync(cfgPath, "utf8")); } catch {}
  const configPlugins = Array.isArray(cfg.plugins)
    ? cfg.plugins.map((p) => (typeof p === "string" ? p : JSON.stringify(p)))
    : [];
  const mcpServers = [];
  if (cfg.mcp && typeof cfg.mcp === "object") {
    for (const [k, v] of Object.entries(cfg.mcp)) {
      if (k === "servers" && v && typeof v === "object") mcpServers.push(...Object.keys(v));
      else mcpServers.push(k);
    }
  }
  const pluginFiles = [];
  for (const dir of [...new Set(PLUGIN_DIRS)]) {
    if (!fs.existsSync(dir)) continue;
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      if (entry.isFile() && /\.(js|ts|mjs|json)$/.test(entry.name)) {
        pluginFiles.push({ name: entry.name, path: path.join(dir, entry.name) });
      }
    }
  }
  return { configPlugins, mcpServers, pluginFiles };
}
function getPlugin(name) {
  const listed = listPlugins();
  const file = listed.pluginFiles.find(
    (f) => f.name === name || f.name.replace(/\.[^.]+$/, "") === name
  );
  if (!file) {
    const inConfig = listed.configPlugins.filter((p) => p.includes(name));
    return { found: false, name, configEntries: inConfig, note: "tidak ada file plugin; hanya terdaftar di config" };
  }
  const real = fs.realpathSync(file.path);
  const content = fs.readFileSync(real, "utf8").slice(0, 100000);
  return { found: true, name: file.name, path: real, content };
}

// ---------------------------------------------------------- control guard
async function guardControl(owner, force) {
  const snap = await snapshot(180);
  const deviceHolder = snap.holders.find((h) => h.resource === "device");
  if (deviceHolder && owner && deviceHolder.owner === owner) {
    return { ok: true, mode: "owner-holder", evidence: snap };
  }
  if (force) return { ok: true, mode: "forced", evidence: snap };
  if (deviceHolder) {
    return { ok: false, refused: true, reason: `device dipegang ${deviceHolder.owner}`, evidence: snap };
  }
  if (snap.verdict === "no-device") {
    return { ok: false, refused: true, reason: "tidak ada device terhubung", evidence: snap };
  }
  if (snap.verdict === "busy-holder" || snap.verdict === "busy-active" || snap.verdict === "busy-grace") {
    return {
      ok: false, refused: true,
      reason: `device belum bebas (${snap.verdict}: ${snap.reason}). Ambil giliran via teamwork_acquire / tunggu teamwork_wait_free, atau force=true hanya atas perintah eksplisit operator.`,
      evidence: snap,
    };
  }
  return { ok: true, mode: snap.verdict, evidence: snap };
}
function runAdbBuffer(args, timeoutMs = 30000) {
  return new Promise((resolve, reject) => {
    execFile(ADB, args, { timeout: timeoutMs, windowsHide: true, encoding: "buffer", maxBuffer: 32 * 1024 * 1024 },
      (err, stdout) => (err ? reject(err) : resolve(stdout)));
  });
}
const KEYEVENTS = new Set(["BACK", "HOME", "ENTER", "APP_SWITCH", "MENU", "VOLUME_UP", "VOLUME_DOWN", "MUTE", "DEL", "FORWARD_DEL", "TAB", "ESCAPE", "SPACE"]);

// ---------------------------------------------------------------- tools
const TOOLS = [
  {
    name: "teamwork_status",
    description: "Status antrean teamwork (mode, holder per resource) plus snapshot device saat ini (foreground, idle, driver sesi lain). Read-only. Panggil pertama sebelum kerja bersama di device.",
    inputSchema: { type: "object", properties: { includeDevice: { type: "boolean", default: true } } },
  },
  {
    name: "teamwork_peek",
    description: "Intip device tanpa menyentuhnya: foreground, detik sejak input terakhir, dan verdict (free / free-idle / busy-holder / busy-active / busy-grace) beserta alasannya. Read-only.",
    inputSchema: { type: "object", properties: { idleFreeSec: { type: "number", default: 180 } } },
  },
  {
    name: "teamwork_acquire",
    description: "Ambil giliran resource (default device) dan tunggu sampai bebas. Kompatibel dengan lock file cli.cjs teamwork. Return acquired=false + holder bila waktu tunggu habis; jangan akali.",
    inputSchema: {
      type: "object",
      properties: {
        resource: { type: "string", default: "device" },
        owner: { type: "string", description: "Nama sesi/owner, mis. 'sesi video instaglass'" },
        waitSec: { type: "number", default: 900 },
      },
      required: ["owner"],
    },
  },
  {
    name: "teamwork_release",
    description: "Lepas giliran resource yang dipegang owner sendiri. Untuk resource device, ikut mengirim HOME ke HP supaya sesi berikutnya mulai dari home screen.",
    inputSchema: {
      type: "object",
      properties: {
        resource: { type: "string", default: "device" },
        owner: { type: "string" },
        force: { type: "boolean", default: false, description: "Hanya pakai atas perintah eksplisit user untuk melepas lock sesi lain." },
      },
      required: ["owner"],
    },
  },
  {
    name: "teamwork_wait_free",
    description: "Tunggu sampai device benar-benar bebas: tanpa holder, tanpa driver sesi lain, dan (foreground launcher ATAU idle >= idleFreeSec dengan foreground stabil). Mendeteksi sesi yang sudah selesai tapi aplikasinya tertinggal di foreground. Read-only terhadap device. Operator yang sedang hadir dan chatting mengalahkan heuristik ini - minta go-ahead eksplisit darinya.",
    inputSchema: {
      type: "object",
      properties: {
        timeoutSec: { type: "number", default: 600 },
        intervalSec: { type: "number", default: 15 },
        idleFreeSec: { type: "number", default: 180 },
      },
    },
  },
  {
    name: "teamwork_tap",
    description: "Tap di device. Terjaga: ditolak bila device dipegang sesi lain atau sedang aktif disentuh, kecuali owner adalah pemegang lock device atau force=true atas perintah eksplisit operator.",
    inputSchema: { type: "object", properties: { x: { type: "number" }, y: { type: "number" }, owner: { type: "string" }, force: { type: "boolean", default: false } }, required: ["x", "y", "owner"] },
  },
  {
    name: "teamwork_swipe",
    description: "Swipe/jari-menetap di device (input swipe). Guard sama seperti teamwork_tap.",
    inputSchema: { type: "object", properties: { x1: { type: "number" }, y1: { type: "number" }, x2: { type: "number" }, y2: { type: "number" }, durationMs: { type: "number", default: 600 }, owner: { type: "string" }, force: { type: "boolean", default: false } }, required: ["x1", "y1", "x2", "y2", "owner"] },
  },
  {
    name: "teamwork_drag",
    description: "Drag-and-drop di device (tahan, geser, lepas) untuk slider/thumb. Guard sama seperti teamwork_tap.",
    inputSchema: { type: "object", properties: { x1: { type: "number" }, y1: { type: "number" }, x2: { type: "number" }, y2: { type: "number" }, durationMs: { type: "number", default: 1200 }, owner: { type: "string" }, force: { type: "boolean", default: false } }, required: ["x1", "y1", "x2", "y2", "owner"] },
  },
  {
    name: "teamwork_keyevent",
    description: "Kirim keyevent (allowlist: BACK HOME ENTER APP_SWITCH MENU VOLUME_UP VOLUME_DOWN MUTE DEL TAB ESCAPE SPACE). Guard sama seperti teamwork_tap.",
    inputSchema: { type: "object", properties: { key: { type: "string" }, owner: { type: "string" }, force: { type: "boolean", default: false } }, required: ["key", "owner"] },
  },
  {
    name: "teamwork_launch",
    description: "Buka aplikasi di device (package wajib; activity opsional, bila kosong di-resolve ke launcher activity). Guard sama seperti teamwork_tap.",
    inputSchema: { type: "object", properties: { package: { type: "string" }, activity: { type: "string" }, owner: { type: "string" }, force: { type: "boolean", default: false } }, required: ["package", "owner"] },
  },
  {
    name: "teamwork_screenshot",
    description: "Screenshot device sebagai gambar PNG (read-only, tanpa guard). Hati-hati privasi: layar bisa berisi konten pribadi pemilik.",
    inputSchema: { type: "object", properties: {} },
  },
  {
    name: "teamwork_ui_dump",
    description: "UI hierarchy device yang sudah di-parse: node berteks/deskripsi/klik beserta bounds dan tengahnya. Read-only, tanpa guard. Cocok untuk memetakan koordinat sebelum tap.",
    inputSchema: { type: "object", properties: {} },
  },
  {
    name: "teamwork_skills_list",
    description: "Daftar semua skill user-level yang terpasang (dari ~/.config/opencode/skills, ~/.agents/skills, .opencode/skills workspace) beserta nama, deskripsi, dan path SKILL.md-nya.",
    inputSchema: { type: "object", properties: {} },
  },
  {
    name: "teamwork_skill_get",
    description: "Baca isi satu skill berdasarkan id folder atau nama di frontmatter. Dibatasi ke root skill yang dikenal (anti path traversal).",
    inputSchema: { type: "object", properties: { id: { type: "string" } }, required: ["id"] },
  },
  {
    name: "teamwork_plugins_list",
    description: "Daftar plugin OpenCode: entri config plugins, nama MCP server terdaftar di config global, dan file plugin di folder plugins user/workspace.",
    inputSchema: { type: "object", properties: {} },
  },
  {
    name: "teamwork_plugin_get",
    description: "Baca isi satu file plugin berdasarkan nama file (dengan/tanpa ekstensi).",
    inputSchema: { type: "object", properties: { name: { type: "string" } }, required: ["name"] },
  },
];

async function controlGate(args) {
  const g = await guardControl(args.owner ? String(args.owner) : undefined, args.force === true);
  if (!g.ok) return { refused: true, reason: g.reason, verdict: g.evidence?.verdict, evidence: g.evidence };
  return g;
}
function decodeXml(s) {
  return String(s || "")
    .replace(/&quot;/g, '"').replace(/&apos;/g, "'")
    .replace(/&lt;/g, "<").replace(/&gt;/g, ">")
    .replace(/&#(\d+);/g, (_, n) => String.fromCharCode(Number(n)))
    .replace(/&amp;/g, "&");
}

async function callTool(name, args = {}) {
  args = args || {};
  switch (name) {
    case "teamwork_status": {
      const holders = listLocks();
      const out = { mode: readMode(), holders, waiting: holders.length };
      if (args.includeDevice !== false) {
        const device = await peekDevice().catch(() => ({ package: "?", activity: "?", idleSec: -1, stableSec: 0 }));
        const drivers = await listDrivers();
        out.device = { foreground: device, otherDrivers: drivers };
        out.verdict = verdict(holders, device, drivers, 180);
      }
      return out;
    }
    case "teamwork_peek": {
      return await snapshot(Number(args.idleFreeSec ?? 180));
    }
    case "teamwork_acquire": {
      if (!args.owner) throw new Error("owner wajib diisi");
      return await acquireLock(args.resource || "device", String(args.owner), Number(args.waitSec ?? 900));
    }
    case "teamwork_release": {
      if (!args.owner) throw new Error("owner wajib diisi");
      return await releaseLock(args.resource || "device", String(args.owner), args.force === true);
    }
    case "teamwork_wait_free": {
      const timeoutSec = Number(args.timeoutSec ?? 600);
      const intervalSec = Number(args.intervalSec ?? 15);
      const idleFreeSec = Number(args.idleFreeSec ?? 180);
      const deadline = Date.now() + timeoutSec * 1000;
      let last = null;
      for (;;) {
        last = await snapshot(idleFreeSec);
        if (last.verdict === "free" || last.verdict === "free-idle") {
          return { free: true, reason: last.verdict.toUpperCase(), evidence: last };
        }
        if (Date.now() >= deadline) {
          return { free: false, reason: "TIMEOUT", evidence: last };
        }
        await sleep(Math.min(intervalSec * 1000, Math.max(1000, deadline - Date.now())));
      }
    }
    case "teamwork_tap": {
      const g = await controlGate(args);
      if (g.refused) return g;
      const out = await runAdb(["shell", "input", "tap", String(Math.round(Number(args.x))), String(Math.round(Number(args.y)))]);
      return { done: true, tool: name, guard: g.mode, output: out.trim().slice(0, 500) };
    }
    case "teamwork_swipe": {
      const g = await controlGate(args);
      if (g.refused) return g;
      const out = await runAdb(["shell", "input", "swipe",
        String(Math.round(Number(args.x1))), String(Math.round(Number(args.y1))),
        String(Math.round(Number(args.x2))), String(Math.round(Number(args.y2))),
        String(Math.round(Number(args.durationMs ?? 600)))]);
      return { done: true, tool: name, guard: g.mode, output: out.trim().slice(0, 500) };
    }
    case "teamwork_drag": {
      const g = await controlGate(args);
      if (g.refused) return g;
      const out = await runAdb(["shell", "input", "draganddrop",
        String(Math.round(Number(args.x1))), String(Math.round(Number(args.y1))),
        String(Math.round(Number(args.x2))), String(Math.round(Number(args.y2))),
        String(Math.round(Number(args.durationMs ?? 1200)))]);
      return { done: true, tool: name, guard: g.mode, output: out.trim().slice(0, 500) };
    }
    case "teamwork_keyevent": {
      const key = String(args.key || "").toUpperCase();
      if (!KEYEVENTS.has(key)) throw new Error(`keyevent di luar allowlist: ${args.key}`);
      const g = await controlGate(args);
      if (g.refused) return g;
      const out = await runAdb(["shell", "input", "keyevent", key]);
      return { done: true, tool: name, key, guard: g.mode, output: out.trim().slice(0, 500) };
    }
    case "teamwork_launch": {
      const g = await controlGate(args);
      if (g.refused) return g;
      const pkg = String(args.package);
      let comp = "";
      if (args.activity) {
        comp = String(args.activity).includes("/") ? String(args.activity) : `${pkg}/${args.activity}`;
      } else {
        const resolved = await runAdb(["shell", "cmd", "package", "resolve-activity", "--brief", pkg]).catch(() => "");
        const matches = [...resolved.matchAll(/([A-Za-z0-9_.]+\/[A-Za-z0-9_.$]+)/g)];
        if (matches.length) comp = matches[matches.length - 1][1];
      }
      let out;
      if (comp) {
        out = await runAdb(["shell", "am", "start", "-n", comp], 30000);
        return { done: true, tool: name, component: comp, guard: g.mode, output: out.trim().slice(0, 500) };
      }
      out = await runAdb(["shell", "monkey", "-p", pkg, "-c", "android.intent.category.LAUNCHER", "1"], 30000).catch((e) => String(e.message || e));
      return { done: true, tool: name, via: "monkey-fallback", guard: g.mode, output: out.trim().slice(0, 500) };
    }
    case "teamwork_screenshot": {
      const buf = await runAdbBuffer(["exec-out", "screencap", "-p"]);
      if (!buf || buf.length === 0) throw new Error("screenshot kosong (device tidak terhubung?)");
      return {
        __mcpContent: [{ type: "image", data: buf.toString("base64"), mimeType: "image/png" }],
        bytes: buf.length,
      };
    }
    case "teamwork_ui_dump": {
      const remote = `/sdcard/teamwork-ui-${process.pid}.xml`;
      await runAdb(["shell", "uiautomator", "dump", remote], 30000);
      let xml = "";
      try { xml = await runAdb(["shell", "cat", remote]); } finally {
        runAdb(["shell", "rm", "-f", remote]).catch(() => {});
      }
      const nodes = [];
      for (const m of xml.matchAll(/<node[^>]*>/g)) {
        const tag = m[0];
        const attr = (k) => { const mm = tag.match(new RegExp(`${k}="([^"]*)"`)); return mm ? decodeXml(mm[1]) : ""; };
        const text = attr("text"), desc = attr("content-desc");
        const clickable = attr("clickable") === "true";
        if (!text && !desc && !clickable) continue;
        const bm = tag.match(/bounds="\[(\d+),(\d+)\]\[(\d+),(\d+)\]"/);
        const b = bm ? { x1: +bm[1], y1: +bm[2], x2: +bm[3], y2: +bm[4] } : null;
        nodes.push({
          text, desc, clickable, class: attr("class"),
          bounds: b ? { ...b, cx: Math.round((b.x1 + b.x2) / 2), cy: Math.round((b.y1 + b.y2) / 2) } : null,
        });
        if (nodes.length >= 300) break;
      }
      return { count: nodes.length, nodes };
    }
    case "teamwork_skills_list": {
      const skills = listSkills();
      return { count: skills.length, skills };
    }
    case "teamwork_skill_get": {
      if (!args.id) throw new Error("id wajib diisi");
      return getSkill(String(args.id));
    }
    case "teamwork_plugins_list": {
      return listPlugins();
    }
    case "teamwork_plugin_get": {
      if (!args.name) throw new Error("name wajib diisi");
      return getPlugin(String(args.name));
    }
    default:
      throw new Error(`tool tidak dikenal: ${name}`);
  }
}

// ------------------------------------------------------------ transport
let buffer = "";
let pending = 0;
let stdinEnded = false;
process.stdin.setEncoding("utf8");
process.stdin.on("data", async (chunk) => {
  buffer += chunk;
  let idx;
  while ((idx = buffer.indexOf("\n")) >= 0) {
    const line = buffer.slice(0, idx).trim();
    buffer = buffer.slice(idx + 1);
    if (!line) continue;
    let msg;
    try { msg = JSON.parse(line); } catch { continue; }
    pending++;
    try { await handle(msg); } finally { pending--; }
  }
});
function send(obj) {
  process.stdout.write(JSON.stringify(obj) + "\n");
}
async function handle(msg) {
  const { id, method, params } = msg;
  const isNotification = id === undefined || id === null;
  try {
    if (method === "initialize") {
      send({
        jsonrpc: "2.0", id,
        result: {
          protocolVersion: PROTOCOL,
          capabilities: { tools: {} },
          serverInfo: { name: SERVER_NAME, version: SERVER_VERSION },
        },
      });
    } else if (method === "ping") {
      if (!isNotification) send({ jsonrpc: "2.0", id, result: {} });
    } else if (method === "tools/list") {
      send({ jsonrpc: "2.0", id, result: { tools: TOOLS } });
    } else if (method === "tools/call") {
      const name = params?.name;
      const args = params?.arguments || {};
      try {
        const result = await callTool(name, args);
        const content = result?.__mcpContent || [{ type: "text", text: JSON.stringify(result, null, 2) }];
        send({ jsonrpc: "2.0", id, result: { content } });
      } catch (e) {
        send({
          jsonrpc: "2.0", id,
          result: { content: [{ type: "text", text: String(e.message || e) }], isError: true },
        });
      }
    } else if (!isNotification) {
      send({ jsonrpc: "2.0", id, error: { code: -32601, message: `method tidak didukung: ${method}` } });
    }
  } catch (e) {
    if (!isNotification) {
      send({ jsonrpc: "2.0", id, error: { code: -32603, message: String(e.message || e) } });
    }
  }
}
process.stdin.on("end", () => { stdinEnded = true; });
setInterval(() => { if (stdinEnded && pending === 0) process.exit(0); }, 100).unref();
