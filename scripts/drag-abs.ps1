param(
  [Parameter(Mandatory=$true)][int]$X1,
  [Parameter(Mandatory=$true)][int]$Y1,
  [Parameter(Mandatory=$true)][int]$X2,
  [Parameter(Mandatory=$true)][int]$Y2,
  [int]$Steps = 12,
  [int]$HoldMs = 120
)
Add-Type @"
using System; using System.Runtime.InteropServices;
public class DRG {
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint f, int dx, int dy, int data, int extra);
}
"@
[DRG]::SetCursorPos($X1, $Y1) | Out-Null
Start-Sleep -Milliseconds 150
[DRG]::mouse_event(0x0002, 0, 0, 0, 0) | Out-Null
Start-Sleep -Milliseconds $HoldMs
for ($i = 1; $i -le $Steps; $i++) {
  $x = [int]($X1 + ($X2 - $X1) * $i / $Steps)
  $y = [int]($Y1 + ($Y2 - $Y1) * $i / $Steps)
  [DRG]::SetCursorPos($x, $y) | Out-Null
  Start-Sleep -Milliseconds 30
}
Start-Sleep -Milliseconds 120
[DRG]::mouse_event(0x0004, 0, 0, 0, 0) | Out-Null
Write-Output "drag $X1,$Y1 -> $X2,$Y2"
