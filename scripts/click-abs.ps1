param(
  [Parameter(Mandatory=$true)][int]$X,
  [Parameter(Mandatory=$true)][int]$Y,
  [string]$Button = "left",
  [int]$Times = 1,
  [int]$SettleMs = 350
)
Add-Type @"
using System; using System.Runtime.InteropServices;
public class ABS {
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint f, int dx, int dy, int data, int extra);
}
"@
[ABS]::SetCursorPos($X, $Y) | Out-Null
# 先给一个真实移动，winit 才会更新 hover
[ABS]::mouse_event(0x0001, 2, 1, 0, 0) | Out-Null
[ABS]::mouse_event(0x0001, -2, -1, 0, 0) | Out-Null
Start-Sleep -Milliseconds 220
$down = if ($Button -eq "right") { 0x0008 } else { 0x0002 }
$up = if ($Button -eq "right") { 0x0010 } else { 0x0004 }
for ($i = 0; $i -lt $Times; $i++) {
  [ABS]::mouse_event($down, 0, 0, 0, 0) | Out-Null
  Start-Sleep -Milliseconds 40
  [ABS]::mouse_event($up, 0, 0, 0, 0) | Out-Null
  Start-Sleep -Milliseconds $SettleMs
}
Write-Output "OK $X,$Y $Button x$Times"
