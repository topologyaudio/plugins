# Runs one phase of the linked-read host test (test_linked.lua) in the private REAPER of topology-qa and waits.
#   run_linked.ps1 -Format VST3|CLAP -Phase 1|2 [-Setup]
# -Setup (once, before phase 1 of the first format): backs up the private reaper.ini, points it at this folder's
# vst3/ and clap/ bundle copies, puts its windows on the secondary monitor (X=300, Y=-1080, 1920x1080) and makes
# the empty project the one it opens. REAPER starts on its own Win32 desktop (never shown, cannot take the focus),
# minimized and not activated,
# with -newinst so it never talks to another REAPER. While it runs, a watcher keeps every window of that process
# off the main monitor and gives the focus back if it ever takes it, and logs each time it had to.
param([string]$Format = "VST3", [int]$Phase = 1, [switch]$Setup, [int]$TimeoutSec = 180)
$ErrorActionPreference = 'Stop'
$HT = $PSScriptRoot
# Folder that holds the private REAPER copy (reaper-host\). Set TOPOLOGY_QA to point at it.
if (!$env:TOPOLOGY_QA) { throw "set TOPOLOGY_QA to the folder that holds reaper-host\" }
$QA = $env:TOPOLOGY_QA
$RH = Join-Path $QA 'reaper-host'
$exe = Join-Path $RH 'reaper.exe'
$ini = Join-Path $RH 'reaper.ini'
$out = Join-Path $HT "out-$Format"
New-Item -ItemType Directory -Force $out | Out-Null

$mine = Get-Process reaper -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$RH*" }
if ($mine) { throw "the private REAPER is already running (pid $($mine.Id))" }

if ($Setup) {
  $backup = "$ini.before-release-rc2"
  if (!(Test-Path $backup)) { Copy-Item $ini $backup }
  $set = @{
    'wnd_x' = '300'; 'wnd_y' = '-1080'; 'wnd_w' = '1920'; 'wnd_h' = '1080'; 'wnd_state' = '0'
    'renderwnd_x' = '700'; 'renderwnd_y' = '-800'; 'transport_x' = '400'; 'transport_y' = '-400'
    'vstpath64' = ($HT -replace '\\', '/') + '/vst3'; 'clap_path_win64' = ($HT -replace '\\', '/') + '/clap'
    'loadlastproj' = '19'
  }
  $lines = Get-Content $ini
  $seen = @{}
  $lines = foreach ($l in $lines) {
    if ($l -match '^([^=\[]+)=(.*)$' -and $set.ContainsKey($Matches[1])) { $seen[$Matches[1]] = 1; "$($Matches[1])=$($set[$Matches[1]])" }
    elseif ($l -match '^recent01=') { "recent01=" + (($HT -replace '\\', '/') + '/empty.rpp') }
    else { $l }
  }
  $extra = foreach ($k in $set.Keys) { if (!$seen.ContainsKey($k)) { "$k=$($set[$k])" } }
  $out2 = @(); $done = $false
  foreach ($l in $lines) { $out2 += $l; if (!$done -and $l -eq '[REAPER]') { $out2 += $extra; $done = $true } }
  Set-Content -Path $ini -Value $out2 -Encoding ascii
  "reaper.ini set up (backup at $backup)"
}

Add-Type -ErrorAction SilentlyContinue @"
using System; using System.Collections.Generic; using System.Runtime.InteropServices;
public static class HtWin {
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
  public delegate bool EnumProc(IntPtr h, IntPtr p);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr p);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("kernel32.dll")] public static extern uint SetErrorMode(uint mode);
  [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)] public static extern IntPtr CreateDesktop(string name, IntPtr dev, IntPtr mode, uint flags, uint access, IntPtr sa);
  [DllImport("user32.dll")] public static extern bool CloseDesktop(IntPtr h);
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] public struct STARTUPINFO {
    public int cb; public string lpReserved; public string lpDesktop; public string lpTitle;
    public int dwX, dwY, dwXSize, dwYSize, dwXCountChars, dwYCountChars, dwFillAttribute, dwFlags;
    public short wShowWindow, cbReserved2; public IntPtr lpReserved2, hStdInput, hStdOutput, hStdError; }
  [StructLayout(LayoutKind.Sequential)] public struct PROCESS_INFORMATION { public IntPtr hProcess, hThread; public int pid, tid; }
  [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)] public static extern bool CreateProcess(string app, string cmd, IntPtr pa, IntPtr ta, bool inherit, uint flags, IntPtr env, string dir, ref STARTUPINFO si, out PROCESS_INFORMATION pi);
  [DllImport("kernel32.dll")] public static extern bool CloseHandle(IntPtr h);
  // Starts cmd on its own desktop: its windows are never drawn on the user's screen and cannot take the focus.
  public static int StartHidden(string desktop, string cmd, string dir, out IntPtr hdesk) {
    hdesk = CreateDesktop(desktop, IntPtr.Zero, IntPtr.Zero, 0, 0x10000000, IntPtr.Zero); // GENERIC_ALL
    if (hdesk == IntPtr.Zero) throw new Exception("CreateDesktop failed: " + Marshal.GetLastWin32Error());
    var si = new STARTUPINFO(); si.cb = Marshal.SizeOf(si); si.lpDesktop = desktop;
    si.dwFlags = 1; si.wShowWindow = 7; // STARTF_USESHOWWINDOW, SW_SHOWMINNOACTIVE
    PROCESS_INFORMATION pi;
    if (!CreateProcess(null, cmd, IntPtr.Zero, IntPtr.Zero, false, 0, IntPtr.Zero, dir, ref si, out pi)) throw new Exception("CreateProcess failed: " + Marshal.GetLastWin32Error());
    CloseHandle(pi.hThread); CloseHandle(pi.hProcess);
    return pi.pid;
  }
  public static List<IntPtr> Of(uint pid) {
    var list = new List<IntPtr>();
    EnumWindows((h, p) => { uint w; GetWindowThreadProcessId(h, out w); if (w == pid && IsWindowVisible(h)) list.Add(h); return true; }, IntPtr.Zero);
    return list;
  }
}
"@
[HtWin]::SetErrorMode(0x8003) | Out-Null   # no crash dialog: children inherit this

$log = Join-Path $out 'test.log'
if (!(Test-Path $log)) { "" | Set-Content $log -Encoding ascii }
"---- phase $Phase $Format $(Get-Date -Format s) ----" | Add-Content $log -Encoding ascii
$readings = Join-Path $out "readings-p$Phase.log"
Remove-Item $readings -ErrorAction SilentlyContinue
$link = Join-Path $env:TEMP "ht-linkdir-$PID"
New-Item -ItemType Directory -Force $link | Out-Null
$env:HT_DIR = $HT; $env:HT_FORMAT = $Format; $env:HT_PHASE = "$Phase"
$env:IJ_TAP_TESTBED = $HT; $env:IJ_TAP_TEST_SCRIPT = Join-Path $HT 'test_linked.lua'
$env:IJ_LINK_DIR = $link; $env:IJ_TAP_LOG = $readings
$dot = [char]0x00B7
if ($Phase -eq 1) { $env:IJ_TAP_PICK = "Align=Mono $dot out;Unmask=Mono $dot out;Meter=Meter $dot left" } else { Remove-Item Env:IJ_TAP_PICK -ErrorAction SilentlyContinue }

$front = [HtWin]::GetForegroundWindow()
$before = @(Get-Content $log).Count
$t0 = Get-Date
$cmd = "`"$exe`" -newinst -cfgfile `"$ini`""
$hdesk = [IntPtr]::Zero
$rpid = [HtWin]::StartHidden("TopologyHostTest", $cmd, $QA, [ref]$hdesk)
$p = Get-Process -Id $rpid
"private REAPER pid $rpid on its own desktop (TopologyHostTest)"
$events = New-Object System.Collections.Generic.List[string]
$deadline = (Get-Date).AddSeconds($TimeoutSec); $done = $false; $n = 0
while ((Get-Date) -lt $deadline -and !$p.HasExited) {
  foreach ($h in [HtWin]::Of([uint32]$p.Id)) {
    $r = New-Object HtWin+RECT
    [HtWin]::GetWindowRect($h, [ref]$r) | Out-Null
    $onMain = -not [HtWin]::IsIconic($h) -and $r.R -gt 0 -and $r.B -gt 0 -and $r.L -lt 2560 -and $r.T -lt 1440 -and $r.T -ge -100
    if ($onMain) {
      # SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE
      [HtWin]::SetWindowPos($h, [IntPtr]::Zero, 400, -1000, 0, 0, 0x0015) | Out-Null
      $events.Add("$(Get-Date -Format HH:mm:ss.fff) moved window $h from ($($r.L),$($r.T),$($r.R),$($r.B)) to the secondary monitor")
    }
  }
  $fg = [HtWin]::GetForegroundWindow()
  if ($fg -ne [IntPtr]::Zero) {
    $fpid = 0; [HtWin]::GetWindowThreadProcessId($fg, [ref]$fpid) | Out-Null
    if ($fpid -eq $p.Id) {
      if ($front -ne [IntPtr]::Zero) { [HtWin]::SetForegroundWindow($front) | Out-Null }
      $events.Add("$(Get-Date -Format HH:mm:ss.fff) REAPER had the focus; gave it back")
    }
  }
  if ((++$n % 10) -eq 0) {
    $new = Get-Content $log | Select-Object -Skip $before
    if ($new -match 'DONE ') { $done = $true }
  }
  if ($done) { break }
  Start-Sleep -Milliseconds 50
}
if ($done) { $p.WaitForExit(15000) | Out-Null }
if (!$p.HasExited) { "private REAPER still running: stopping pid $($p.Id)"; Stop-Process -Id $p.Id -Force }
Get-Content $log | Select-Object -Skip $before
"window/focus events: $($events.Count)"; $events | Select-Object -First 20
if (!$done) { "PHASE DID NOT FINISH" }
Remove-Item -Recurse -Force $link -ErrorAction SilentlyContinue
if ($hdesk -ne [IntPtr]::Zero) { [HtWin]::CloseDesktop($hdesk) | Out-Null }
