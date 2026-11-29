param([int]$X = 0, [int]$Y = 0, [int]$W = 1320, [int]$H = 860)
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class M {
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool MoveWindow(IntPtr h, int x, int y, int w, int h, bool repaint);
}
"@
$p = Get-Process sonora -ErrorAction SilentlyContinue | Select-Object -First 1
if ($p) {
  [M]::SetForegroundWindow($p.MainWindowHandle) | Out-Null
  Start-Sleep -Milliseconds 500
  [M]::MoveWindow($p.MainWindowHandle, $X, $Y, $W, $H, $true) | Out-Null
  Start-Sleep -Milliseconds 800
  Write-Output "moved to $X,$Y ${W}x${H}"
} else {
  Write-Output "sonora not running"
}
