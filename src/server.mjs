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
const SERVER_VERSION = "1.0.0";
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
];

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
        send({
          jsonrpc: "2.0", id,
          result: { content: [{ type: "text", text: JSON.stringify(result, null, 2) }] },
        });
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
