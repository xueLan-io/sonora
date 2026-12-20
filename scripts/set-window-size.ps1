param(
  [Parameter(Mandatory=$true)][int]$TargetPid,
  [Parameter(Mandatory=$true)][int]$Width,
  [Parameter(Mandatory=$true)][int]$Height,
  [int]$X = 40,
  [int]$Y = 40
)
Add-Type @"
using System; using System.Runtime.InteropServices;
public class SZ {
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x,int y,int cx,int cy,uint f);
}
"@
$p = Get-Process -Id $TargetPid -ErrorAction Stop
$h = $p.MainWindowHandle
if ($h -eq [IntPtr]::Zero) { Write-Output "NO_WINDOW"; exit 2 }
[SZ]::ShowWindow($h, 9) | Out-Null
[SZ]::SetWindowPos($h, [IntPtr]::Zero, $X, $Y, $Width, $Height, 0x0042) | Out-Null
Start-Sleep -Milliseconds 400
Write-Output "OK $Width x $Height"
