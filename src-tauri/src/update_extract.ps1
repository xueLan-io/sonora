param([Parameter(Mandatory=$true)][string]$Archive, [Parameter(Mandatory=$true)][string]$Destination)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = [IO.Compression.ZipFile]::OpenRead($Archive)
try {
    if ($zip.Entries.Count -gt 8000) { throw '更新包文件过多' }
    $seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    [long]$total = 0
    foreach ($entry in $zip.Entries) {
        $name = $entry.FullName
        if ($name.Length -gt 220 -or $name.Contains('\') -or $name.Contains(':') -or $name.StartsWith('/') -or $name -match '[\x00-\x1f]' -or ($entry.ExternalAttributes -band 0xf0000000) -eq 0xa0000000) { throw '更新包含非法路径或链接' }
        foreach ($part in $name.TrimEnd('/').Split('/')) {
            if (!$part -or $part -eq '.' -or $part -eq '..' -or $part.EndsWith('.') -or $part.EndsWith(' ') -or $part -match '^(CON|PRN|AUX|NUL|COM[0-9]|LPT[0-9])(\.|$)') { throw '更新包含不安全文件名' }
        }
        if (!$seen.Add($name.TrimEnd('/'))) { throw '更新包含重复路径' }
        if ($name -ne 'sonora-update.json' -and !$name.StartsWith('payload/', [StringComparison]::Ordinal)) { throw '这不是声屿专用更新包' }
        $total += $entry.Length
        if ($total -gt 2147483648 -or $entry.Length -gt 1073741824) { throw '更新包解压体积超出限制' }
    }
    foreach ($entry in $zip.Entries) {
        if ($entry.FullName.EndsWith('/')) { continue }
        $target = [IO.Path]::Combine($Destination, $entry.FullName.Replace('/', [IO.Path]::DirectorySeparatorChar))
        [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($target)) | Out-Null
        [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $target, $false)
    }
} finally { $zip.Dispose() }
