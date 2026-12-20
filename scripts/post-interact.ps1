param(
  [Parameter(Mandatory=$true)][int]$TargetPid,
  [Parameter(Mandatory=$true)][string]$Out,
  # 形如 "r400,320;m105,163;l105,163;l320,215"，r=右键 l=左键 m=移动（窗口坐标）
  [string]$Seq = "",
  [int]$SettleMs = 500,
  [switch]$Print,
  [switch]$NoRaise,
  [switch]$Real
)
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System; using System.Runtime.InteropServices;
public class PW {
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out R r);
  [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out R r);
  [DllImport("user32.dll")] public static extern bool ScreenToClient(IntPtr h, ref P p);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x,int y,int cx,int cy,uint f);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint flags);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint f, int dx, int dy, int data, int extra);
  [StructLayout(LayoutKind.Sequential)] public struct R { public int L,T,Rr,B; }
  [StructLayout(LayoutKind.Sequential)] public struct P { public int X,Y; }
}
"@
$proc = Get-Process -Id $TargetPid -ErrorAction SilentlyContinue
if ($proc -eq $null) { Write-Output "NO_PROC"; exit 2 }
$h = $proc.MainWindowHandle
if ($h -eq [IntPtr]::Zero) { Write-Output "NO_WINDOW"; exit 2 }

$wr = New-Object PW+R
[PW]::GetWindowRect($h, [ref]$wr) | Out-Null

function Send-Mouse([string]$kind, [int]$wx, [int]$wy) {
  if ($Real) {
    [PW]::SetCursorPos($wr.L + $wx, $wr.T + $wy) | Out-Null
    [PW]::mouse_event(0x0001, 3, 2, 0, 0) | Out-Null
    [PW]::mouse_event(0x0001, -3, -2, 0, 0) | Out-Null
    Start-Sleep -Milliseconds 180
    if ($kind -eq "r") {
      [PW]::mouse_event(0x0008, 0, 0, 0, 0) | Out-Null
      [PW]::mouse_event(0x0010, 0, 0, 0, 0) | Out-Null
    } elseif ($kind -eq "l") {
      [PW]::mouse_event(0x0002, 0, 0, 0, 0) | Out-Null
      [PW]::mouse_event(0x0004, 0, 0, 0, 0) | Out-Null
    }
    Start-Sleep -Milliseconds 260
    return
  }
  $p = New-Object PW+P
  $p.X = $wr.L + $wx
  $p.Y = $wr.T + $wy
  [PW]::ScreenToClient($h, [ref]$p) | Out-Null
  $lp = [IntPtr](($p.X -band 0xFFFF) -bor (($p.Y -band 0xFFFF) -shl 16))
  if ($kind -eq "m") {
    [PW]::PostMessage($h, 0x0200, [IntPtr]::Zero, $lp) | Out-Null
    return
  }
  if ($kind -eq "l") {
    [PW]::PostMessage($h, 0x0200, [IntPtr]0, $lp) | Out-Null
    [PW]::PostMessage($h, 0x0201, [IntPtr]1, $lp) | Out-Null
    [PW]::PostMessage($h, 0x0202, [IntPtr]0, $lp) | Out-Null
  } elseif ($kind -eq "r") {
    [PW]::PostMessage($h, 0x0200, [IntPtr]0, $lp) | Out-Null
    [PW]::PostMessage($h, 0x0204, [IntPtr]2, $lp) | Out-Null
    [PW]::PostMessage($h, 0x0205, [IntPtr]0, $lp) | Out-Null
  }
  Start-Sleep -Milliseconds 220
}

if ($Seq -ne "") {
  foreach ($step in $Seq.Split(";")) {
    $s = $step.Trim()
    if ($s -eq "") { continue }
    $kind = $s.Substring(0,1)
    $rest = $s.Substring(1)
    $xy = $rest.Split(",")
    Send-Mouse $kind ([int]$xy[0]) ([int]$xy[1])
  }
}
Start-Sleep -Milliseconds $SettleMs

# 置顶后截屏（-NoRaise 时跳过置顶，避免激活变化把菜单收掉）
if (-not $NoRaise) {
  [PW]::SetWindowPos($h, [IntPtr](-1), 0,0,0,0, 3) | Out-Null
  Start-Sleep -Milliseconds 350
}
$wr2 = New-Object PW+R
[PW]::GetWindowRect($h, [ref]$wr2) | Out-Null
$w = $wr2.Rr - $wr2.L; $hh = $wr2.B - $wr2.T
$bmp = New-Object System.Drawing.Bitmap $w, $hh
$g = [System.Drawing.Graphics]::FromImage($bmp)
if ($Print) {
  $hdc = $g.GetHdc()
  [PW]::PrintWindow($h, $hdc, 2) | Out-Null
  $g.ReleaseHdc($hdc)
} else {
  $g.CopyFromScreen($wr2.L, $wr2.T, 0, 0, $bmp.Size)
}
$dir = Split-Path -Parent $Out
if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir | Out-Null }
$bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
$g.Dispose(); $bmp.Dispose()
if (-not $NoRaise) {
  [PW]::SetWindowPos($h, [IntPtr](-2), 0,0,0,0, 3) | Out-Null
}
Write-Output "OK $w x $hh -> $Out"
