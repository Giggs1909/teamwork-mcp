// Smoke test: spawn the server over stdio, initialize, list tools, call status.
import { spawn } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";

const serverPath = path.join(path.dirname(fileURLToPath(import.meta.url)), "..", "src", "server.mjs");
const proc = spawn(process.execPath, [serverPath], { stdio: ["pipe", "pipe", "inherit"] });

let buf = "";
const waiters = new Map();
proc.stdout.setEncoding("utf8");
proc.stdout.on("data", (chunk) => {
  buf += chunk;
  let i;
  while ((i = buf.indexOf("\n")) >= 0) {
    const line = buf.slice(0, i).trim();
    buf = buf.slice(i + 1);
    if (!line) continue;
    const msg = JSON.parse(line);
    if (msg.id !== undefined && waiters.has(msg.id)) {
      waiters.get(msg.id)(msg);
      waiters.delete(msg.id);
    }
  }
});
let nextId = 1;
function rpc(method, params) {
  const id = nextId++;
  return new Promise((resolve, reject) => {
    waiters.set(id, resolve);
    setTimeout(() => reject(new Error(`timeout menunggu ${method}`)), 30000);
    proc.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
  });
}
function notify(method) {
  proc.stdin.write(JSON.stringify({ jsonrpc: "2.0", method }) + "\n");
}

const init = await rpc("initialize", {
  protocolVersion: "2024-11-05",
  capabilities: {},
  clientInfo: { name: "smoke-test", version: "0" },
});
if (init.result?.serverInfo?.name !== "teamwork") throw new Error("serverInfo.name bukan teamwork");
notify("notifications/initialized");

const list = await rpc("tools/list", {});
const names = (list.result?.tools || []).map((t) => t.name);
for (const want of [
  "teamwork_status", "teamwork_peek", "teamwork_acquire", "teamwork_release", "teamwork_wait_free",
  "teamwork_tap", "teamwork_swipe", "teamwork_drag", "teamwork_keyevent", "teamwork_launch",
  "teamwork_screenshot", "teamwork_ui_dump",
  "teamwork_skills_list", "teamwork_skill_get", "teamwork_plugins_list", "teamwork_plugin_get",
]) {
  if (!names.includes(want)) throw new Error(`tool hilang: ${want}`);
}
console.log("tools:", names.join(", "));

const status = await rpc("tools/call", { name: "teamwork_status", arguments: { includeDevice: false } });
const text = status.result?.content?.[0]?.text || "";
const parsed = JSON.parse(text);
if (typeof parsed.mode !== "boolean" || !Array.isArray(parsed.holders)) {
  throw new Error("format teamwork_status tidak sesuai: " + text);
}
console.log("status ok:", JSON.stringify({ mode: parsed.mode, holders: parsed.holders }));

// Read-only registry calls (device-independent)
const skills = await rpc("tools/call", { name: "teamwork_skills_list", arguments: {} });
const skillsParsed = JSON.parse(skills.result?.content?.[0]?.text || "{}");
if (!Array.isArray(skillsParsed.skills)) throw new Error("format teamwork_skills_list tidak sesuai");
console.log("skills ok:", skillsParsed.count, "skill terpasang");

const plugins = await rpc("tools/call", { name: "teamwork_plugins_list", arguments: {} });
const pluginsParsed = JSON.parse(plugins.result?.content?.[0]?.text || "{}");
if (!Array.isArray(pluginsParsed.mcpServers) || !Array.isArray(pluginsParsed.pluginFiles)) {
  throw new Error("format teamwork_plugins_list tidak sesuai");
}
console.log("plugins ok:", JSON.stringify({ mcpServers: pluginsParsed.mcpServers, pluginFiles: pluginsParsed.pluginFiles.length }));

// Guard: tap tanpa device/lock yang sah harus ditolak terstruktur, bukan crash
const tap = await rpc("tools/call", { name: "teamwork_tap", arguments: { x: 1, y: 1, owner: "sesi-smoke" } });
const tapParsed = JSON.parse(tap.result?.content?.[0]?.text || "{}");
if (tapParsed.done === true) {
  console.log("tap ok (device terhubung & bebas): guard lolos");
} else if (tapParsed.refused === true) {
  console.log("tap refused ok:", tapParsed.reason);
} else {
  throw new Error("respons teamwork_tap tidak sesuai: " + JSON.stringify(tapParsed));
}

proc.stdin.end();
console.log("SMOKE OK");
process.exit(0);
