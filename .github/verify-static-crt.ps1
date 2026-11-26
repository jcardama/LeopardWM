#Requires -Version 5.1
# Usage: pwsh .github/verify-static-crt.ps1 [-RepoRoot <path>] [-Targets <string[]>]
param(
    [string]$RepoRoot = $env:GITHUB_WORKSPACE,
    [string[]]$Targets = @()
)

$ErrorActionPreference = "Stop"

if (-not $RepoRoot) {
    $RepoRoot = Split-Path -Parent $PSScriptRoot
}
$RepoRoot = (Resolve-Path -LiteralPath $RepoRoot).Path

if ($Targets.Count -eq 0) {
    $candidates = @("x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc")
    $Targets = $candidates | Where-Object { Test-Path (Join-Path $RepoRoot "target/$_/release/leopardwm.exe") }
    if ($Targets.Count -eq 0) {
        if (Test-Path (Join-Path $RepoRoot "target/release/leopardwm.exe")) {
            $Targets = @('')
        } else {
            throw "No built release executables found under $RepoRoot; build with 'cargo build --release' first"
        }
    }
}

function Assert-Range([long]$offset, [long]$size) {
    if ($offset -lt 0 -or $size -lt 0 -or $offset + $size -gt $bytes.Length) {
        throw "$relative has an invalid PE range at $offset (size $size)"
    }
}

function Read-U16([long]$offset) {
    Assert-Range $offset 2
    return [BitConverter]::ToUInt16($bytes, [int]$offset)
}

function Read-U32([long]$offset) {
    Assert-Range $offset 4
    return [BitConverter]::ToUInt32($bytes, [int]$offset)
}

function Convert-Rva([long]$rva, [long]$size) {
    foreach ($section in $sections) {
        $delta = $rva - $section.VirtualAddress
        if ($delta -ge 0 -and $delta + $size -le $section.RawSize) {
            $offset = $section.RawOffset + $delta
            Assert-Range $offset $size
            return $offset
        }
    }
    throw "$relative has an unmapped PE RVA: $rva"
}

function Read-DllName([long]$rva) {
    $offset = Convert-Rva $rva 1
    $end = $offset
    while ($end -lt $bytes.Length -and $bytes[$end] -ne 0) { $end++ }
    if ($end -eq $bytes.Length) { throw "$relative has an unterminated import name" }
    return [Text.Encoding]::ASCII.GetString($bytes, [int]$offset, [int]($end - $offset))
}

foreach ($target in $Targets) {
    $targetDir = if ([string]::IsNullOrEmpty($target)) { "target/release" } else { "target/$target/release" }
    foreach ($exe in @('leopardwm.exe', 'leopardwm-watchdog.exe', 'leopardwm-cli.exe', 'lwm.exe')) {
        $relative = "$targetDir/$exe"
        $path = Join-Path $RepoRoot $relative
        if (-not (Test-Path -LiteralPath $path)) {
            throw "$relative not found under $RepoRoot; build with 'cargo build --release' first"
        }
        $bytes = [IO.File]::ReadAllBytes($path)
        Assert-Range 0 64
        if ((Read-U16 0) -ne 0x5a4d) { throw "$relative has an invalid DOS signature" }
        $pe = Read-U32 0x3c
        Assert-Range $pe 24
        if ([Text.Encoding]::ASCII.GetString($bytes, [int]$pe, 4) -ne "PE`0`0") {
            throw "$relative has an invalid PE signature"
        }
        $sectionCount = Read-U16 ($pe + 6)
        $optionalSize = Read-U16 ($pe + 20)
        $optional = $pe + 24
        Assert-Range $optional $optionalSize
        $magic = Read-U16 $optional
        if ($magic -eq 0x20b) {
            $directoryOffset = 112
            $countOffset = 108
            Assert-Range ($optional + 24) 8
            $imageBase = [BitConverter]::ToUInt64($bytes, [int]($optional + 24))
        } elseif ($magic -eq 0x10b) {
            $directoryOffset = 96
            $countOffset = 92
            $imageBase = Read-U32 ($optional + 28)
        } else {
            throw "$relative has an unsupported PE optional-header magic: $magic"
        }
        if ($optionalSize -lt $directoryOffset) { throw "$relative has a truncated optional header" }
        $directoryCount = Read-U32 ($optional + $countOffset)
        if ($directoryCount -gt [math]::Floor(($optionalSize - $directoryOffset) / 8)) {
            throw "$relative has a truncated PE data directory"
        }
        $sections = @()
        $sectionTable = $optional + $optionalSize
        Assert-Range $sectionTable (40 * $sectionCount)
        for ($i = 0; $i -lt $sectionCount; $i++) {
            $section = $sectionTable + 40 * $i
            $sections += [pscustomobject]@{
                VirtualAddress = [long](Read-U32 ($section + 12))
                RawSize = [long](Read-U32 ($section + 16))
                RawOffset = [long](Read-U32 ($section + 20))
            }
        }
        foreach ($entry in @(@(1, 20), @(13, 32))) {
            $index = $entry[0]
            $descriptorSize = $entry[1]
            if ($directoryCount -le $index) { continue }
            $directory = $optional + $directoryOffset + 8 * $index
            $rva = Read-U32 $directory
            $size = Read-U32 ($directory + 4)
            if ($rva -eq 0 -and $size -eq 0) { continue }
            if ($rva -eq 0 -or $size -lt $descriptorSize) { throw "$relative has an invalid import directory" }
            $terminated = $false
            for ($position = 0; $position + $descriptorSize -le $size; $position += $descriptorSize) {
                $descriptor = Convert-Rva ([long]$rva + $position) $descriptorSize
                $empty = $true
                for ($field = 0; $field -lt $descriptorSize; $field += 4) {
                    if ((Read-U32 ($descriptor + $field)) -ne 0) { $empty = $false; break }
                }
                if ($empty) { $terminated = $true; break }
                $nameRva = if ($index -eq 1) { Read-U32 ($descriptor + 12) } else { Read-U32 ($descriptor + 4) }
                if ($index -eq 13 -and ((Read-U32 $descriptor) -band 1) -eq 0) {
                    $nameRva = [long]$nameRva - [long]$imageBase
                }
                if ($nameRva -le 0) { throw "$relative has an invalid import name RVA" }
                $name = Read-DllName $nameRva
                if ($name -match '^(vcruntime.*\.dll|msvcp.*\.dll|ucrtbase\.dll|api-ms-win-crt-.*\.dll)$') {
                    throw "$relative imports dynamic MSVC runtime DLL $name"
                }
            }
            if (-not $terminated) { throw "$relative has an unterminated import directory" }
        }
        Write-Host "$relative static CRT OK"
    }
}
