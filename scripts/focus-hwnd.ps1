param([Parameter(Mandatory=$true)][long]$Hwnd)
Add-Type @"
using System; using System.Runtime.InteropServices;
public class FG {
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, IntPtr pid);
  [DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
  [DllImport("user32.dll")] public static extern bool AttachThreadInput(uint a, uint b, bool attach);
  [DllImport("user32.dll")] public static extern bool BringWindowToTop(IntPtr h);
  [DllImport("user32.dll")] public static extern IntPtr SetFocus(IntPtr h);
}
"@
$h = [IntPtr]$Hwnd
$fg = [FG]::GetForegroundWindow()
$ft = [FG]::GetWindowThreadProcessId($fg, [IntPtr]::Zero)
$mt = [FG]::GetCurrentThreadId()
[FG]::AttachThreadInput($mt, $ft, $true) | Out-Null
[FG]::BringWindowToTop($h) | Out-Null
[FG]::SetForegroundWindow($h) | Out-Null
[FG]::SetFocus($h) | Out-Null
[FG]::AttachThreadInput($mt, $ft, $false) | Out-Null
Start-Sleep -Milliseconds 250
$now = [FG]::GetForegroundWindow().ToInt64()
Write-Output ("foreground={0} target={1} ok={2}" -f $now, $Hwnd, ($now -eq $Hwnd))
