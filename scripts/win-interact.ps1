param(
  [Parameter(Mandatory=$true)][int]$TargetPid,
  [Parameter(Mandatory=$true)][string]$Out,
  [int]$Dx = 0,
  [int]$Dy = 0,
  [int]$Wheel = 0,
  [int]$WheelCount = 0,
  [int]$Clicks = 0,
  [string]$Button = "left",
  [switch]$NoFocus
)
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System; using System.Text; using System.Runtime.InteropServices; using System.Collections.Generic;
public class MW {
  public delegate bool Proc(IntPtr h, IntPtr p);
  [DllImport("user32.dll")] public static extern bool EnumWindows(Proc cb, IntPtr p);
  [DllImport("user32.dll")] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out R r);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x,int y,int cx,int cy,uint f);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint f, int dx, int dy, int data, int extra);
  [StructLayout(LayoutKind.Sequential)] public struct R { public int L,T,Rr,B; }
  public static List<IntPtr> Find(string title) {
    var result = new List<IntPtr>();
    EnumWindows((h,p) => { var sb=new StringBuilder(256); GetWindowText(h,sb,256);
      if (sb.ToString()==title && IsWindowVisible(h)) result.Add(h); return true; }, IntPtr.Zero);
    return result;
  }
}
"@
$proc = Get-Process -Id $TargetPid -ErrorAction SilentlyContinue
if ($proc -eq $null) { Write-Output "NO_PROC"; exit 2 }
$h = $proc.MainWindowHandle
if ($h -eq [IntPtr]::Zero) { Write-Output "NO_WINDOW"; exit 2 }
if (-not $NoFocus) {
  [MW]::SetWindowPos($h, [IntPtr](-1), 0, 0, 0, 0, 3) | Out-Null
  # A click on an INACTIVE window only activates it (winit drops the press), so make sure
  # the target really is the foreground window before clicking: SetForegroundWindow alone
  # is often refused, WScript AppActivate is allowed to steal the foreground.
  $shell = New-Object -ComObject WScript.Shell
  for ($i = 0; $i -lt 5; $i++) {
    $shell.AppActivate($TargetPid) | Out-Null
    [MW]::SetForegroundWindow($h) | Out-Null
    Start-Sleep -Milliseconds 300
    if ([MW]::GetForegroundWindow() -eq $h) { break }
  }
  if ([MW]::GetForegroundWindow() -ne $h) { Write-Output "NOT_FOREGROUND"; exit 4 }
  Start-Sleep -Milliseconds 200
}
$r = New-Object MW+R
[MW]::GetWindowRect($h, [ref]$r) | Out-Null
$x = $r.L + $Dx
$y = $r.T + $Dy
[MW]::SetCursorPos($x, $y) | Out-Null
# SetCursorPos 不发 WM_MOUSEMOVE；用两次相对移动让 winit 收到真实移动事件
[MW]::mouse_event(0x0001, 2, 1, 0, 0) | Out-Null
[MW]::mouse_event(0x0001, -2, -1, 0, 0) | Out-Null
Start-Sleep -Milliseconds 200
if ($WheelCount -ne 0) {
  for ($i = 0; $i -lt [Math]::Abs($WheelCount); $i++) {
    [MW]::mouse_event(0x0800, 0, 0, $Wheel, 0) | Out-Null
    Start-Sleep -Milliseconds 90
  }
}
$downFlag = if ($Button -eq "right") { 0x0008 } else { 0x0002 }
$upFlag = if ($Button -eq "right") { 0x0010 } else { 0x0004 }
for ($i = 0; $i -lt $Clicks; $i++) {
  [MW]::mouse_event($downFlag, 0, 0, 0, 0) | Out-Null
  [MW]::mouse_event($upFlag, 0, 0, 0, 0) | Out-Null
  Start-Sleep -Milliseconds 250
}
Start-Sleep -Milliseconds 700
# 截图
$r2 = New-Object MW+R
[MW]::GetWindowRect($h, [ref]$r2) | Out-Null
$w = $r2.Rr - $r2.L; $hh = $r2.B - $r2.T
$bmp = New-Object System.Drawing.Bitmap $w, $hh
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.CopyFromScreen($r2.L, $r2.T, 0, 0, $bmp.Size)
$dir = Split-Path -Parent $Out
if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir | Out-Null }
$bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
$g.Dispose(); $bmp.Dispose()
Write-Output "OK $w x $hh -> $Out (click $x,$y wheel=$Wheel x$WheelCount)"
