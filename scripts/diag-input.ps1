param(
  [Parameter(Mandatory=$true)][int]$TargetPid
)
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class DIAG {
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
  [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
  [StructLayout(LayoutKind.Sequential)] public struct GUITHREADINFO {
    public int cbSize; public uint flags;
    public IntPtr hwndActive, hwndFocus, hwndCapture, hwndMenuOwner, hwndMoveSize, hwndCaret;
    public RECT rcCaret;
  }
  [DllImport("user32.dll")] public static extern bool GetGUIThreadInfo(uint tid, ref GUITHREADINFO info);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool GetCursorPos(out POINT p);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern bool IsWindowEnabled(IntPtr h);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] public static extern bool GetAsyncKeyState(int vk);
  [DllImport("user32.dll")] public static extern int GetSystemMetrics(int idx);
}
"@
$proc = Get-Process -Id $TargetPid -ErrorAction SilentlyContinue
if ($null -eq $proc) { Write-Output "NO_PROC"; exit 2 }
$h = $proc.MainWindowHandle
if ($h -eq [IntPtr]::Zero) { Write-Output "NO_WINDOW"; exit 2 }
[uint32]$wpid = 0
$tid = [DIAG]::GetWindowThreadProcessId($h, [ref]$wpid)
$info = New-Object DIAG+GUITHREADINFO
$info.cbSize = [Runtime.InteropServices.Marshal]::SizeOf($info)
$ok = [DIAG]::GetGUIThreadInfo($tid, [ref]$info)
$r = New-Object DIAG+RECT
[DIAG]::GetWindowRect($h, [ref]$r) | Out-Null
$p = New-Object DIAG+POINT
[DIAG]::GetCursorPos([ref]$p) | Out-Null
$fg = [DIAG]::GetForegroundWindow()
$flags = $info.flags
$flagNames = @()
if (($flags -band 1) -ne 0) { $flagNames += "CARETBLINKING" }
if (($flags -band 2) -ne 0) { $flagNames += "INMOVESIZE" }
if (($flags -band 4) -ne 0) { $flagNames += "INMENUMODE" }
if (($flags -band 8) -ne 0) { $flagNames += "SYSTEMMENUMODE" }
if (($flags -band 16) -ne 0) { $flagNames += "POPUPMENUMODE" }
$lbtn = ([DIAG]::GetAsyncKeyState(1) -band 0x8000) -ne 0
"pid=$TargetPid hwnd=$h tid=$tid"
"windowRect=($($r.L),$($r.T))-($($r.R),$($r.B)) size=$($r.R-$r.L)x$($r.B-$r.T) enabled=$([DIAG]::IsWindowEnabled($h))"
"screen=$([DIAG]::GetSystemMetrics(0))x$([DIAG]::GetSystemMetrics(1)) cursor=($($p.X),$($p.Y)) lbuttonDown=$lbtn"
"foreground=$fg isOurWindow=$($fg -eq $h)"
"guithread flags=0x$('{0:X}' -f $flags) [$($flagNames -join ',')]"
"hwndActive=$($info.hwndActive) hwndFocus=$($info.hwndFocus) hwndCapture=$($info.hwndCapture) hwndMoveSize=$($info.hwndMoveSize)"
