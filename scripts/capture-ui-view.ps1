param(
  [Parameter(Mandatory=$true)][int]$TargetPid,
  [Parameter(Mandatory=$true)][string]$Out,
  [string]$Clicks = "",
  [int]$SettleMs = 900
)
# Force foreground -> click relative coords -> topmost -> capture window.
# -Clicks format: "dx,dy;dx,dy" relative to the target window's upper-left corner.
# Keep this file ASCII-only: PowerShell 5.1 reads BOM-less scripts as GBK.
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System; using System.Text; using System.Runtime.InteropServices;
public class CV {
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out R r);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x,int y,int cx,int cy,uint f);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool BringWindowToTop(IntPtr h);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, IntPtr p);
  [DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
  [DllImport("user32.dll")] public static extern bool AttachThreadInput(uint a, uint b, bool attach);
  [DllImport("user32.dll")] public static extern void keybd_event(byte k, byte s, uint f, IntPtr e);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint f, int dx, int dy, int d, IntPtr e);
  [StructLayout(LayoutKind.Sequential)] public struct R { public int L,T,Rr,B; }
}
"@
$p = Get-Process -Id $TargetPid -ErrorAction Stop
$h = $p.MainWindowHandle
if ($h -eq [IntPtr]::Zero) { Write-Output "NO_WINDOW"; exit 2 }
$me = [CV]::GetCurrentThreadId()
$them = [CV]::GetWindowThreadProcessId($h, [IntPtr]::Zero)
[CV]::AttachThreadInput($me, $them, $true) | Out-Null
[CV]::keybd_event(0x12,0,0,[IntPtr]::Zero) | Out-Null
[CV]::keybd_event(0x12,0,2,[IntPtr]::Zero) | Out-Null
[CV]::BringWindowToTop($h) | Out-Null
[CV]::SetForegroundWindow($h) | Out-Null
[CV]::AttachThreadInput($me, $them, $false) | Out-Null
Start-Sleep -Milliseconds 400
if ([CV]::GetForegroundWindow() -ne $h) { Write-Output "NOT_FOREGROUND"; exit 4 }

if ($Clicks -ne "") {
  foreach ($pair in $Clicks.Split(';')) {
    $xy = $pair.Split(',')
    if ($xy.Count -lt 2) { continue }
    $r = New-Object CV+R
    [CV]::GetWindowRect($h, [ref]$r) | Out-Null
    [CV]::SetCursorPos($r.L + [int]$xy[0], $r.T + [int]$xy[1]) | Out-Null
    [CV]::mouse_event(0x0001,2,1,0,[IntPtr]::Zero) | Out-Null
    [CV]::mouse_event(0x0001,-2,-1,0,[IntPtr]::Zero) | Out-Null
    Start-Sleep -Milliseconds 180
    [CV]::mouse_event(0x0002,0,0,0,[IntPtr]::Zero) | Out-Null
    [CV]::mouse_event(0x0004,0,0,0,[IntPtr]::Zero) | Out-Null
    Start-Sleep -Milliseconds 350
  }
}
Start-Sleep -Milliseconds $SettleMs
[CV]::SetWindowPos($h, [IntPtr](-1), 0,0,0,0, 3) | Out-Null
Start-Sleep -Milliseconds 500
$r2 = New-Object CV+R
[CV]::GetWindowRect($h, [ref]$r2) | Out-Null
$w = $r2.Rr - $r2.L; $hh = $r2.B - $r2.T
$bmp = New-Object System.Drawing.Bitmap $w, $hh
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.CopyFromScreen($r2.L, $r2.T, 0, 0, $bmp.Size)
$dir = Split-Path -Parent $Out
if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir | Out-Null }
$bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
[CV]::SetWindowPos($h, [IntPtr](-2), 0,0,0,0, 3) | Out-Null
$g.Dispose(); $bmp.Dispose()
Write-Output "OK $w x $hh -> $Out"
