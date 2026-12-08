# Uji konkurensi antrean: 5 proses server MENULIS enqueue bersamaan ke satu
# folder state yang sama (TEAMWORK_HOME temp). Semua ticket harus selamat —
# tidak boleh ada yang hilang/tertimpa antar-proses.
$ErrorActionPreference = "Stop"
$bin = if ($env:TEAMWORK_BIN) { $env:TEAMWORK_BIN } else { Join-Path $PSScriptRoot "..\rust\target\release\teamwork-mcp.exe" }
if (-not (Test-Path $bin)) { throw "binary tidak ditemukan: $bin" }

$homeDir = Join-Path $env:TEMP "teamwork-conc-test"
Remove-Item $homeDir -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $homeDir | Out-Null

$jobs = 1..5 | ForEach-Object {
  $n = $_
  Start-Job -ScriptBlock {
    param($bin, $homeDir, $n)
    $env:TEAMWORK_HOME = $homeDir
    $req = @{ jsonrpc = "2.0"; id = 1; method = "tools/call"; params = @{ name = "teamwork_enqueue"; arguments = @{ owner = "conc-$n"; agent = "test"; job = "storm-$n" } } } | ConvertTo-Json -Compress -Depth 5
    $req | & $bin | Out-Null
  } -ArgumentList $bin, $homeDir, $n
}
$jobs | Wait-Job | Out-Null
$jobs | Receive-Job -ErrorAction SilentlyContinue | Out-Null
$jobs | Remove-Job -Force

$env:TEAMWORK_HOME = $homeDir
$req = '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"teamwork_queue_status","arguments":{}}}'
$r = ($req | & $bin | Select-Object -First 1) | ConvertFrom-Json
$t = $r.result.content[0].text | ConvertFrom-Json
if ($t.queueSize -ne 5) { throw "FAIL: queueSize=$($t.queueSize), harap 5 (ticket hilang saat konkurensi)" }
$owners = ($t.queue | ForEach-Object owner | Sort-Object) -join ","
if ($owners -ne "conc-1,conc-2,conc-3,conc-4,conc-5") { throw "FAIL: owners tidak lengkap: $owners" }
"ok - 5 enqueue paralel, semua ticket selamat: $owners"
"QUEUE CONCURRENCY LULUS"
