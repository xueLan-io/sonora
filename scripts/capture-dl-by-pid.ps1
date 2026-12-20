param(
  [Parameter(Mandatory=$true)][int]$TargetPid,
  [Parameter(Mandatory=$true)][string]$Out,
  [string]$TitleContains = "桌面歌词"
)
# Enumerate windows of a PID, find one whose title contains TitleContains, force topmost and capture.
# PowerShell 5.1 reads BOM-less scripts as GBK: keep ASCII-only (title passed as UTF-8 arg).
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System; using System.Text; using System.Runtime.InteropServices; using System.Collections.Generic;
public class DC {
  public delegate bool Proc(IntPtr h, IntPtr p);
  [DllImport("user32.dll")] public static extern bool EnumWindows(Proc cb, IntPtr p);
  [DllImport("user32.dll")] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out R r);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint p);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x,int y,int cx,int cy,uint f);
  [StructLayout(LayoutKind.Sequential)] public struct R { public int L,T,Rr,B; }
  public static List<IntPtr> Find(uint pid, string needle) {
    var r = new List<IntPtr>();
    EnumWindows((h,p) => {
      uint id; GetWindowThreadProcessId(h, out id);
      if (id==pid && IsWindowVisible(h)) {
        var s=new StringBuilder(256); GetWindowText(h,s,256);
        if (s.ToString().Contains(needle)) r.Add(h);
      }
      return true;
    }, IntPtr.Zero);
    return r;
  }
}
"@
$wins = [DC]::Find([uint32]$TargetPid, $TitleContains)
if ($wins.Count -eq 0) { Write-Output "NO_WINDOW"; exit 2 }
$h = $wins[0]
[DC]::SetWindowPos($h, [IntPtr](-1), 0,0,0,0, 3) | Out-Null
Start-Sleep -Milliseconds 500
$r = New-Object DC+R
[DC]::GetWindowRect($h, [ref]$r) | Out-Null
$w = $r.Rr - $r.L; $hh = $r.B - $r.T
$bmp = New-Object System.Drawing.Bitmap $w, $hh
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.CopyFromScreen($r.L, $r.T, 0, 0, $bmp.Size)
$dir = Split-Path -Parent $Out
if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir | Out-Null }
$bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
[DC]::SetWindowPos($h, [IntPtr](-2), 0,0,0,0, 3) | Out-Null
$g.Dispose(); $bmp.Dispose()
Write-Output "OK $w x $hh -> $Out"
