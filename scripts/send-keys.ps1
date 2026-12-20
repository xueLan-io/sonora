# Send keystrokes / text to the main window of a process (for screenshot checks,
# used together with win-interact.ps1). ASCII only: PowerShell 5.1 reads scripts
# without BOM as GBK, so non-ASCII comments can swallow the line break before param().
# -Text goes through SendKeys: plain ASCII is reliable; "^l" is Ctrl+L, "{ENTER}" Return.
# If the target window is not the foreground window, click it once first: the first
# click on an inactive window only activates it and never reaches the UI.
param(
  [Parameter(Mandatory=$true)][int]$TargetPid,
  [string]$Text = "",
  [int]$DelayMs = 150
)
Add-Type -AssemblyName System.Windows.Forms
Add-Type @"
using System; using System.Runtime.InteropServices;
public class FK {
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
}
"@
$proc = Get-Process -Id $TargetPid -ErrorAction SilentlyContinue
if ($proc -eq $null) { Write-Output "NO_PROC"; exit 2 }
$h = $proc.MainWindowHandle
if ($h -eq [IntPtr]::Zero) { Write-Output "NO_WINDOW"; exit 2 }
$shell = New-Object -ComObject WScript.Shell
$shell.AppActivate($TargetPid) | Out-Null
[FK]::SetForegroundWindow($h) | Out-Null
Start-Sleep -Milliseconds 400
if ([FK]::GetForegroundWindow() -ne $h) { Write-Output "NOT_FOREGROUND"; exit 3 }
if ($Text -ne "") {
  [System.Windows.Forms.SendKeys]::SendWait($Text)
}
Start-Sleep -Milliseconds $DelayMs
Write-Output "OK sent '$Text' to $TargetPid"
