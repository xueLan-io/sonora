param([string]$Proc = "sonora", [int]$X = 500, [int]$Y = 207, [int]$Clicks = 2)
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class W {
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern uint SendInput(uint n, INPUT[] i, int size);
  [StructLayout(LayoutKind.Sequential)] public struct INPUT { public uint type; public MOUSEINPUT mi; }
  [StructLayout(LayoutKind.Sequential)] public struct MOUSEINPUT { public int dx; public int dy; public uint mouseData; public uint dwFlags; public uint time; public IntPtr dwExtraInfo; }
}
"@
$p = Get-Process $Proc -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $p) { Write-Output "process not found"; exit 1 }
[W]::SetForegroundWindow($p.MainWindowHandle) | Out-Null
Start-Sleep -Milliseconds 800
$fg = [W]::GetForegroundWindow()
Write-Output "foreground is app: $($fg -eq $p.MainWindowHandle)"
[W]::SetCursorPos($X, $Y) | Out-Null
Start-Sleep -Milliseconds 400
$DOWN = 0x0002
$UP = 0x0004
for ($i = 0; $i -lt $Clicks; $i++) {
  $inDown = New-Object W+INPUT
  $inDown.type = 0
  $inDown.mi = New-Object W+MOUSEINPUT
  $inDown.mi.dwFlags = $DOWN
  [W]::SendInput(1, @($inDown), [System.Runtime.InteropServices.Marshal]::SizeOf([Type]'W+INPUT')) | Out-Null
  Start-Sleep -Milliseconds 50
  $inUp = New-Object W+INPUT
  $inUp.type = 0
  $inUp.mi = New-Object W+MOUSEINPUT
  $inUp.mi.dwFlags = $UP
  [W]::SendInput(1, @($inUp), [System.Runtime.InteropServices.Marshal]::SizeOf([Type]'W+INPUT')) | Out-Null
  Start-Sleep -Milliseconds 200
}
Write-Output "clicked $X,$Y x$Clicks"
