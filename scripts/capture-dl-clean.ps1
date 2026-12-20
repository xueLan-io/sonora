param(
  [Parameter(Mandatory=$true)][long]$Hwnd,
  [Parameter(Mandatory=$true)][long]$MainHwnd,
  [Parameter(Mandatory=$true)][string]$Out,
  [int]$X = 100,
  [int]$Y = 100,
  [switch]$Hover
)
# Move desktop-lyrics window to a clean spot, minimize main window, optionally hover
# to reveal the capsule background, then capture just that window.
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System; using System.Runtime.InteropServices;
public class DL {
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out R r);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x,int y,int cx,int cy,uint f);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [StructLayout(LayoutKind.Sequential)] public struct R { public int L,T,Rr,B; }
}
"@
[DL]::ShowWindow([IntPtr]$MainHwnd, 6) | Out-Null
Start-Sleep -Milliseconds 300
$h = [IntPtr]$Hwnd
[DL]::SetWindowPos($h, [IntPtr]::Zero, $X, $Y, 0,0, 1) | Out-Null
Start-Sleep -Milliseconds 300
if ($Hover) {
  $r0 = New-Object DL+R
  [DL]::GetWindowRect($h, [ref]$r0) | Out-Null
  [DL]::SetCursorPos([int](($r0.L+$r0.Rr)/2), [int](($r0.T+$r0.B)/2)) | Out-Null
  Start-Sleep -Milliseconds 500
}
[DL]::SetWindowPos($h, [IntPtr](-1), 0,0,0,0, 3) | Out-Null
Start-Sleep -Milliseconds 400
$r = New-Object DL+R
[DL]::GetWindowRect($h, [ref]$r) | Out-Null
$w = $r.Rr - $r.L; $hh = $r.B - $r.T
$bmp = New-Object System.Drawing.Bitmap $w, $hh
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.CopyFromScreen($r.L, $r.T, 0, 0, $bmp.Size)
$dir = Split-Path -Parent $Out
if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir | Out-Null }
$bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
[DL]::SetWindowPos($h, [IntPtr](-2), 0,0,0,0, 3) | Out-Null
$g.Dispose(); $bmp.Dispose()
Write-Output "OK $w x $hh -> $Out"
