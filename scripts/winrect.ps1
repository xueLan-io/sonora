Add-Type -AssemblyName System.Windows.Forms
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class R {
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
}
[StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
"@
$p = Get-Process sonora -ErrorAction SilentlyContinue | Select-Object -First 1
if ($p) {
  $r = New-Object RECT
  [R]::GetWindowRect($p.MainWindowHandle, [ref]$r) | Out-Null
  Write-Output "window: $($r.Left),$($r.Top) - $($r.Right),$($r.Bottom) size=$($r.Right-$($r.Left))x$($r.Bottom-$($r.Top))"
}
$s = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
Write-Output "primary screen: $($s.Width)x$($s.Height)"
