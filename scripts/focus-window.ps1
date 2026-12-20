param([Parameter(Mandatory=$true)][int]$TargetPid)
Add-Type @"
using System; using System.Runtime.InteropServices;
public class AW {
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int n);
  [DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, int extra);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x,int y,int cx,int cy,uint f);
}
"@
$proc = Get-Process -Id $TargetPid -ErrorAction SilentlyContinue
if ($proc -eq $null) { Write-Output "NO_PROC"; exit 2 }
$h = $proc.MainWindowHandle
if ($h -eq [IntPtr]::Zero) { Write-Output "NO_WINDOW"; exit 2 }
# Alt 键会解锁 SetForegroundWindow 的限制
[AW]::keybd_event(0x12, 0, 0, 0) | Out-Null
[AW]::keybd_event(0x12, 0, 2, 0) | Out-Null
[AW]::ShowWindow($h, 9) | Out-Null
[AW]::SetWindowPos($h, [IntPtr](-1), 0,0,0,0, 3) | Out-Null
[AW]::SetForegroundWindow($h) | Out-Null
Start-Sleep -Milliseconds 400
[AW]::SetWindowPos($h, [IntPtr](-2), 0,0,0,0, 3) | Out-Null
if ([AW]::GetForegroundWindow() -eq $h) { Write-Output "FOCUSED" } else { Write-Output "NOT_FOREGROUND" }
