param(
  [Parameter(Mandatory=$true)][string]$Out,
  [string]$Title = "SONORA 声屿",
  [int]$TargetPid = 0
)
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System; using System.Text; using System.Runtime.InteropServices; using System.Collections.Generic;
public class SW {
  public delegate bool Proc(IntPtr h, IntPtr p);
  [DllImport("user32.dll")] public static extern bool EnumWindows(Proc cb, IntPtr p);
  [DllImport("user32.dll")] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out R r);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x,int y,int cx,int cy,uint f);
  [StructLayout(LayoutKind.Sequential)] public struct R { public int L,T,Rr,B; }
  public static List<IntPtr> Find(string title) {
    var result = new List<IntPtr>();
    EnumWindows((h,p) => { var sb=new StringBuilder(256); GetWindowText(h,sb,256);
      if (sb.ToString()==title && IsWindowVisible(h)) result.Add(h); return true; }, IntPtr.Zero);
    return result;
  }
}
"@
$h = [IntPtr]::Zero
if ($TargetPid -ne 0) {
  $proc = Get-Process -Id $TargetPid -ErrorAction SilentlyContinue
  if ($proc -ne $null) { $h = $proc.MainWindowHandle }
}
if ($h -eq [IntPtr]::Zero) {
  $wins = [SW]::Find($Title)
  if ($wins.Count -gt 0) { $h = $wins[0] }
}
if ($h -eq [IntPtr]::Zero) { Write-Output "NO_WINDOW"; exit 2 }
[SW]::SetWindowPos($h, [IntPtr](-1), 0, 0, 0, 0, 3) | Out-Null
Start-Sleep -Milliseconds 800
$r = New-Object SW+R
[SW]::GetWindowRect($h, [ref]$r) | Out-Null
$w = $r.Rr - $r.L
$hh = $r.B - $r.T
if ($w -le 0 -or $hh -le 0) { Write-Output "BAD_RECT"; exit 3 }
$bmp = New-Object System.Drawing.Bitmap $w, $hh
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.CopyFromScreen($r.L, $r.T, 0, 0, $bmp.Size)
$dir = Split-Path -Parent $Out
if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir | Out-Null }
$bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
$g.Dispose(); $bmp.Dispose()
Write-Output "OK $w x $hh -> $Out"
