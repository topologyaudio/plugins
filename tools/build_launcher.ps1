# tools/build_launcher.ps1 - rebuilds the IronJaw Launcher: packs the plugin bundles in
# target\bundled into the payload (crates\ij-launcher\build.rs does the zipping) and builds the
# self-contained exe. Prints the exe path and size.
#
# Build the plugins first (cargo xtask bundle <plugin> --release for each), then:
#   powershell -ExecutionPolicy Bypass -File tools\build_launcher.ps1
param([switch]$AllowMissing)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$bundled = Join-Path $root 'target\bundled'
$names = 'Topology G-Bus', 'Topology P-EQ 1A', 'Topology FET-76', 'Topology Opto-2A', 'Topology 2500', 'Topology Tape 800', 'Topology Spacemaker', 'Topology Limiter', 'Topology Meter', 'Topology Align', 'Topology Unmask', 'Topology Mono'

$missing = @()
foreach ($n in $names) {
  if (!(Test-Path -LiteralPath (Join-Path $bundled "$n.vst3") -PathType Container)) { $missing += "$n.vst3" }
  if (!(Test-Path -LiteralPath (Join-Path $bundled "$n.clap") -PathType Leaf)) { $missing += "$n.clap" }
}
if ($missing -and !$AllowMissing) {
  throw "Not in ${bundled}: $($missing -join ', '). Build the plugins first, or pass -AllowMissing."
}

if (!(Get-Command cargo -ErrorAction SilentlyContinue)) { $env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH" }
$env:IJ_LAUNCHER_REBUILD = (Get-Date).Ticks   # makes build.rs pack the payload again
Push-Location $root
try {
  # no --features here: "devtools" (update check against a local test server) must never be in a release
  cargo build --release -p ij-launcher
  if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }
} finally { Pop-Location }

$exe = Join-Path $root 'target\release\ironjaw-launcher.exe'

# ask the fresh exe what is inside it (headless, pointed at an empty temp folder: touches nothing real)
$tmp = Join-Path ([IO.Path]::GetTempPath()) "ironjaw-launcher-check-$PID"
New-Item -ItemType Directory -Force $tmp | Out-Null
try {
  $p = Start-Process -FilePath $exe -Wait -PassThru -ArgumentList @(
    '--list', '--vst3-dir', "`"$tmp\VST3`"", '--clap-dir', "`"$tmp\CLAP`"",
    '--state-file', "`"$tmp\installed.json`"", '--cache-dir', "`"$tmp\cache`"", '--result', "`"$tmp\list.json`"")
  if ($p.ExitCode -ne 0) { throw "the built exe failed its self-check (exit $($p.ExitCode))" }
  $list = Get-Content -Raw "$tmp\list.json" | ConvertFrom-Json
  if ($list.devtools) { throw "this exe was built with the devtools feature; it must not be released" }
  "launcher $($list.launcher_version); payload: $($list.plugins.Count) plugins, version $($list.version)"
} finally { Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue }

"{0}  ({1:N1} MB, {2} bytes)" -f $exe, ((Get-Item $exe).Length / 1MB), (Get-Item $exe).Length
