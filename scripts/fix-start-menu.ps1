$ErrorActionPreference = "Stop"

function B64([string]$s) {
    return [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($s))
}

# Base64-encoded UTF-8 paths (script file stays pure ASCII for Windows PowerShell 5.1).
$tauriDir = B64 "RDovU09OT1JBIOWjsOWxvy9Tb25vcmEtMC43LjAtbGlzdGVuaW5nLTIwMjYxMjEwMDAwNDE2LXBvcnRhYmxl"
$slintDir = B64 "RDovU09OT1JBIOWjsOWxvy9Tb25vcmEtU2xpbnQtMC44LjAtcG9ydGFibGU="
$backupDir = B64 "RDovU09OT1JBIOWjsOWxvy8ud29ya2J1ZGR5L2JhY2t1cC9zdGFydC1tZW51LTIwMjYxMjI2"
$zhShortcut = B64 "U09OT1JBIOWjsOWxvy5sbms="

$startDir = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
New-Item -ItemType Directory -Force -Path $backupDir | Out-Null

# Move the three old shortcuts out of the Start Menu into the backup folder (nothing deleted).
$oldNames = @("Sonora.lnk", "Sonora (2).lnk", $zhShortcut)
foreach ($name in $oldNames) {
    $old = Join-Path $startDir $name
    if (Test-Path -LiteralPath $old) {
        Move-Item -LiteralPath $old -Destination (Join-Path $backupDir $name) -Force
        Write-Output ("Moved old shortcut: " + $name)
    }
}

$shell = New-Object -ComObject WScript.Shell

$tauriExe = Join-Path $tauriDir "Sonora.exe"
$t = $shell.CreateShortcut((Join-Path $startDir "SonoraTauri.lnk"))
$t.TargetPath = $tauriExe
$t.WorkingDirectory = $tauriDir
$t.IconLocation = $tauriExe + ",0"
$t.Description = "Sonora Tauri 0.7.0"
$t.Save()
Write-Output ("Created SonoraTauri.lnk -> " + $tauriExe)

$slintExe = Join-Path $slintDir "Sonora-Slint.exe"
$s = $shell.CreateShortcut((Join-Path $startDir "SonoraSlint.lnk"))
$s.TargetPath = $slintExe
$s.WorkingDirectory = $slintDir
$s.IconLocation = $slintExe + ",0"
$s.Description = "Sonora Slint 0.8.0"
$s.Save()
Write-Output ("Created SonoraSlint.lnk -> " + $slintExe)

Write-Output "---- Start Menu Sonora shortcuts ----"
Get-ChildItem -LiteralPath $startDir -Filter "*onora*.lnk" | ForEach-Object { Write-Output $_.Name }
