param([Parameter(Mandatory=$true)][int]$TargetPid)
Add-Type @"
using System; using System.Runtime.InteropServices;
public class FW {
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
  [DllImport("user32.dll")] public static extern bool AttachThreadInput(uint a, uint b, bool attach);
  [DllImport("user32.dll")] public static extern bool BringWindowToTop(IntPtr h);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int n);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x,int y,int cx,int cy,uint f);
}
"@
$proc = Get-Process -Id $TargetPid -ErrorAction SilentlyContinue
if ($proc -eq $null) { Write-Output "NO_PROC"; exit 2 }
$h = $proc.MainWindowHandle
if ($h -eq [IntPtr]::Zero) { Write-Output "NO_WINDOW"; exit 2 }
$fg = [FW]::GetForegroundWindow()
$pidFg = 0
$tidFg = [FW]::GetWindowThreadProcessId($fg, [ref]$pidFg)
$tidMe = [FW]::GetCurrentThreadId()
[FW]::AttachThreadInput($tidMe, $tidFg, $true) | Out-Null
[FW]::ShowWindow($h, 9) | Out-Null
[FW]::BringWindowToTop($h) | Out-Null
[FW]::SetForegroundWindow($h) | Out-Null
[FW]::SetWindowPos($h, [IntPtr](-1), 0,0,0,0, 3) | Out-Null
Start-Sleep -Milliseconds 300
[FW]::SetWindowPos($h, [IntPtr](-2), 0,0,0,0, 3) | Out-Null
[FW]::AttachThreadInput($tidMe, $tidFg, $false) | Out-Null
if ([FW]::GetForegroundWindow() -eq $h) { Write-Output "FOCUSED" } else { Write-Output "NOT_FOREGROUND" }
