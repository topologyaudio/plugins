# tools/shot.ps1 <exe> <out.png> [seconds] - runs a standalone plugin build (dummy audio backend),
# captures its window with PrintWindow and closes it. Used for UI screenshots without a DAW.
# -AppArgs replaces the plugin arguments for other programs, e.g. the launcher (which takes its
# folders and scale from IJ_LAUNCHER_* environment variables): tools/shot.ps1 <exe> <out.png> 2 -AppArgs @()
param([string]$Exe, [string]$Out, [double]$Wait = 3, [double]$Scale = 1, [string[]]$AppArgs)
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System; using System.Runtime.InteropServices;
public static class W {
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
  [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint f);
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
}
"@
[W]::SetProcessDPIAware() | Out-Null
if (!$PSBoundParameters.ContainsKey('AppArgs')) { $AppArgs = '--backend', 'dummy', '--dpi-scale', "$Scale" }
$p = if ($AppArgs) { Start-Process -FilePath $Exe -ArgumentList $AppArgs -PassThru -WindowStyle Normal }
     else { Start-Process -FilePath $Exe -PassThru -WindowStyle Normal }
try {
  $deadline = (Get-Date).AddSeconds(15)
  while ($p.MainWindowHandle -eq 0 -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 200; $p.Refresh() }
  if ($p.MainWindowHandle -eq 0) { throw "no window" }
  Start-Sleep -Seconds $Wait
  $p.Refresh()   # the first window a GL app opens can be a short-lived probe window
  $h = $p.MainWindowHandle
  $r = New-Object W+RECT; [W]::GetClientRect($h, [ref]$r) | Out-Null
  $w = $r.R - $r.L; $ht = $r.B - $r.T
  $bmp = New-Object System.Drawing.Bitmap $w, $ht
  $g = [System.Drawing.Graphics]::FromImage($bmp); $dc = $g.GetHdc()
  [W]::PrintWindow($h, $dc, 3) | Out-Null   # PW_CLIENTONLY | PW_RENDERFULLCONTENT
  $g.ReleaseHdc($dc); $g.Dispose()
  $bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png); $bmp.Dispose()
  "saved $Out ($w x $ht)"
} finally { if (!$p.HasExited) { Stop-Process -Id $p.Id -Force } }
