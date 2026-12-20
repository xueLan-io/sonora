param([Parameter(Mandatory=$true)][long]$Hwnd)
Add-Type @"
using System; using System.Runtime.InteropServices;
public class WR {
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out R r);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [StructLayout(LayoutKind.Sequential)] public struct R { public int L,T,Rr,B; }
}
"@
$r = New-Object WR+R
[WR]::GetWindowRect([IntPtr]$Hwnd, [ref]$r) | Out-Null
$fg = [WR]::GetForegroundWindow().ToInt64()
Write-Output ("rect={0},{1} {2}x{3} foreground={4} self={5}" -f $r.L, $r.T, ($r.Rr-$r.L), ($r.B-$r.T), $fg, $Hwnd)
