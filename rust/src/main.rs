// teamwork MCP engine v1.0.0 (dibekukan sampai stabil) — Rust murni, satu binary stdio untuk semua AI agent.
// Fitur: antrean giliran device (lock file kompatibel cli.cjs + antrean job FIFO),
// deteksi sesi selesai yang tertinggal di foreground (free-idle), HOME otomatis
// saat selesai, kontrol device terjaga, registry skills & plugins.
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SERVER_NAME: &str = "teamwork";
const SERVER_VERSION: &str = "1.0.0";
const PROTOCOL_DEFAULT: &str = "2024-11-05";
const LOCK_TTL_MS: u64 = 900_000;
/// lock pemilik yang prosesnya mati baru diambil alih setelah tenggang ini,
/// supaya pemakaian CLI satu-proses tidak kehilangan giliran seketika.
const DEAD_GRACE_MS: u64 = 180_000;
const TICKET_TTL_MS: u64 = 30 * 60 * 1000;
const MAX_READ_CHARS: usize = 100_000;

// ---------------------------------------------------------------- state
struct FgState {
    key: String,
    since_ms: u64,
}
struct State {
    home: PathBuf,
    fg: Mutex<FgState>,
    drivers: Mutex<(Option<Instant>, Vec<String>)>,
}
fn log_msg(msg: &str) {
    if std::env::var_os("TEAMWORK_LOG").is_some() {
        eprintln!("[teamwork] {msg}");
    }
}
fn load_fg_state(path: &Path) -> Option<(String, u64)> {
    let text = fs::read_to_string(path).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    Some((
        v.get("key")?.as_str()?.to_string(),
        v.get("sinceMs")?.as_u64()?,
    ))
}
fn save_fg_state(st: &State, key: &str, since_ms: u64) {
    let v = json!({"key": key, "sinceMs": since_ms});
    let _ = atomic_write(&st.fg_path(), &v.to_string());
}
impl State {
    fn locks_dir(&self) -> PathBuf {
        self.home.join("locks")
    }
    fn queue_path(&self) -> PathBuf {
        self.home.join("queue.json")
    }
    fn queue_lock_path(&self) -> PathBuf {
        self.home.join("queue.lock")
    }
    fn fg_path(&self) -> PathBuf {
        self.home.join(".fg-state.json")
    }
}
fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}
fn teamwork_home() -> PathBuf {
    std::env::var_os("TEAMWORK_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".opencode").join("teamwork"))
}
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
fn read_mode(st: &State) -> bool {
    let p = st.home.join("state.json");
    if let Ok(text) = fs::read_to_string(&p) {
        if let Ok(v) = serde_json::from_str::<Value>(&text) {
            if let Some(m) = v.get("mode").and_then(|x| x.as_bool()) {
                return m;
            }
        }
    }
    false
}

// ---------------------------------------------------------------- locks
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Holder {
    resource: String,
    owner: String,
    since: u64,
    #[serde(default = "default_ttl")]
    ttl: u64,
    /// detak jantung terakhir; sesi hidup memperpanjang lock tanpa kehilangan giliran
    #[serde(default)]
    heartbeat: u64,
    /// pemilik proses; lock dengan pid mati dianggap basi (sesi crash tidak memblokir)
    #[serde(default)]
    pid: u32,
    #[serde(default)]
    host: String,
}
fn default_ttl() -> u64 {
    LOCK_TTL_MS
}
fn host_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "local".to_string())
}
fn pid_alive(pid: u32) -> bool {
    use std::sync::OnceLock;
    static CACHE: OnceLock<Mutex<HashMap<u32, (bool, Instant)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(g) = cache.lock() {
        if let Some((alive, at)) = g.get(&pid) {
            if at.elapsed() < Duration::from_secs(2) {
                return *alive;
            }
        }
    }
    let alive = {
        #[cfg(windows)]
        {
            Command::new("tasklist")
                .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).contains(&format!("\"{pid}\"")))
                .unwrap_or(true)
        }
        #[cfg(not(windows))]
        {
            Command::new("ps")
                .args(["-p", &pid.to_string(), "-o", "pid="])
                .output()
                .ok()
                .map(|o| o.status.success() && !o.stdout.is_empty())
                .unwrap_or(true)
        }
    };
    if let Ok(mut g) = cache.lock() {
        g.insert(pid, (alive, Instant::now()));
    }
    alive
}
impl Holder {
    fn last_seen(&self) -> u64 {
        self.since.max(self.heartbeat)
    }
    fn stale(&self) -> bool {
        let seen = self.last_seen();
        if now_ms() > seen.saturating_add(self.ttl) {
            return true;
        }
        self.host == host_name()
            && self.pid > 0
            && now_ms() > seen.saturating_add(DEAD_GRACE_MS)
            && !pid_alive(self.pid)
    }
    fn to_json(&self) -> Value {
        json!({"resource": self.resource, "owner": self.owner, "since": self.since, "ttl": self.ttl, "heartbeat": self.heartbeat, "pid": self.pid, "stale": self.stale()})
    }
}
fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}
fn list_locks(st: &State) -> Vec<Holder> {
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(st.locks_dir()) {
        for e in entries.flatten() {
            let p = e.path();
            if p.extension().map(|x| x == "json").unwrap_or(false) {
                if let Ok(text) = fs::read_to_string(&p) {
                    if let Ok(h) = serde_json::from_str::<Holder>(&text) {
                        out.push(h);
                    }
                }
            }
        }
    }
    out.sort_by(|a, b| a.resource.cmp(&b.resource).then(a.since.cmp(&b.since)));
    out
}
fn active_holders(st: &State) -> Vec<Holder> {
    list_locks(st).into_iter().filter(|h| !h.stale()).collect()
}
fn atomic_write(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    static WRITE_N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let tmp = path.with_extension(format!(
        "tmp{}-{}",
        std::process::id(),
        WRITE_N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    fs::write(&tmp, content).map_err(|e| e.to_string())?;
    match fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            // jendela kecil: beberapa platform menolak rename menimpa file
            let _ = fs::remove_file(path);
            fs::rename(&tmp, path).map_err(|e2| format!("{e}; retry: {e2}"))
        }
    }
}
fn write_lock(st: &State, resource: &str, owner: &str) -> Result<Holder, String> {
    let now = now_ms();
    let h = Holder {
        resource: resource.to_string(),
        owner: owner.to_string(),
        since: now,
        ttl: LOCK_TTL_MS,
        heartbeat: now,
        pid: std::process::id(),
        host: host_name(),
    };
    let text = serde_json::to_string(&h).map_err(|e| e.to_string())?;
    let path = st.locks_dir().join(format!("{}.json", sanitize(resource)));
    atomic_write(&path, &text)?;
    Ok(h)
}
/// Perpanjang giliran pemilik tanpa mengubah waktu ambil.
fn touch_lock(st: &State, resource: &str, owner: &str) -> bool {
    let Some(mut h) = list_locks(st)
        .into_iter()
        .find(|h| h.resource == resource)
    else {
        return false;
    };
    if h.owner != owner {
        return false;
    }
    h.heartbeat = now_ms();
    let Ok(text) = serde_json::to_string(&h) else {
        return false;
    };
    atomic_write(
        &st.locks_dir().join(format!("{}.json", sanitize(resource))),
        &text,
    )
    .is_ok()
}
fn purge_stale_locks(st: &State) {
    for h in list_locks(st) {
        if h.stale() {
            let _ = fs::remove_file(st.locks_dir().join(format!("{}.json", sanitize(&h.resource))));
        }
    }
}
fn remove_lock_file(st: &State, resource: &str) {
    let _ = fs::remove_file(st.locks_dir().join(format!("{}.json", sanitize(resource))));
}

// ---------------------------------------------------------------- queue
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Ticket {
    id: String,
    owner: String,
    #[serde(default)]
    agent: String,
    #[serde(default)]
    job: String,
    #[serde(default = "default_resource")]
    resource: String,
    #[serde(default)]
    enqueued_at: u64,
}
fn default_resource() -> String {
    "device".to_string()
}
fn load_queue(st: &State) -> Vec<Ticket> {
    let p = st.queue_path();
    let mut tickets: Vec<Ticket> = Vec::new();
    if let Ok(text) = fs::read_to_string(&p) {
        if let Ok(v) = serde_json::from_str::<Value>(&text) {
            if let Some(arr) = v.get("tickets").and_then(|x| x.as_array()) {
                for t in arr {
                    if let Ok(ticket) = serde_json::from_value::<Ticket>(t.clone()) {
                        tickets.push(ticket);
                    }
                }
            }
        }
    }
    tickets
        .retain(|t| t.enqueued_at == 0 || now_ms() <= t.enqueued_at.saturating_add(TICKET_TTL_MS));
    tickets
}
fn save_queue(st: &State, tickets: &[Ticket]) -> Result<(), String> {
    let v = json!({"tickets": tickets});
    atomic_write(&st.queue_path(), &v.to_string())
}
struct QueueGuard {
    path: Option<PathBuf>,
}
impl Drop for QueueGuard {
    fn drop(&mut self) {
        if let Some(p) = &self.path {
            let _ = fs::remove_file(p);
        }
    }
}
fn queue_lock(st: &State) -> QueueGuard {
    let _ = fs::create_dir_all(&st.home);
    let path = st.queue_lock_path();
    let start = Instant::now();
    let mut warned = false;
    loop {
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => return QueueGuard { path: Some(path) },
            Err(_) => {
                // curi lock basi >5 dtk
                if let Ok(meta) = fs::metadata(&path) {
                    if let Ok(m) = meta.modified() {
                        if m.elapsed().map(|d| d.as_secs() > 5).unwrap_or(false) {
                            let _ = fs::remove_file(&path);
                            continue;
                        }
                    }
                }
                if !warned && start.elapsed() > Duration::from_secs(10) {
                    // jangan pernah lanjut tanpa kunci: file basi (>5 dtk) dicuri di atas,
                    // jadi loop ini dijamin maju; cukup catat sekali
                    warned = true;
                    log_msg("queue lock ditunggu >10 dtk — tetap menunggu sampai terambil");
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }
}
fn queue_ahead(st: &State, resource: &str, owner: &str) -> Vec<String> {
    let tickets = load_queue(st);
    let mut ahead = Vec::new();
    for t in tickets.iter().filter(|t| t.resource == resource) {
        if t.owner == owner {
            break;
        }
        ahead.push(t.owner.clone());
    }
    ahead
}
fn my_front_ticket(st: &State, resource: &str, owner: &str) -> bool {
    let tickets = load_queue(st);
    tickets
        .iter()
        .filter(|t| t.resource == resource)
        .next()
        .map(|t| t.owner == owner)
        .unwrap_or(false)
}
fn dequeue_matching(st: &State, ticket_id: Option<&str>, owner: Option<&str>) -> usize {
    let _g = queue_lock(st);
    let mut tickets = load_queue(st);
    let before = tickets.len();
    tickets.retain(|t| {
        if let Some(id) = ticket_id {
            t.id != id
        } else if let Some(o) = owner {
            t.owner != o
        } else {
            true
        }
    });
    let removed = before - tickets.len();
    if removed > 0 {
        let _ = save_queue(st, &tickets);
    }
    removed
}

// ---------------------------------------------------------------- adb
fn adb_bin() -> String {
    std::env::var("ADB").unwrap_or_else(|_| "adb".to_string())
}
fn run_adb_timeout(args: &[&str], timeout: Duration) -> Result<Vec<u8>, String> {
    run_cmd_timeout(&adb_bin(), args, timeout)
}
fn run_cmd_timeout(program: &str, args: &[&str], timeout: Duration) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    let mut child = Command::new(program)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("gagal menjalankan {program}: {e}"))?;
    // baca pipe di thread terpisah: output besar (dumpsys power) akan deadlock
    // bila pipe tidak dikosongkan selagi proses berjalan
    let mut so = child.stdout.take().expect("stdout piped");
    let mut se = child.stderr.take().expect("stderr piped");
    let t_out = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = so.read_to_end(&mut buf);
        buf
    });
    let t_err = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = se.read_to_end(&mut buf);
        buf
    });
    let start = Instant::now();
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if start.elapsed() > timeout {
                    timed_out = true;
                    let _ = child.kill();
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let stdout = t_out.join().unwrap_or_default();
    let stderr = t_err.join().unwrap_or_default();
    if timed_out {
        return Err(format!("{program} timeout: {args:?}"));
    }
    if !status.success() {
        return Err(format!(
            "{program} {args:?} gagal: {}",
            String::from_utf8_lossy(&stderr).trim()
        ));
    }
    Ok(stdout)
}
fn run_adb(args: &[&str]) -> Result<String, String> {
    Ok(String::from_utf8_lossy(&run_adb_timeout(args, Duration::from_secs(30))?).into_owned())
}
fn adb_home() -> bool {
    run_adb(&["shell", "input", "keyevent", "HOME"]).is_ok()
}

fn home_package() -> Option<String> {
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<(String, Instant)>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new((String::new(), Instant::now())));
    if let Ok(g) = cache.lock() {
        if g.1.elapsed() < Duration::from_secs(60) {
            return if g.0.is_empty() { None } else { Some(g.0.clone()) };
        }
    }
    // Berlapis: tiap metode dicoba sampai ada yang menjawab, supaya tidak gagal
    // di ROM apa pun (bawaan maupun launcher pihak ketiga).
    let probes: [&[&str]; 3] = [
        &["shell", "cmd", "package", "resolve-activity", "--brief", "-a", "android.intent.action.MAIN", "-c", "android.intent.category.HOME"],
        &["shell", "cmd", "shortcut", "get-default-launcher"],
        &["shell", "pm", "resolve-activity", "--brief", "-a", "android.intent.action.MAIN", "-c", "android.intent.category.HOME"],
    ];
    let mut pkg = String::new();
    for probe in probes {
        let Ok(buf) = run_adb_timeout(probe, Duration::from_secs(5)) else { continue };
        let text = String::from_utf8_lossy(&buf);
        for tok in text.split_whitespace() {
            if let Some((p, _)) = extract_component(tok) {
                pkg = p;
                break;
            }
        }
        if !pkg.is_empty() {
            break;
        }
    }
    if let Ok(mut g) = cache.lock() {
        g.0 = pkg.clone();
        g.1 = Instant::now();
    }
    if pkg.is_empty() {
        None
    } else {
        Some(pkg)
    }
}
// Heuristik nama activity: launcher pihak ketiga sering tidak mengandung kata
// "launcher" di nama paket, tapi activity-nya tetap bernama Launcher/Home.
fn activity_is_homeish(activity: &str) -> bool {
    let a = activity.to_ascii_lowercase();
    a.contains("launcher") || a.contains("homeactivity") || a.ends_with(".home") || a.contains("homescreen")
}
fn is_free_pkg(pkg: &str) -> bool {
    let lower = pkg.to_ascii_lowercase();
    if lower.contains("launcher")
        || lower.contains("lawnchair")
        || pkg == "com.android.systemui"
        || home_package().as_deref() == Some(pkg)
    {
        return true;
    }
    if let Ok(extra) = std::env::var("TEAMWORK_FREE_PKGS") {
        for p in extra.split(',') {
            if p.trim() == pkg {
                return true;
            }
        }
    }
    false
}

#[derive(Clone, Debug)]
struct DeviceInfo {
    package: String,
    activity: String,
    idle_sec: i64,
    stable_sec: i64,
}
fn extract_component(s: &str) -> Option<(String, String)> {
    let bytes = s.as_bytes();
    let slash = s.find('/')?;
    let valid_left = |c: u8| c.is_ascii_alphanumeric() || c == b'.' || c == b'_';
    let valid_right = |c: u8| c.is_ascii_alphanumeric() || c == b'.' || c == b'_' || c == b'$';
    let mut a = slash;
    while a > 0 && valid_left(bytes[a - 1]) {
        a -= 1;
    }
    let mut b = slash + 1;
    while b < bytes.len() && valid_right(bytes[b]) {
        b += 1;
    }
    if a == slash || b == slash + 1 {
        return None;
    }
    Some((s[a..slash].to_string(), s[slash + 1..b].to_string()))
}
fn adb_text_fast(args: &'static [&'static str]) -> String {
    run_adb_timeout(args, Duration::from_secs(8))
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default()
}
fn peek_device(st: &State) -> DeviceInfo {
    // tiga dumpsys paralel, masing-masing maks 8 dtk — peek tidak boleh menggantung
    let t_fg =
        std::thread::spawn(|| adb_text_fast(&["shell", "dumpsys", "activity", "activities"]));
    let t_pow = std::thread::spawn(|| adb_text_fast(&["shell", "dumpsys", "power"]));
    let t_up = std::thread::spawn(|| adb_text_fast(&["shell", "cat", "/proc/uptime"]));
    let fg_raw = t_fg.join().unwrap_or_default();
    let pow_raw = t_pow.join().unwrap_or_default();
    let up_raw = t_up.join().unwrap_or_default();
    let (mut pkg, mut act) = ("?".to_string(), "?".to_string());
    if let Some(idx) = fg_raw.find("topResumedActivity") {
        if let Some(c) = extract_component(&fg_raw[idx..]) {
            pkg = c.0;
            act = c.1;
        }
    }
    let mut idle_sec: i64 = -1;
    let uptime_s: f64 = up_raw
        .split_whitespace()
        .next()
        .and_then(|x| x.parse::<f64>().ok())
        .unwrap_or(-1.0);
    let mut last_ms: Option<i64> = None;
    for line in pow_raw.lines() {
        if line.contains("excludingAttention") || line.contains("mLastUserActivityTime") {
            if let Some(eq) = line.rfind('=') {
                if let Ok(v) = line[eq + 1..]
                    .trim()
                    .trim_matches(|c: char| !c.is_ascii_digit() && c != '-')
                    .parse::<i64>()
                {
                    last_ms = Some(v);
                    if line.contains("excludingAttention") {
                        break;
                    }
                }
            }
        }
    }
    if uptime_s >= 0.0 {
        if let Some(ms) = last_ms {
            idle_sec = (uptime_s - ms as f64 / 1000.0).round() as i64;
        }
    }
    let stable_sec = {
        let mut fg = st.fg.lock().unwrap_or_else(|e| e.into_inner());
        let key = format!("{pkg}/{act}");
        let now = now_ms();
        if fg.key != key {
            // proses server lain mungkin sudah mencatat foreground ini lebih dulu —
            // adopsi timestamp-nya supaya stabilitas tidak reset di tiap sesi baru
            let adopted = load_fg_state(&st.fg_path()).and_then(|(k, since)| {
                if k == key && since <= now {
                    Some(since)
                } else {
                    None
                }
            });
            fg.since_ms = adopted.unwrap_or(now);
            fg.key = key.clone();
            save_fg_state(st, &key, fg.since_ms);
        }
        (now.saturating_sub(fg.since_ms) / 1000) as i64
    };
    DeviceInfo {
        package: pkg,
        activity: act,
        idle_sec,
        stable_sec,
    }
}
fn list_drivers(st: &State) -> Vec<String> {
    {
        let cache = st.drivers.lock().unwrap_or_else(|e| e.into_inner());
        if let (Some(at), items) = (&cache.0, &cache.1) {
            if at.elapsed() < Duration::from_secs(3) {
                return items.clone();
            }
        }
    }
    let items = list_drivers_fresh();
    {
        let mut cache = st.drivers.lock().unwrap_or_else(|e| e.into_inner());
        *cache = (Some(Instant::now()), items.clone());
    }
    items
}
fn list_drivers_fresh() -> Vec<String> {
    #[cfg(windows)]
    {
        let pid = std::process::id();
        let script = format!(
            "Get-CimInstance Win32_Process | Where-Object {{ $_.ProcessId -ne {} -and $_.CommandLine -match ('screen'+'record|record-'+'human|device-'+'turn') }} | ForEach-Object {{ $_.ProcessId.ToString() + ':' + $_.Name }}",
            pid
        );
        match run_cmd_timeout(
            "powershell",
            &["-NoProfile", "-NonInteractive", "-Command", &script],
            Duration::from_secs(3),
        ) {
            Ok(out) => String::from_utf8_lossy(&out)
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect(),
            Err(e) => {
                log_msg(&format!("list_drivers gagal: {e}"));
                Vec::new()
            }
        }
    }
    #[cfg(not(windows))]
    {
        match run_cmd_timeout("ps", &["-eo", "pid,args"], Duration::from_secs(3)) {
            Ok(out) => String::from_utf8_lossy(&out)
                .lines()
                .filter(|l| {
                    l.contains("screenrecord")
                        || l.contains("record-human")
                        || l.contains("device-turn")
                })
                .map(|l| l.trim().to_string())
                .collect(),
            Err(_) => Vec::new(),
        }
    }
}

fn verdict_of(
    holders_active: &[Holder],
    device: &DeviceInfo,
    drivers: &[String],
    idle_free_sec: i64,
) -> (String, String) {
    if device.package == "?" {
        return (
            "no-device".into(),
            "device tidak terhubung / adb tidak menjawab".into(),
        );
    }
    if !holders_active.is_empty() {
        let h = &holders_active[0];
        return (
            "busy-holder".into(),
            format!("{} dipegang {}", h.resource, h.owner),
        );
    }
    if !drivers.is_empty() {
        return (
            "busy-active".into(),
            format!("proses driver lain berjalan: {}", drivers.join(", ")),
        );
    }
    if device.idle_sec >= 0 && device.idle_sec < 30 {
        return (
            "busy-active".into(),
            format!(
                "input terakhir {} dtk lalu — ada yang sedang menyentuh",
                device.idle_sec
            ),
        );
    }
    if is_free_pkg(&device.package) || activity_is_homeish(&device.activity) {
        return (
            "free".into(),
            "foreground launcher/home — device bebas".into(),
        );
    }
    if device.stable_sec >= 60 && device.idle_sec >= idle_free_sec {
        return (
            "free-idle".into(),
            "foreground stabil tanpa input lama — sesi sebelumnya selesai, aplikasi tertinggal"
                .into(),
        );
    }
    (
        "busy-grace".into(),
        format!(
            "menunggu jendela idle (idle {}/{}s, stabil {}/60s)",
            device.idle_sec, idle_free_sec, device.stable_sec
        ),
    )
}
fn snapshot(st: &State, idle_free_sec: i64) -> Value {
    let holders = list_locks(st);
    let active: Vec<Holder> = holders.iter().filter(|h| !h.stale()).cloned().collect();
    let device = peek_device(st);
    let drivers = list_drivers(st);
    let (verdict, reason) = verdict_of(&active, &device, &drivers, idle_free_sec);
    let queue = load_queue(st);
    json!({
        "verdict": verdict,
        "reason": reason,
        "holders": holders.iter().map(|h| h.to_json()).collect::<Vec<_>>(),
        "device": {
            "package": device.package,
            "activity": device.activity,
            "idleSec": device.idle_sec,
            "stableSec": device.stable_sec,
        },
        "otherDrivers": drivers,
        "queue": queue.iter().map(|t| json!({
            "id": t.id, "owner": t.owner, "agent": t.agent, "job": t.job,
            "resource": t.resource, "enqueuedAt": t.enqueued_at,
            "waitSec": ((now_ms().saturating_sub(t.enqueued_at)) / 1000),
        })).collect::<Vec<_>>(),
    })
}

// ---------------------------------------------------------------- compact (hemat token)
fn env_compact() -> bool {
    std::env::var_os("TEAMWORK_COMPACT").is_some()
}
fn compact_enabled(args: &Value) -> bool {
    args.get("compact")
        .and_then(|v| v.as_bool())
        .unwrap_or_else(env_compact)
}
fn mini_from_snapshot(snap: &Value) -> Value {
    // bentuk ringkas dari snapshot/status: cukup verdict + fg + idle + stabil + owner + ukuran antrean
    let pick = |p1: &str, p2: &str| {
        snap.pointer(p1)
            .or_else(|| snap.pointer(p2))
            .cloned()
            .unwrap_or(Value::Null)
    };
    let holders: Vec<String> = snap
        .get("holders")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|h| {
                    h.get("owner")
                        .and_then(|o| o.as_str())
                        .map(|s| s.to_string())
                })
                .collect()
        })
        .unwrap_or_default();
    let queue_len = snap
        .get("queue")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .or_else(|| {
            snap.get("queueSize")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize)
        })
        .unwrap_or(0);
    let mut out = json!({
        "verdict": snap.get("verdict").cloned().unwrap_or(Value::Null),
        "reason": snap.get("reason").cloned().unwrap_or(Value::Null),
        "fg": pick("/device/package", "/device/foreground/package"),
        "idleSec": pick("/device/idleSec", "/device/foreground/idleSec"),
        "stableSec": pick("/device/stableSec", "/device/foreground/stableSec"),
        "holders": holders,
        "queue": queue_len,
    });
    if let Some(mode) = snap.get("mode") {
        out["mode"] = mode.clone();
    }
    out
}

// ---------------------------------------------------------------- acquire/release
fn acquire_lock(st: &State, resource: &str, owner: &str, wait_sec: i64) -> Value {
    let deadline = Instant::now() + Duration::from_secs(wait_sec.max(0) as u64);
    loop {
        // ambil alih lock basi
        for h in list_locks(st) {
            if h.resource == resource && h.stale() {
                let _ = fs::remove_file(
                    st.locks_dir()
                        .join(format!("{}.json", sanitize(&h.resource))),
                );
            }
        }
        let active = active_holders(st);
        if let Some(mine) = active
            .iter()
            .find(|h| h.resource == resource && h.owner == owner)
        {
            consume_my_ticket(st, resource, owner);
            touch_lock(st, resource, owner);
            return json!({"acquired": true, "alreadyHeld": true, "resource": resource, "owner": owner, "since": mine.since});
        }
        let holder = active.iter().find(|h| h.resource == resource);
        let ahead = queue_ahead(st, resource, owner);
        if holder.is_none() && ahead.is_empty() {
            match write_lock(st, resource, owner) {
                Ok(h) => {
                    consume_my_ticket(st, resource, owner);
                    return json!({"acquired": true, "resource": resource, "owner": owner, "since": h.since});
                }
                Err(e) => {
                    return json!({"acquired": false, "resource": resource, "owner": owner, "error": e})
                }
            }
        }
        if Instant::now() >= deadline {
            return json!({
                "acquired": false, "resource": resource, "owner": owner,
                "holder": holder.map(|h| h.to_json()),
                "queueAhead": ahead,
            });
        }
        std::thread::sleep(Duration::from_secs(3));
    }
}
fn consume_my_ticket(st: &State, resource: &str, owner: &str) {
    let _g = queue_lock(st);
    let mut tickets = load_queue(st);
    if let Some(pos) = tickets
        .iter()
        .position(|t| t.resource == resource && t.owner == owner)
    {
        tickets.remove(pos);
        let _ = save_queue(st, &tickets);
    }
}
fn do_release(st: &State, resource: &str, owner: &str, force: bool, home: bool) -> Value {
    let holders = list_locks(st);
    let mine = holders.iter().find(|h| h.resource == resource);
    let Some(cur) = mine else {
        return json!({"released": false, "resource": resource, "owner": owner, "reason": "tidak ada lock untuk resource ini"});
    };
    if cur.owner != owner && !force {
        return json!({"released": false, "resource": resource, "owner": owner, "reason": format!("lock dipegang {}", cur.owner), "holder": cur.to_json()});
    }
    remove_lock_file(st, resource);
    let mut home_sent = false;
    if resource == "device" && home {
        home_sent = adb_home();
    }
    json!({"released": true, "resource": resource, "owner": owner, "homeSent": home_sent})
}

// ---------------------------------------------------------------- guard & kontrol
enum Guard {
    Ok(String),
    Refused(Value),
}
fn guard_control(st: &State, owner: Option<&str>, force: bool) -> Guard {
    let Some(me) = owner.map(|s| s.trim()).filter(|s| !s.is_empty()) else {
        return Guard::Refused(json!({
            "refused": true,
            "reason": "owner wajib diisi. Satu device satu pemilik; pakai owner unik sesimu lalu teamwork_turn.",
            "next": "teamwork_turn"
        }));
    };
    // lock dengan pid mati / kedaluwarsa dibuang agar sesi crash tidak memblokir sesi mendatang
    purge_stale_locks(st);
    let holders = active_holders(st);
    if let Some(h) = holders.iter().find(|h| h.resource == "device") {
        if h.owner == me {
            touch_lock(st, "device", me);
            return Guard::Ok("holder".into());
        }
        return Guard::Refused(json!({
            "refused": true,
            "reason": format!("device dipegang {} — semua sesi lain wajib menunggu", h.owner),
            "holder": h.to_json(),
            "next": "teamwork_turn"
        }));
    }
    let ahead = queue_ahead(st, "device", me);
    if !ahead.is_empty() && !force {
        return Guard::Refused(json!({
            "refused": true,
            "reason": format!("ada sesi lebih dulu mengantre: {}", ahead.join(", ")),
            "next": "teamwork_turn"
        }));
    }
    let snap = snapshot(st, 180);
    let evidence = if env_compact() {
        mini_from_snapshot(&snap)
    } else {
        snap.clone()
    };
    if force {
        return match write_lock(st, "device", me) {
            Ok(_) => Guard::Ok("forced".into()),
            Err(e) => Guard::Refused(json!({"refused": true, "reason": e})),
        };
    }
    let verdict = snap.get("verdict").and_then(|v| v.as_str()).unwrap_or("");
    if verdict == "no-device" {
        return Guard::Refused(
            json!({"refused": true, "reason": "tidak ada device terhubung", "verdict": verdict, "evidence": evidence}),
        );
    }
    if verdict.starts_with("busy") {
        let reason = snap
            .get("reason")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        return Guard::Refused(json!({
            "refused": true,
            "reason": format!("device belum bebas ({verdict}: {reason}) — tunggu giliran, jangan menyentuh device"),
            "verdict": verdict,
            "evidence": evidence,
            "next": "teamwork_turn"
        }));
    }
    // bebas: klaim lock atas nama sesi ini supaya sesi lain langsung menunggu
    match write_lock(st, "device", me) {
        Ok(_) => Guard::Ok(format!("auto-locked:{verdict}")),
        Err(e) => Guard::Refused(json!({"refused": true, "reason": e})),
    }
}
fn control_gate(st: &State, args: &Value) -> Result<String, Value> {
    let owner = args.get("owner").and_then(|v| v.as_str());
    let force = args.get("force").and_then(|v| v.as_bool()).unwrap_or(false);
    match guard_control(st, owner, force) {
        Guard::Ok(mode) => Ok(mode),
        Guard::Refused(v) => Err(v),
    }
}
fn arg_i64(args: &Value, key: &str) -> i64 {
    if let Some(v) = args.get(key).and_then(|v| v.as_i64()) {
        return v;
    }
    args.get(key)
        .and_then(|v| v.as_f64())
        .map(|f| f.round() as i64)
        .unwrap_or(0)
}
fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

// ---------------------------------------------------------------- skills
fn skill_roots() -> Vec<PathBuf> {
    let mut roots = vec![
        home_dir().join(".config").join("opencode").join("skills"),
        home_dir().join(".agents").join("skills"),
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(".opencode")
            .join("skills"),
    ];
    let mut seen = HashSet::new();
    roots.retain(|p| seen.insert(p.to_string_lossy().into_owned()));
    roots
}
fn parse_skill_file(file: &Path) -> (String, String) {
    let mut name = String::new();
    let mut desc = String::new();
    let Ok(f) = fs::File::open(file) else {
        return (name, desc);
    };
    let reader = BufReader::new(f);
    let mut in_fm = false;
    let mut seen_fm = false;
    for (i, line) in reader.lines().take(80).enumerate() {
        let Ok(line) = line else { break };
        let t = line.trim();
        if i == 0 && t == "---" {
            in_fm = true;
            continue;
        }
        if in_fm && t == "---" {
            break;
        }
        if in_fm && !seen_fm {
            seen_fm = true;
        }
        if in_fm {
            if let Some(v) = t.strip_prefix("name:") {
                name = v.trim().trim_matches('"').to_string();
            } else if let Some(v) = t.strip_prefix("description:") {
                desc = v.trim().trim_matches('"').to_string();
            }
        }
    }
    (name, desc)
}
struct SkillEntry {
    id: String,
    name: String,
    description: String,
    path: PathBuf,
    root: PathBuf,
}
fn list_skills() -> Vec<SkillEntry> {
    let mut out = Vec::new();
    for root in skill_roots() {
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                let file = p.join("SKILL.md");
                if file.exists() {
                    let (name, description) = parse_skill_file(&file);
                    let id = e.file_name().to_string_lossy().into_owned();
                    out.push(SkillEntry {
                        name: if name.is_empty() { id.clone() } else { name },
                        id,
                        description,
                        path: file,
                        root: root.clone(),
                    });
                }
            } else if p.extension().map(|x| x == "md").unwrap_or(false) {
                let (name, description) = parse_skill_file(&p);
                let id = e
                    .file_name()
                    .to_string_lossy()
                    .trim_end_matches(".md")
                    .to_string();
                out.push(SkillEntry {
                    name: if name.is_empty() { id.clone() } else { name },
                    id,
                    description,
                    path: p,
                    root: root.clone(),
                });
            }
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}
fn read_capped_chars(path: &Path) -> Result<String, String> {
    let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
    Ok(text.chars().take(MAX_READ_CHARS).collect())
}

// ---------------------------------------------------------------- plugins
fn plugin_dirs() -> Vec<PathBuf> {
    vec![
        home_dir().join(".config").join("opencode").join("plugins"),
        home_dir().join(".opencode").join("plugins"),
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(".opencode")
            .join("plugins"),
    ]
}
fn load_opencode_config() -> Value {
    let p = home_dir()
        .join(".config")
        .join("opencode")
        .join("opencode.json");
    fs::read_to_string(&p)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .unwrap_or(Value::Null)
}
fn list_plugins() -> Value {
    let cfg = load_opencode_config();
    let config_plugins: Vec<String> = cfg
        .get("plugins")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .map(|p| {
                    if let Some(s) = p.as_str() {
                        s.to_string()
                    } else {
                        p.to_string()
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let mut mcp_servers: Vec<String> = Vec::new();
    if let Some(mcp) = cfg.get("mcp").and_then(|v| v.as_object()) {
        for (k, v) in mcp {
            if k == "servers" {
                if let Some(sub) = v.as_object() {
                    mcp_servers.extend(sub.keys().cloned());
                }
            } else {
                mcp_servers.push(k.clone());
            }
        }
    }
    let mut files = Vec::new();
    for dir in plugin_dirs() {
        if let Ok(entries) = fs::read_dir(&dir) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_file() {
                    let ext = p
                        .extension()
                        .map(|x| x.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    if ["js", "ts", "mjs", "json"].contains(&ext.as_str()) {
                        files.push(json!({"name": e.file_name().to_string_lossy(), "path": p}));
                    }
                }
            }
        }
    }
    json!({"configPlugins": config_plugins, "mcpServers": mcp_servers, "pluginFiles": files})
}

// ---------------------------------------------------------------- util
fn b64_encode(data: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}
fn decode_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(idx) = rest.find('&') {
        out.push_str(&rest[..idx]);
        let tail = &rest[idx..];
        if let Some(end) = tail.find(';') {
            let ent = &tail[1..end];
            let decoded: Option<String> = match ent {
                "quot" => Some("\"".into()),
                "apos" => Some("'".into()),
                "lt" => Some("<".into()),
                "gt" => Some(">".into()),
                "amp" => Some("&".into()),
                _ => {
                    if let Some(num) = ent.strip_prefix('#') {
                        num.parse::<u32>()
                            .ok()
                            .and_then(char::from_u32)
                            .map(|c| c.to_string())
                    } else {
                        None
                    }
                }
            };
            if let Some(d) = decoded {
                out.push_str(&d);
                rest = &tail[end + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &tail[1..];
    }
    out.push_str(rest);
    out
}
fn xml_attr(tag: &str, key: &str) -> String {
    let pat = format!(" {key}=\"");
    if let Some(start) = tag.find(&pat) {
        let val_start = start + pat.len();
        if let Some(end_rel) = tag[val_start..].find('"') {
            return decode_xml(&tag[val_start..val_start + end_rel]);
        }
    }
    String::new()
}
fn parse_bounds(tag: &str) -> Option<Value> {
    let start = tag.find("bounds=\"")? + "bounds=\"".len();
    let sub = &tag[start..];
    let mut nums: Vec<i64> = Vec::new();
    let mut cur = String::new();
    for c in sub.chars() {
        if c.is_ascii_digit() || (c == '-' && cur.is_empty()) {
            cur.push(c);
        } else if !cur.is_empty() {
            if let Ok(n) = cur.parse::<i64>() {
                nums.push(n);
            }
            cur.clear();
            if nums.len() == 4 {
                break;
            }
        } else if c == ']' {
            break;
        }
    }
    if nums.len() == 4 {
        Some(
            json!({"x1": nums[0], "y1": nums[1], "x2": nums[2], "y2": nums[3], "cx": (nums[0] + nums[2]) / 2, "cy": (nums[1] + nums[3]) / 2}),
        )
    } else {
        None
    }
}
const KEYEVENTS: &[&str] = &[
    "BACK",
    "HOME",
    "ENTER",
    "APP_SWITCH",
    "MENU",
    "VOLUME_UP",
    "VOLUME_DOWN",
    "MUTE",
    "DEL",
    "FORWARD_DEL",
    "TAB",
    "ESCAPE",
    "SPACE",
];

// ---------------------------------------------------------------- tools/list
fn tools_list() -> Value {
    let ctrl = "Guard selalu aktif (bukan mode pill): satu device satu pemilik. Wajib owner; bila device bebas, lock otomatis diambil untuk owner. Bila sesi lain memegang atau masih mengantre, permintaan DITOLAK dan sesi itu harus teamwork_turn. force=true hanya atas perintah eksplisit operator.";
    json!([
        {"name": "teamwork_status", "description": "Status teamwork (mode pill, holder, antrean job) + snapshot device. Read-only. compact=true untuk balasan ringkas hemat token.", "inputSchema": {"type": "object", "properties": {"includeDevice": {"type": "boolean", "default": true}, "compact": {"type": "boolean", "description": "balasan ringkas hemat token"}}}},
        {"name": "teamwork_peek", "description": "Intip device tanpa menyentuhnya: foreground, idle, verdict (free/free-idle/busy-holder/busy-active/busy-grace/no-device) + antrean. Read-only, tidak butuh giliran. compact=true untuk balasan ringkas.", "inputSchema": {"type": "object", "properties": {"idleFreeSec": {"type": "number", "default": 180}, "compact": {"type": "boolean", "description": "balasan ringkas hemat token"}}}},
        {"name": "teamwork_turn", "description": "SATU LANGKAH untuk mulai kerja device: masuk antrean + tunggu giliran + lock otomatis. Semua sesi lain (sekarang maupun mendatang) otomatis menunggu. Panggil ini sebelum tool kontrol apa pun.", "inputSchema": {"type": "object", "properties": {"owner": {"type": "string", "description": "identitas sesi, unik"}, "agent": {"type": "string", "description": "claude-code / codex / hermes / opencode / antigravity / dll"}, "job": {"type": "string", "description": "deskripsi singkat pekerjaan"}, "resource": {"type": "string", "default": "device"}, "timeoutSec": {"type": "number", "default": 600}, "intervalSec": {"type": "number", "default": 5}, "compact": {"type": "boolean", "description": "bukti ringkas hemat token"}}, "required": ["owner"]}},
        {"name": "teamwork_acquire", "description": "Ambil giliran resource (default device) dan antre bila perlu. Menghormati antrean FIFO. TTL 15 menit, diperpanjang otomatis selama dipakai; lock pemilik yang prosesnya mati diambil alih.", "inputSchema": {"type": "object", "properties": {"resource": {"type": "string", "default": "device"}, "owner": {"type": "string"}, "waitSec": {"type": "number", "default": 900}}, "required": ["owner"]}},
        {"name": "teamwork_release", "description": "Lepas giliran milik sendiri. Untuk device langsung HOME (home=true default) agar sesi berikutnya mulai dari home screen.", "inputSchema": {"type": "object", "properties": {"resource": {"type": "string", "default": "device"}, "owner": {"type": "string"}, "force": {"type": "boolean", "default": false}, "home": {"type": "boolean", "default": true}}, "required": ["owner"]}},
        {"name": "teamwork_finish", "description": "Selesai kerja: lepas lock (device langsung HOME) + keluar dari antrean job sekaligus. Pakai ini saat tugasmu beres.", "inputSchema": {"type": "object", "properties": {"owner": {"type": "string"}, "resource": {"type": "string", "default": "device"}, "home": {"type": "boolean", "default": true}}, "required": ["owner"]}},
        {"name": "teamwork_wait_free", "description": "Blok sampai device bebas (termasuk deteksi sesi selesai yang aplikasinya tertinggal di foreground). Read-only. compact=true untuk bukti ringkas.", "inputSchema": {"type": "object", "properties": {"timeoutSec": {"type": "number", "default": 600}, "intervalSec": {"type": "number", "default": 15}, "idleFreeSec": {"type": "number", "default": 180}, "compact": {"type": "boolean", "description": "bukti ringkas hemat token"}}}},
        {"name": "teamwork_enqueue", "description": "Masuk antrean job untuk resource (default device). Satu device, banyak job dari banyak sesi/agent — FIFO per resource. Lalu panggil teamwork_wait_turn dengan ticket yang kembali.", "inputSchema": {"type": "object", "properties": {"owner": {"type": "string"}, "agent": {"type": "string", "description": "Nama agent AI, mis. claude-code/codex/hermes/opencode/antigravity"}, "job": {"type": "string", "description": "Deskripsi singkat pekerjaan"}, "resource": {"type": "string", "default": "device"}}, "required": ["owner"]}},
        {"name": "teamwork_wait_turn", "description": "Tunggu ticket antreanmu jadi giliran (front + lock bebas + device bebas), lalu lock device diambil otomatis untuk owner ticket. Ticket kedaluwarsa 30 menit. compact=true untuk bukti ringkas.", "inputSchema": {"type": "object", "properties": {"ticket": {"type": "string"}, "timeoutSec": {"type": "number", "default": 600}, "intervalSec": {"type": "number", "default": 5}, "compact": {"type": "boolean", "description": "bukti ringkas hemat token"}}, "required": ["ticket"]}},
        {"name": "teamwork_queue_status", "description": "Lihat antrean job (posisi, owner, agent, job, lama menunggu) + holder saat ini. compact=true untuk balasan ringkas.", "inputSchema": {"type": "object", "properties": {"compact": {"type": "boolean", "description": "balasan ringkas hemat token"}}}},
        {"name": "teamwork_dequeue", "description": "Keluar dari antrean berdasarkan ticket atau owner.", "inputSchema": {"type": "object", "properties": {"ticket": {"type": "string"}, "owner": {"type": "string"}}}},
        {"name": "teamwork_tap", "description": format!("Tap (x,y) di device. {ctrl}"), "inputSchema": {"type": "object", "properties": {"x": {"type": "number"}, "y": {"type": "number"}, "owner": {"type": "string"}, "force": {"type": "boolean", "default": false}}, "required": ["x", "y", "owner"]}},
        {"name": "teamwork_swipe", "description": format!("Swipe (x1,y1)->(x2,y2) ms. {ctrl}"), "inputSchema": {"type": "object", "properties": {"x1": {"type": "number"}, "y1": {"type": "number"}, "x2": {"type": "number"}, "y2": {"type": "number"}, "durationMs": {"type": "number", "default": 600}, "owner": {"type": "string"}, "force": {"type": "boolean", "default": false}}, "required": ["x1", "y1", "x2", "y2", "owner"]}},
        {"name": "teamwork_drag", "description": format!("Drag-and-drop (untuk slider/thumb). {ctrl}"), "inputSchema": {"type": "object", "properties": {"x1": {"type": "number"}, "y1": {"type": "number"}, "x2": {"type": "number"}, "y2": {"type": "number"}, "durationMs": {"type": "number", "default": 1200}, "owner": {"type": "string"}, "force": {"type": "boolean", "default": false}}, "required": ["x1", "y1", "x2", "y2", "owner"]}},
        {"name": "teamwork_keyevent", "description": format!("Kirim keyevent dari allowlist: {}. {ctrl}", KEYEVENTS.join(" ")), "inputSchema": {"type": "object", "properties": {"key": {"type": "string"}, "owner": {"type": "string"}, "force": {"type": "boolean", "default": false}}, "required": ["key", "owner"]}},
        {"name": "teamwork_launch", "description": format!("Buka aplikasi (package wajib; activity opsional, default launcher activity). {ctrl}"), "inputSchema": {"type": "object", "properties": {"package": {"type": "string"}, "activity": {"type": "string"}, "owner": {"type": "string"}, "force": {"type": "boolean", "default": false}}, "required": ["package", "owner"]}},
        {"name": "teamwork_screenshot", "description": format!("Screenshot PNG sebagai gambar MCP. {ctrl}"), "inputSchema": {"type": "object", "properties": {"owner": {"type": "string"}, "force": {"type": "boolean", "default": false}}, "required": ["owner"]}},
        {"name": "teamwork_ui_dump", "description": format!("UI hierarchy ter-parse: node berteks/deskripsi/klik + bounds + titik tengah. {ctrl}"), "inputSchema": {"type": "object", "properties": {"owner": {"type": "string"}, "force": {"type": "boolean", "default": false}}, "required": ["owner"]}},
        {"name": "teamwork_skills_list", "description": "Daftar semua skill user-level (~/.config/opencode/skills, ~/.agents/skills, .opencode/skills workspace). compact=true: hanya id+nama (jauh lebih hemat token).", "inputSchema": {"type": "object", "properties": {"compact": {"type": "boolean", "description": "hanya id+nama, hemat token"}}}},
        {"name": "teamwork_skill_get", "description": "Baca isi satu skill by id/nama. Dibatasi root dikenal + realpath, maks 100rb karakter.", "inputSchema": {"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}},
        {"name": "teamwork_plugins_list", "description": "Daftar plugin config, MCP server terdaftar, dan file plugin di folder plugins.", "inputSchema": {"type": "object", "properties": {}}},
        {"name": "teamwork_plugin_get", "description": "Baca isi satu file plugin berdasarkan nama.", "inputSchema": {"type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"]}}
    ])
}

// ---------------------------------------------------------------- call_tool
enum CallResult {
    Text(Value),
    Content(Vec<Value>),
}
fn req_str(args: &Value, key: &str) -> Result<String, String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| format!("{key} wajib diisi"))
}
fn enqueue_job(
    st: &State,
    owner: &str,
    agent: &str,
    job: &str,
    resource: &str,
) -> Result<Value, String> {
    let id = format!("t{}-{}-{}", std::process::id(), now_ms(), rand_suffix());
    let ticket = Ticket {
        id: id.clone(),
        owner: owner.to_string(),
        agent: agent.to_string(),
        job: job.to_string(),
        resource: resource.to_string(),
        enqueued_at: now_ms(),
    };
    let (position, ahead) = {
        let _g = queue_lock(st);
        let mut tickets = load_queue(st);
        tickets.push(ticket);
        save_queue(st, &tickets)?;
        let same: Vec<&Ticket> = tickets.iter().filter(|t| t.resource == resource).collect();
        let pos = same
            .iter()
            .position(|t| t.id == id)
            .map(|i| i + 1)
            .unwrap_or(0);
        let ah: Vec<String> = same
            .iter()
            .take(pos.saturating_sub(1))
            .map(|t| t.owner.clone())
            .collect();
        (pos, ah)
    };
    Ok(json!({"ticket": id, "owner": owner, "resource": resource, "position": position, "ahead": ahead, "queueSize": load_queue(st).len()}))
}
fn wait_turn_job(
    st: &State,
    ticket_id: &str,
    timeout: i64,
    interval: i64,
    compact: bool,
) -> Value {
    let deadline = Instant::now() + Duration::from_secs(timeout.max(0) as u64);
    loop {
        let tickets = load_queue(st);
        let Some(ticket) = tickets.iter().find(|t| t.id == ticket_id).cloned() else {
            return json!({"status": "gone", "ticket": ticket_id, "reason": "ticket tidak ada lagi (kedaluwarsa/ditarik)"});
        };
        let resource = ticket.resource.clone();
        let owner = ticket.owner.clone();
        purge_stale_locks(st);
        let holders = active_holders(st);
        if let Some(h) = holders.iter().find(|h| h.resource == resource) {
            if h.owner == owner {
                dequeue_matching(st, Some(ticket_id), None);
                return json!({"status": "acquired", "alreadyHeld": true, "ticket": ticket_id, "owner": owner, "resource": resource});
            }
        }
        let front = my_front_ticket(st, &resource, &owner);
        let holder_free = !holders.iter().any(|h| h.resource == resource);
        let mut device_ok = true;
        let mut snap_evidence = Value::Null;
        let mut was_idle = false;
        if resource == "device" {
            let snap = snapshot(st, 180);
            let v = snap
                .get("verdict")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            was_idle = v == "free-idle";
            // Front-of-queue boleh mengunci juga saat busy-grace yang tenang
            // (idle >= 30 dtk & foreground stabil >= 60 dtk): tanpa ini, tiket
            // di depan bisa menggantung selamanya bila aplikasi apa pun (termasuk
            // aplikasi target sesi itu sendiri) yang tertinggal di foreground
            // dan idle tak pernah mencapai 180 dtk. busy-active (baru disentuh
            // < 30 dtk / driver lain jalan) dan no-device tetap terblokir.
            let (idle_sec, stable_sec) = snap
                .get("device")
                .map(|d| {
                    (
                        d.get("idleSec").and_then(|x| x.as_i64()).unwrap_or(-1),
                        d.get("stableSec").and_then(|x| x.as_i64()).unwrap_or(0),
                    )
                })
                .unwrap_or((-1, 0));
            device_ok = v == "free"
                || v == "free-idle"
                || (v == "busy-grace" && idle_sec >= 30 && stable_sec >= 60);
            if !(front && holder_free && device_ok) {
                snap_evidence = if compact {
                    mini_from_snapshot(&snap)
                } else {
                    snap
                };
            }
        }
        if front && holder_free && device_ok {
            match write_lock(st, &resource, &owner) {
                Ok(h) => {
                    dequeue_matching(st, Some(ticket_id), None);
                    let mut home_sent = false;
                    if resource == "device" && was_idle {
                        home_sent = adb_home();
                    }
                    return json!({"status": "acquired", "ticket": ticket_id, "owner": owner, "resource": resource, "since": h.since, "homeSent": home_sent});
                }
                Err(e) => return json!({"status": "error", "ticket": ticket_id, "reason": e}),
            }
        }
        if Instant::now() >= deadline {
            let tickets2 = load_queue(st);
            let pos = tickets2
                .iter()
                .filter(|t| t.resource == resource)
                .position(|t| t.id == ticket_id)
                .map(|i| i + 1);
            let mut out = json!({"status": "timeout", "ticket": ticket_id, "owner": owner, "resource": resource, "position": pos});
            if snap_evidence != Value::Null {
                out["evidence"] = snap_evidence;
            }
            return out;
        }
        std::thread::sleep(Duration::from_secs(interval.clamp(1, 10) as u64));
    }
}
fn call_tool(st: &State, name: &str, args: &Value) -> Result<CallResult, String> {
    let text = |v: Value| Ok(CallResult::Text(v));
    match name {
        "teamwork_status" => {
            let holders = list_locks(st);
            let mut out = json!({"mode": read_mode(st), "holders": holders.iter().map(|h| h.to_json()).collect::<Vec<_>>(), "waiting": holders.len(), "queueSize": load_queue(st).len()});
            if args
                .get("includeDevice")
                .and_then(|v| v.as_bool())
                .unwrap_or(true)
            {
                let device = peek_device(st);
                let drivers = list_drivers(st);
                let active: Vec<Holder> = holders.iter().filter(|h| !h.stale()).cloned().collect();
                let (verdict, _) = verdict_of(&active, &device, &drivers, 180);
                out["device"] = json!({"foreground": {"package": device.package, "activity": device.activity, "idleSec": device.idle_sec, "stableSec": device.stable_sec}, "otherDrivers": drivers});
                out["verdict"] = json!(verdict);
            }
            let out = if compact_enabled(args) {
                mini_from_snapshot(&out)
            } else {
                out
            };
            text(out)
        }
        "teamwork_peek" => {
            let idle = args
                .get("idleFreeSec")
                .and_then(|v| v.as_i64())
                .unwrap_or(180);
            let snap = snapshot(st, idle);
            text(if compact_enabled(args) {
                mini_from_snapshot(&snap)
            } else {
                snap
            })
        }
        "teamwork_acquire" => {
            let owner = req_str(args, "owner")?;
            let resource = args
                .get("resource")
                .and_then(|v| v.as_str())
                .unwrap_or("device")
                .to_string();
            let wait = args.get("waitSec").and_then(|v| v.as_i64()).unwrap_or(900);
            text(acquire_lock(st, &resource, &owner, wait))
        }
        "teamwork_release" => {
            let owner = req_str(args, "owner")?;
            let resource = args
                .get("resource")
                .and_then(|v| v.as_str())
                .unwrap_or("device")
                .to_string();
            let force = args.get("force").and_then(|v| v.as_bool()).unwrap_or(false);
            let home = args.get("home").and_then(|v| v.as_bool()).unwrap_or(true);
            text(do_release(st, &resource, &owner, force, home))
        }
        "teamwork_finish" => {
            let owner = req_str(args, "owner")?;
            let resource = args
                .get("resource")
                .and_then(|v| v.as_str())
                .unwrap_or("device")
                .to_string();
            let home = args.get("home").and_then(|v| v.as_bool()).unwrap_or(true);
            let released = do_release(st, &resource, &owner, false, home);
            let dequeued = dequeue_matching(st, None, Some(&owner));
            text(
                json!({"finished": true, "owner": owner, "release": released, "ticketsRemoved": dequeued}),
            )
        }
        "teamwork_wait_free" => {
            let timeout = args
                .get("timeoutSec")
                .and_then(|v| v.as_i64())
                .unwrap_or(600)
                .max(0) as u64;
            let interval = args
                .get("intervalSec")
                .and_then(|v| v.as_i64())
                .unwrap_or(15)
                .max(1) as u64;
            let idle_free = args
                .get("idleFreeSec")
                .and_then(|v| v.as_i64())
                .unwrap_or(180);
            let deadline = Instant::now() + Duration::from_secs(timeout);
            loop {
                let snap = snapshot(st, idle_free);
                let evidence = if compact_enabled(args) {
                    mini_from_snapshot(&snap)
                } else {
                    snap.clone()
                };
                let verdict = snap
                    .get("verdict")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if verdict == "free" || verdict == "free-idle" {
                    return text(
                        json!({"free": true, "reason": verdict.to_uppercase(), "evidence": evidence}),
                    );
                }
                if Instant::now() >= deadline {
                    return text(json!({"free": false, "reason": "TIMEOUT", "evidence": evidence}));
                }
                std::thread::sleep(Duration::from_secs(interval.min(15)));
            }
        }
        "teamwork_enqueue" => {
            let owner = req_str(args, "owner")?;
            let agent = args
                .get("agent")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let job = args
                .get("job")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let resource = args
                .get("resource")
                .and_then(|v| v.as_str())
                .unwrap_or("device")
                .to_string();
            text(enqueue_job(st, &owner, &agent, &job, &resource)?)
        }
        "teamwork_queue_status" => {
            let tickets = load_queue(st);
            let holders = list_locks(st);
            let mut per_resource: std::collections::HashMap<String, usize> =
                std::collections::HashMap::new();
            let mut view = Vec::new();
            for t in &tickets {
                let c = per_resource.entry(t.resource.clone()).or_insert(0);
                *c += 1;
                view.push(json!({
                    "position": *c, "id": t.id, "owner": t.owner, "agent": t.agent, "job": t.job,
                    "resource": t.resource, "waitSec": now_ms().saturating_sub(t.enqueued_at) / 1000,
                }));
            }
            if compact_enabled(args) {
                let hs: Vec<String> = holders.iter().map(|h| h.owner.clone()).collect();
                let qv: Vec<Value> = view
                    .iter()
                    .map(|v| {
                        json!({"position": v.get("position"), "owner": v.get("owner"), "agent": v.get("agent"), "job": v.get("job"), "resource": v.get("resource")})
                    })
                    .collect();
                text(json!({"holders": hs, "queue": qv, "queueSize": tickets.len()}))
            } else {
                text(
                    json!({"holders": holders.iter().map(|h| h.to_json()).collect::<Vec<_>>(), "queue": view, "queueSize": tickets.len()}),
                )
            }
        }
        "teamwork_dequeue" => {
            let ticket = args.get("ticket").and_then(|v| v.as_str());
            let owner = args.get("owner").and_then(|v| v.as_str());
            if ticket.is_none() && owner.is_none() {
                return Err("ticket atau owner wajib diisi".into());
            }
            let removed = dequeue_matching(st, ticket, owner);
            text(json!({"removed": removed}))
        }
        "teamwork_turn" => {
            let owner = req_str(args, "owner")?;
            let agent = args
                .get("agent")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let job = args
                .get("job")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let resource = args
                .get("resource")
                .and_then(|v| v.as_str())
                .unwrap_or("device")
                .to_string();
            let timeout = args
                .get("timeoutSec")
                .and_then(|v| v.as_i64())
                .unwrap_or(600);
            let interval = args
                .get("intervalSec")
                .and_then(|v| v.as_i64())
                .unwrap_or(5);
            let queued = enqueue_job(st, &owner, &agent, &job, &resource)?;
            let ticket = queued
                .get("ticket")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let mut out = wait_turn_job(st, &ticket, timeout, interval, compact_enabled(args));
            out["queued"] = queued;
            text(out)
        }
        "teamwork_wait_turn" => {
            let ticket_id = req_str(args, "ticket")?;
            let timeout = args
                .get("timeoutSec")
                .and_then(|v| v.as_i64())
                .unwrap_or(600);
            let interval = args
                .get("intervalSec")
                .and_then(|v| v.as_i64())
                .unwrap_or(5);
            let out = wait_turn_job(st, &ticket_id, timeout, interval, compact_enabled(args));
            text(out)
        }
        "teamwork_tap" => {
            if let Err(v) = control_gate(st, args) {
                return text(v);
            }
            let out = run_adb(&[
                "shell",
                "input",
                "tap",
                &arg_i64(args, "x").to_string(),
                &arg_i64(args, "y").to_string(),
            ])?;
            text(json!({"done": true, "tool": name, "output": truncate(out.trim(), 500)}))
        }
        "teamwork_swipe" => {
            if let Err(v) = control_gate(st, args) {
                return text(v);
            }
            let dur = args
                .get("durationMs")
                .and_then(|v| v.as_i64())
                .unwrap_or(600);
            let out = run_adb(&[
                "shell",
                "input",
                "swipe",
                &arg_i64(args, "x1").to_string(),
                &arg_i64(args, "y1").to_string(),
                &arg_i64(args, "x2").to_string(),
                &arg_i64(args, "y2").to_string(),
                &dur.to_string(),
            ])?;
            text(json!({"done": true, "tool": name, "output": truncate(out.trim(), 500)}))
        }
        "teamwork_drag" => {
            if let Err(v) = control_gate(st, args) {
                return text(v);
            }
            let dur = args
                .get("durationMs")
                .and_then(|v| v.as_i64())
                .unwrap_or(1200);
            let out = run_adb(&[
                "shell",
                "input",
                "draganddrop",
                &arg_i64(args, "x1").to_string(),
                &arg_i64(args, "y1").to_string(),
                &arg_i64(args, "x2").to_string(),
                &arg_i64(args, "y2").to_string(),
                &dur.to_string(),
            ])?;
            text(json!({"done": true, "tool": name, "output": truncate(out.trim(), 500)}))
        }
        "teamwork_keyevent" => {
            let key = req_str(args, "key")?.to_uppercase();
            if !KEYEVENTS.contains(&key.as_str()) {
                return Err(format!("keyevent di luar allowlist: {key}"));
            }
            if let Err(v) = control_gate(st, args) {
                return text(v);
            }
            let out = run_adb(&["shell", "input", "keyevent", &key])?;
            text(
                json!({"done": true, "tool": name, "key": key, "output": truncate(out.trim(), 500)}),
            )
        }
        "teamwork_launch" => {
            if let Err(v) = control_gate(st, args) {
                return text(v);
            }
            let pkg = req_str(args, "package")?;
            let mut comp = String::new();
            if let Some(act) = args.get("activity").and_then(|v| v.as_str()) {
                comp = if act.contains('/') {
                    act.to_string()
                } else {
                    format!("{pkg}/{act}")
                };
            } else if let Ok(resolved) = run_adb(&[
                "shell",
                "cmd",
                "package",
                "resolve-activity",
                "--brief",
                &pkg,
            ]) {
                let mut last: Option<String> = None;
                for tok in resolved.split_whitespace() {
                    let clean: String = tok
                        .trim_matches(|c: char| {
                            !(c.is_ascii_alphanumeric()
                                || c == '.'
                                || c == '_'
                                || c == '$'
                                || c == '/')
                        })
                        .to_string();
                    if clean.contains('/') {
                        if let Some((p, a)) = extract_component(&clean) {
                            if p == pkg {
                                last = Some(format!("{p}/{a}"));
                            }
                        }
                    }
                }
                if let Some(c) = last {
                    comp = c;
                }
            }
            if !comp.is_empty() {
                let out = run_adb_timeout(
                    &["shell", "am", "start", "-n", &comp],
                    Duration::from_secs(30),
                )?;
                return text(
                    json!({"done": true, "tool": name, "component": comp, "output": truncate(String::from_utf8_lossy(&out).trim(), 500)}),
                );
            }
            let out = run_adb_timeout(
                &[
                    "shell",
                    "monkey",
                    "-p",
                    &pkg,
                    "-c",
                    "android.intent.category.LAUNCHER",
                    "1",
                ],
                Duration::from_secs(30),
            )
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
            text(
                json!({"done": true, "tool": name, "via": "monkey-fallback", "output": truncate(out.trim(), 500)}),
            )
        }
        "teamwork_screenshot" => {
            if let Err(v) = control_gate(st, args) {
                return text(v);
            }
            let buf = run_adb_timeout(&["exec-out", "screencap", "-p"], Duration::from_secs(30))?;
            if buf.is_empty() {
                return Err("screenshot kosong (device tidak terhubung?)".into());
            }
            Ok(CallResult::Content(vec![
                json!({"type": "image", "data": b64_encode(&buf), "mimeType": "image/png"}),
            ]))
        }
        "teamwork_ui_dump" => {
            if let Err(v) = control_gate(st, args) {
                return text(v);
            }
            static UI_N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let remote = format!(
                "/sdcard/teamwork-ui-{}-{}.xml",
                std::process::id(),
                UI_N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            );
            run_adb_timeout(
                &["shell", "uiautomator", "dump", &remote],
                Duration::from_secs(30),
            )?;
            let xml = run_adb_timeout(&["shell", "cat", &remote], Duration::from_secs(30))
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default();
            let _ = run_adb_timeout(&["shell", "rm", "-f", &remote], Duration::from_secs(10));
            let mut nodes = Vec::new();
            let mut search_from = 0usize;
            while let Some(rel) = xml[search_from..].find("<node") {
                let start = search_from + rel;
                let Some(end_rel) = xml[start..].find('>') else {
                    break;
                };
                let tag = &xml[start..start + end_rel + 1];
                search_from = start + end_rel + 1;
                let text_v = xml_attr(tag, "text");
                let desc = xml_attr(tag, "content-desc");
                let clickable = xml_attr(tag, "clickable") == "true";
                if text_v.is_empty() && desc.is_empty() && !clickable {
                    continue;
                }
                nodes.push(json!({
                    "text": text_v, "desc": desc, "clickable": clickable,
                    "class": xml_attr(tag, "class"),
                    "bounds": parse_bounds(tag),
                }));
                if nodes.len() >= 300 {
                    break;
                }
            }
            text(json!({"count": nodes.len(), "nodes": nodes}))
        }
        "teamwork_skills_list" => {
            let skills = list_skills();
            let view: Vec<Value> = if compact_enabled(args) {
                skills
                    .iter()
                    .map(|s| json!({"id": s.id, "name": s.name}))
                    .collect()
            } else {
                skills.iter().map(|s| json!({"id": s.id, "name": s.name, "description": s.description, "path": s.path, "root": s.root})).collect()
            };
            text(json!({"count": view.len(), "skills": view}))
        }
        "teamwork_skill_get" => {
            let id = req_str(args, "id")?;
            let skills = list_skills();
            let Some(found) = skills.iter().find(|s| s.id == id || s.name == id) else {
                return Err(format!("skill tidak ditemukan: {id}"));
            };
            let real = fs::canonicalize(&found.path).map_err(|e| e.to_string())?;
            let real_root = fs::canonicalize(&found.root).map_err(|e| e.to_string())?;
            if !real.starts_with(&real_root) {
                return Err("path skill di luar root yang diizinkan".into());
            }
            let content = read_capped_chars(&real)?;
            text(
                json!({"id": found.id, "name": found.name, "description": found.description, "path": real, "content": content}),
            )
        }
        "teamwork_plugins_list" => text(list_plugins()),
        "teamwork_plugin_get" => {
            let name = req_str(args, "name")?;
            let listed = list_plugins();
            let files = listed
                .get("pluginFiles")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            let mut matched: Option<PathBuf> = None;
            for f in &files {
                if let (Some(n), Some(p)) = (
                    f.get("name").and_then(|v| v.as_str()),
                    f.get("path").and_then(|v| v.as_str()),
                ) {
                    let stem = n.rsplit_once('.').map(|(s, _)| s).unwrap_or(n);
                    if n == name || stem == name {
                        matched = Some(PathBuf::from(p));
                        break;
                    }
                }
            }
            match matched {
                Some(p) => {
                    let real = fs::canonicalize(&p).map_err(|e| e.to_string())?;
                    let content = read_capped_chars(&real)?;
                    text(
                        json!({"found": true, "name": p.file_name().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default(), "path": real, "content": content}),
                    )
                }
                None => {
                    let cfg_plugins = listed
                        .get("configPlugins")
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let hits: Vec<Value> = cfg_plugins
                        .iter()
                        .filter(|p| p.as_str().map(|s| s.contains(&name)).unwrap_or(false))
                        .cloned()
                        .collect();
                    text(
                        json!({"found": false, "name": name, "configEntries": hits, "note": "tidak ada file plugin; hanya terdaftar di config"}),
                    )
                }
            }
        }
        _ => Err(format!("tool tidak dikenal: {name}")),
    }
}
fn rand_suffix() -> u64 {
    let n = now_ms();
    (n ^ (n >> 13)).wrapping_mul(0x9E3779B97F4A7C15) % 1_000_000
}

// ---------------------------------------------------------------- transport
fn send(out: &Arc<Mutex<std::io::Stdout>>, obj: &Value) {
    if let Ok(mut w) = out.lock() {
        let _ = writeln!(w, "{obj}");
        let _ = w.flush();
    }
}
fn handle_line(st: &Arc<State>, out: &Arc<Mutex<std::io::Stdout>>, line: &str) {
    let msg: Value = match serde_json::from_str(line) {
        Ok(m) => m,
        Err(_) => {
            send(
                out,
                &json!({"jsonrpc": "2.0", "id": Value::Null, "error": {"code": -32700, "message": "parse error"}}),
            );
            return;
        }
    };
    let id = msg.get("id").cloned();
    let method = msg
        .get("method")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let is_notification = id.is_none() || id == Some(Value::Null);
    let reply = |obj: Value| send(out, &obj);
    match method.as_str() {
        "initialize" => {
            if is_notification {
                return;
            }
            let proto = msg
                .pointer("/params/protocolVersion")
                .and_then(|v| v.as_str())
                .unwrap_or(PROTOCOL_DEFAULT)
                .to_string();
            reply(
                json!({"jsonrpc": "2.0", "id": id, "result": {"protocolVersion": proto, "capabilities": {"tools": {}}, "serverInfo": {"name": SERVER_NAME, "version": SERVER_VERSION}, "instructions": "ATURAN DEVICE BERSAMA (selalu aktif, bukan mode pill): satu device satu pemilik. Sebelum menyentuh device (tap/swipe/drag/keyevent/launch/screenshot/ui_dump), WAJIB panggil teamwork_turn {owner, agent, job} yang mengantre + menunggu + mengunci device. Selama satu sesi memegang device, SEMUA sesi lain dan sesi mendatang otomatis DITOLAK dan harus menunggu giliran — jangan memakai adb mentah, jangan menyentuh device tanpa lock. Selesai kerja: teamwork_finish {owner} (lepas lock + HOME). Bila menunggu lama, teamwork_queue_status / teamwork_peek(compact=true)."}}),
            );
        }
        "ping" => {
            if !is_notification {
                reply(json!({"jsonrpc": "2.0", "id": id, "result": {}}));
            }
        }
        "tools/list" => {
            reply(json!({"jsonrpc": "2.0", "id": id, "result": {"tools": tools_list()}}));
        }
        "tools/call" => {
            let name = msg
                .pointer("/params/name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let args = msg
                .pointer("/params/arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match call_tool(st, &name, &args) {
                Ok(CallResult::Text(v)) => {
                    reply(
                        json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string())}]}}),
                    );
                }
                Ok(CallResult::Content(content)) => {
                    reply(json!({"jsonrpc": "2.0", "id": id, "result": {"content": content}}));
                }
                Err(e) => {
                    reply(
                        json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": e}], "isError": true}}),
                    );
                }
            }
        }
        _ => {
            if !is_notification {
                reply(
                    json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("method tidak didukung: {method}")}}),
                );
            }
        }
    }
}
struct PendingGuard(std::sync::Arc<std::sync::atomic::AtomicUsize>);
impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}
fn send_internal_error(out: &Arc<Mutex<std::io::Stdout>>, line: &str) {
    let id = serde_json::from_str::<Value>(line)
        .ok()
        .and_then(|v| v.get("id").cloned())
        .unwrap_or(Value::Null);
    send(
        out,
        &json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32603, "message": "internal error"}}),
    );
}
fn run_guarded(st: &Arc<State>, out: &Arc<Mutex<std::io::Stdout>>, line: &str) {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle_line(st, out, line))) {
        Ok(()) => {}
        Err(_) => {
            log_msg("panic tertangkap saat menangani request — dibalas internal error");
            send_internal_error(out, line);
        }
    }
}
fn should_thread(line: &str) -> bool {
    // operasi cepat/stateful ditangani sekuensial di thread reader (urutan terjamin);
    // hanya panggilan yang memang menunggu yang berjalan di thread sendiri
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return false;
    };
    if v.get("method").and_then(|x| x.as_str()) != Some("tools/call") {
        return false;
    }
    match v
        .pointer("/params/name")
        .and_then(|x| x.as_str())
        .unwrap_or("")
    {
        "teamwork_wait_free" | "teamwork_wait_turn" | "teamwork_turn" => true,
        "teamwork_acquire" => {
            v.pointer("/params/arguments/waitSec")
                .and_then(|x| x.as_i64())
                .unwrap_or(900)
                > 3
        }
        _ => false,
    }
}
fn main() {
    let home = teamwork_home();
    let (fg_key, fg_since) = load_fg_state(&home.join(".fg-state.json")).unwrap_or_default();
    let st = Arc::new(State {
        home,
        fg: Mutex::new(FgState {
            key: fg_key,
            since_ms: fg_since,
        }),
        drivers: Mutex::new((None, Vec::new())),
    });
    log_msg(&format!(
        "teamwork v{SERVER_VERSION} mulai, home={}",
        st.home.display()
    ));
    let out = Arc::new(Mutex::new(std::io::stdout()));
    let stdin = std::io::stdin();
    let reader = BufReader::new(stdin.lock());
    let pending = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    for line in reader.lines() {
        let Ok(line) = line else { break };
        let line = line.trim().to_string();
        if line.is_empty() {
            continue;
        }
        if should_thread(&line) {
            let st2 = Arc::clone(&st);
            let out2 = Arc::clone(&out);
            pending.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let guard = PendingGuard(Arc::clone(&pending));
            std::thread::spawn(move || {
                let _g = guard;
                run_guarded(&st2, &out2, &line);
            });
        } else {
            run_guarded(&st, &out, &line);
        }
    }
    // stdin tutup: tunggu request yang sedang jalan selesai menjawab (maks 120 dtk)
    let deadline = Instant::now() + Duration::from_secs(120);
    while pending.load(std::sync::atomic::Ordering::SeqCst) > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    if pending.load(std::sync::atomic::Ordering::SeqCst) > 0 {
        log_msg("batas tunggu pending tercapai — keluar dengan request belum selesai");
    }
}
