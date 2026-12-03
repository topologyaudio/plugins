# Runs one phase of the dial-link host test in this private REAPER testbed and waits for it to finish.
#   run_test.ps1 -Phase 1 -Pick "G-Bus|makeup|FET-76|1.0"     build, render dry and linked, play, save
#   run_test.ps1 -Phase 2                                      reopen with no pick hint, render
param([int]$Phase = 1, [string]$Pick = "", [int]$TimeoutSec = 240)
$T = $PSScriptRoot
$out = Join-Path $T "out"
New-Item -ItemType Directory -Force $out | Out-Null
$running = Get-Process reaper -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$T*" }
if ($running) { throw "the testbed REAPER is already running (pid $($running.Id))" }
$log = Join-Path $out "test.log"
"---- phase $Phase $(Get-Date -Format s) ----" | Add-Content $log -Encoding ascii
$env:IJ_TAP_TESTBED = $T
$env:IJ_TAP_TEST_SCRIPT = Join-Path $T "test_mods.lua"
$env:IJ_TAP_PHASE = "$Phase"
if ($Pick) { $env:IJ_MODS_PICK = $Pick } else { Remove-Item Env:IJ_MODS_PICK -ErrorAction SilentlyContinue }
$before = @(Get-Content $log).Count
$p = Start-Process -FilePath (Join-Path $T "reaper\reaper.exe") -ArgumentList '-newinst', '-cfgfile', "`"$(Join-Path $T 'reaper\reaper.ini')`"" -WorkingDirectory $T -PassThru -WindowStyle Minimized
$deadline = (Get-Date).AddSeconds($TimeoutSec)
$done = $false
while ((Get-Date) -lt $deadline) {
  Start-Sleep -Milliseconds 1000
  $new = Get-Content $log | Select-Object -Skip $before
  if ($new -match 'DONE ') { $done = $true; break }
  if ($p.HasExited) { break }
}
if ($done) { $p.WaitForExit(15000) | Out-Null }
if (!$p.HasExited) { "REAPER still running after the test: stopping it"; Stop-Process -Id $p.Id -Force }
Get-Content $log | Select-Object -Skip $before
if (!$done) { "TEST DID NOT FINISH (a dialog may have been open in the testbed)" }
