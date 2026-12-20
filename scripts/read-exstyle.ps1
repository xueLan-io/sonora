param([Parameter(Mandatory=$true)][long]$Hwnd)
Add-Type @"
using System; using System.Runtime.InteropServices;
public class EXS {
  [DllImport("user32.dll")] public static extern int GetWindowLong(IntPtr h, int i);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
}
"@
$h = [IntPtr]$Hwnd
$ex = [EXS]::GetWindowLong($h, -20)
Write-Output ("exstyle=0x{0:X} transparent={1} visible={2}" -f $ex, (($ex -band 0x20) -ne 0), [EXS]::IsWindowVisible($h))
