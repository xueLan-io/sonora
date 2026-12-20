param(
  [Parameter(Mandatory=$true)][long]$Hwnd,
  [Parameter(Mandatory=$true)][string]$Out,
  [long]$MinimizeHwnd = 0,
  [int]$MoveX = -1,
  [int]$MoveY = -1
)
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System; using System.Runtime.InteropServices;
public class HC {
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out R r);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x,int y,int cx,int cy,uint f);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
  [StructLayout(LayoutKind.Sequential)] public struct R { public int L,T,Rr,B; }
}
"@
if ($MinimizeHwnd -ne 0) { [HC]::ShowWindow([IntPtr]$MinimizeHwnd, 6) | Out-Null; Start-Sleep -Milliseconds 400 }
$h = [IntPtr]$Hwnd
if ($MoveX -ge 0) { [HC]::SetWindowPos($h, [IntPtr]::Zero, $MoveX, $MoveY, 0,0, 1) | Out-Null; Start-Sleep -Milliseconds 300 }
[HC]::SetWindowPos($h, [IntPtr](-1), 0,0,0,0, 3) | Out-Null
Start-Sleep -Milliseconds 500
$r = New-Object HC+R
[HC]::GetWindowRect($h, [ref]$r) | Out-Null
$w = $r.Rr - $r.L; $hh = $r.B - $r.T
$bmp = New-Object System.Drawing.Bitmap $w, $hh
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.CopyFromScreen($r.L, $r.T, 0, 0, $bmp.Size)
$dir = Split-Path -Parent $Out
if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir | Out-Null }
$bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
[HC]::SetWindowPos($h, [IntPtr](-2), 0,0,0,0, 3) | Out-Null
$g.Dispose(); $bmp.Dispose()
Write-Output "OK $w x $hh -> $Out"
