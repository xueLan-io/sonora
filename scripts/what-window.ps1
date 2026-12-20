param([Parameter(Mandatory=$true)][int]$X, [Parameter(Mandatory=$true)][int]$Y)
Add-Type @"
using System; using System.Text; using System.Runtime.InteropServices;
public class WP {
  [DllImport("user32.dll")] public static extern IntPtr WindowFromPoint(P p);
  [DllImport("user32.dll")] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [StructLayout(LayoutKind.Sequential)] public struct P { public int X; public int Y; }
}
"@
$pt = New-Object WP+P
$pt.X = $X; $pt.Y = $Y
$h = [WP]::WindowFromPoint($pt)
$sb = New-Object System.Text.StringBuilder 256
[WP]::GetWindowText($h, $sb, 256) | Out-Null
Write-Output ("hwnd={0} title='{1}'" -f $h.ToInt64(), $sb.ToString())
