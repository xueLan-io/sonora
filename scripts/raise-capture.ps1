param(
  [Parameter(Mandatory=$true)][int]$TargetPid,
  [Parameter(Mandatory=$true)][string]$Out,
  [switch]$Keep
)
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System; using System.Runtime.InteropServices;
public class RW {
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x,int y,int cx,int cy,uint f);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out R r);
  [StructLayout(LayoutKind.Sequential)] public struct R { public int L,T,Rr,B; }
}
"@
$proc = Get-Process -Id $TargetPid -ErrorAction SilentlyContinue
if ($proc -eq $null) { Write-Output "NO_PROC"; exit 2 }
$h = $proc.MainWindowHandle
if ($h -eq [IntPtr]::Zero) { Write-Output "NO_WINDOW"; exit 2 }
# HWND_TOPMOST=-1, SWP_NOMOVE|SWP_NOSIZE|SWP_SHOWWINDOW=3
[RW]::SetWindowPos($h, [IntPtr](-1), 0,0,0,0, 3) | Out-Null
Start-Sleep -Milliseconds 700
$r = New-Object RW+R
[RW]::GetWindowRect($h, [ref]$r) | Out-Null
$w = $r.Rr - $r.L; $hh = $r.B - $r.T
$bmp = New-Object System.Drawing.Bitmap $w, $hh
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.CopyFromScreen($r.L, $r.T, 0, 0, $bmp.Size)
$dir = Split-Path -Parent $Out
if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir | Out-Null }
$bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
$g.Dispose(); $bmp.Dispose()
# 取消置顶，避免挡住用户其它窗口（-Keep 时保持，方便继续交互）
if (-not $Keep) {
  [RW]::SetWindowPos($h, [IntPtr](-2), 0,0,0,0, 3) | Out-Null
}
Write-Output "OK $w x $hh -> $Out"
