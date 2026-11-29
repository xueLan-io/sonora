[CmdletBinding(SupportsShouldProcess = $true)]
param()

$ErrorActionPreference = 'Stop'
$projectDir = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$backendDir = Join-Path $projectDir 'src-tauri'
$backendPrefix = $backendDir.TrimEnd('\') + '\'
if (-not (Test-Path -LiteralPath (Join-Path $backendDir 'Cargo.toml') -PathType Leaf)) {
    throw 'The project Cargo.toml is missing. Nothing was removed.'
}

# Only Cargo outputs are eligible. Never clean deliveries or application profiles.
$targets = @('target', 'target-final')
$caches = @()
foreach ($name in $targets) {
    $candidate = Join-Path $backendDir $name
    if (-not (Test-Path -LiteralPath $candidate)) { continue }
    $resolved = (Resolve-Path -LiteralPath $candidate).ProviderPath
    if (-not $resolved.StartsWith($backendPrefix, [StringComparison]::OrdinalIgnoreCase) -or
        -not [string]::Equals($resolved, [IO.Path]::GetFullPath($candidate), [StringComparison]::OrdinalIgnoreCase)) {
        throw "Refusing a path outside the expected build directory: $resolved"
    }
    $rootItem = Get-Item -LiteralPath $resolved -Force
    if (-not $rootItem.PSIsContainer -or ($rootItem.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Refusing a non-directory or reparse point: $resolved"
    }
    $marker = Join-Path $resolved 'CACHEDIR.TAG'
    if (-not (Test-Path -LiteralPath $marker -PathType Leaf) -or
        (Get-Content -LiteralPath $marker -TotalCount 1) -ne 'Signature: 8a477f597d28d172789f06886806bc55') {
        throw "Refusing a directory without the Cargo cache signature: $resolved"
    }

    # Inspect each directory before descending, so links are never followed.
    $pending = [Collections.Generic.Stack[IO.DirectoryInfo]]::new()
    $pending.Push($rootItem)
    $bytes = [int64]0
    $files = 0
    while ($pending.Count -gt 0) {
        foreach ($item in $pending.Pop().EnumerateFileSystemInfos()) {
            if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
                throw "Refusing a build cache containing a reparse point: $($item.FullName)"
            }
            if ($item.Attributes -band [IO.FileAttributes]::Directory) {
                $pending.Push([IO.DirectoryInfo]$item)
            } else {
                if ($item.Name -match '(?i)\.(redb|sqlite|sqlite3|lrc)$|\.sonora\.lyrics\.json$|^portable\.flag$') {
                    throw "Refusing a build cache containing application data: $($item.FullName)"
                }
                $bytes += ([IO.FileInfo]$item).Length
                $files++
            }
        }
    }
    $caches += [pscustomobject]@{ Path = $resolved; Bytes = $bytes; Files = $files }
}

if ($caches.Count -eq 0) {
    Write-Output 'No build caches to remove.'
    return
}

# Keep read-only process discovery independent of -WhatIf, including module import.
$processes = & { $WhatIfPreference = $false; Get-CimInstance Win32_Process }
$running = @($processes | Where-Object {
    if ($_.Name -match '^(cargo|rustc|rustdoc)\.exe$') { return $true }
    $processPath = $_.ExecutablePath
    if ($processPath) {
        foreach ($cache in $caches) {
            if ($processPath.StartsWith(($cache.Path + '\'), [StringComparison]::OrdinalIgnoreCase)) { return $true }
        }
    }
    return $false
})
if ($running.Count -gt 0) {
    throw 'Close Rust build tools and players running from build caches before cleaning.'
}

$removedBytes = [int64]0
foreach ($cache in $caches) {
    if ($PSCmdlet.ShouldProcess($cache.Path, "Remove Cargo cache ($($cache.Files) files, $($cache.Bytes) bytes)")) {
        Remove-Item -LiteralPath $cache.Path -Recurse -Force
        if (Test-Path -LiteralPath $cache.Path) { throw "The build cache still exists: $($cache.Path)" }
        $removedBytes += $cache.Bytes
        Write-Output "Removed: $($cache.Path)"
    }
}
Write-Output ('Removed build-cache file size: {0:N2} GiB ({1} bytes).' -f ($removedBytes / 1GB), $removedBytes)
