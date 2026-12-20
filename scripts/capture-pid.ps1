param(
  [Parameter(Mandatory=$true)][int]$ProcessId,
  [Parameter(Mandatory=$true)][string]$Out
)

Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Text;
using System.Collections.Generic;
using System.Runtime.InteropServices;
public class CW {
  public delegate bool Proc(IntPtr h, IntPtr p);
  [DllImport("user32.dll")] public static extern bool EnumWindows(Proc cb, IntPtr p);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out R r);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x, int y, int cx, int cy, uint f);
  [StructLayout(LayoutKind.Sequential)] public struct R { public int L, T, Rr, B; }
  public static List<IntPtr> Find(uint pid) {
    var result = new List<IntPtr>();
    EnumWindows((h, p) => {
      uint owner; GetWindowThreadProcessId(h, out owner);
      if (owner == pid && IsWindowVisible(h)) result.Add(h);
      return true;
    }, IntPtr.Zero);
    return result;
  }
}
"@

$wins = [CW]::Find([uint32]$ProcessId)
if ($wins.Count -eq 0) { Write-Output "NO_WINDOW"; exit 2 }
$best = [IntPtr]::Zero
$bestArea = 0
foreach ($h in $wins) {
  $r = New-Object CW+R
  [CW]::GetWindowRect($h, [ref]$r) | Out-Null
  $area = ($r.Rr - $r.L) * ($r.B - $r.T)
  if ($area -gt $bestArea) { $bestArea = $area; $best = $h }
}
[CW]::ShowWindow($best, 9) | Out-Null
[CW]::SetWindowPos($best, [IntPtr](-1), 0, 0, 0, 0, 3) | Out-Null
[CW]::SetForegroundWindow($best) | Out-Null
Start-Sleep -Milliseconds 700
$r = New-Object CW+R
[CW]::GetWindowRect($best, [ref]$r) | Out-Null
$w = $r.Rr - $r.L; $hgt = $r.B - $r.T
if ($w -le 100 -or $hgt -le 100) { Write-Output "BAD_RECT $w x $hgt"; exit 3 }
$bmp = New-Object System.Drawing.Bitmap $w, $hgt
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.CopyFromScreen($r.L, $r.T, 0, 0, $bmp.Size)
$dir = Split-Path -Parent $Out
if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir | Out-Null }
$bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
$g.Dispose(); $bmp.Dispose()
[CW]::SetWindowPos($best, [IntPtr](-2), 0, 0, 0, 0, 3) | Out-Null
Write-Output "OK $w x $hgt -> $Out"
