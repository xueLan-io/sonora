param([string]$Proc = "sonora", [int]$X = 500, [int]$Y = 318, [int]$Clicks = 2)
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class W {
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint flags, int dx, int dy, uint data, int extra);
}
"@
$p = Get-Process $Proc -ErrorAction SilentlyContinue | Select-Object -First 1
if ($p) { [W]::SetForegroundWindow($p.MainWindowHandle) | Out-Null; Start-Sleep -Milliseconds 600 }
[W]::SetCursorPos($X, $Y) | Out-Null
Start-Sleep -Milliseconds 300
for ($i = 0; $i -lt $Clicks; $i++) {
  [W]::mouse_event(2, 0, 0, 0, 0)
  Start-Sleep -Milliseconds 40
  [W]::mouse_event(4, 0, 0, 0, 0)
  Start-Sleep -Milliseconds 150
}
Write-Output "clicked $X,$Y x$Clicks on $Proc"
