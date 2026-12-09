# Smoke test teamwork MCP versi Rust (binary di rust\target\release\teamwork-mcp.exe,
# atau override lewat $env:TEAMWORK_BIN). State diarahkan ke folder temp terisolasi.
$ErrorActionPreference = "Stop"
$bin = if ($env:TEAMWORK_BIN) { $env:TEAMWORK_BIN } else { Join-Path $PSScriptRoot "..\rust\target\release\teamwork-mcp.exe" }
if (-not (Test-Path $bin)) { throw "binary tidak ditemukan: $bin (build dulu: cargo build --release di folder rust)" }

$env:TEAMWORK_HOME = Join-Path $env:TEMP "teamwork-smoke-rust"
Remove-Item $env:TEAMWORK_HOME -Recurse -Force -ErrorAction SilentlyContinue

# server menjawab per-thread; kirim per ronde seperti klien MCP asli (tunggu respons, baru lanjut)
function Invoke-Round([string]$json) {
  $map = @{}
  foreach ($l in ($json | & $bin)) { $o = $l | ConvertFrom-Json; $map[[int]$o.id] = $o }
  return $map
}
function Merge-Into($map) { foreach ($k in $map.Keys) { $script:byId[$k] = $map[$k] } }

$byId = @{}
Merge-Into (Invoke-Round @'
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"smoke","version":"0"}}}
{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"teamwork_status","arguments":{"includeDevice":false}}}
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"teamwork_skills_list","arguments":{}}}
{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"teamwork_plugins_list","arguments":{}}}
{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"teamwork_peek","arguments":{"compact":true}}}
{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"teamwork_peek","arguments":{}}}
'@)
Merge-Into (Invoke-Round '{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"teamwork_enqueue","arguments":{"owner":"sesi-smoke","agent":"test","job":"smoke"}}}')
Merge-Into (Invoke-Round '{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"teamwork_dequeue","arguments":{"owner":"sesi-smoke"}}}')

function Assert($cond, $msg) { if (-not $cond) { throw "FAIL: $msg" } else { "ok - $msg" } }

Assert ($byId[1].result.serverInfo.version -eq "1.0.0") "versi 1.0.0 dibekukan (Rust murni)"
Assert ($byId[2].result.tools.Count -eq 22) "22 tools terdaftar"
$names = $byId[2].result.tools | ForEach-Object name
foreach ($t in @("teamwork_turn", "teamwork_enqueue", "teamwork_wait_turn", "teamwork_queue_status", "teamwork_finish", "teamwork_tap")) {
  Assert ($names -contains $t) "tool ada: $t"
}
$st = $byId[3].result.content[0].text | ConvertFrom-Json
Assert ($st.queueSize -eq 0) "status awal antrean kosong"
$sk = $byId[4].result.content[0].text | ConvertFrom-Json
Assert ($sk.count -gt 0) "skills terdaftar: $($sk.count)"
$pl = $byId[5].result.content[0].text | ConvertFrom-Json
Assert ($pl.mcpServers -contains "teamwork") "plugins_list memuat teamwork"
$en = $byId[6].result.content[0].text | ConvertFrom-Json
Assert ($en.position -eq 1) "enqueue posisi 1"
$de = $byId[7].result.content[0].text | ConvertFrom-Json
Assert ($de.removed -eq 1) "dequeue membersihkan ticket"
$pkc = $byId[8].result.content[0].text | ConvertFrom-Json
Assert ($null -ne $pkc.fg -and $null -eq $pkc.device) "peek compact ringkas (fg saja)"
$lenC = $byId[8].result.content[0].text.Length
$lenF = $byId[9].result.content[0].text.Length
Assert ($lenC -lt $lenF) "compact lebih kecil: $lenC vs $lenF karakter"
"SMOKE RUST LULUS"
