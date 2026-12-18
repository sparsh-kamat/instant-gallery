<#
.SYNOPSIS
  Writes the GitHub release notes for a tag from CHANGELOG.md.

.EXAMPLE
  ./scripts/release-notes.ps1 -Tag v0.2.1 -OutFile notes.md
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Tag,
    [string]$OutFile = 'release-notes.md'
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$version = $Tag.TrimStart('v')
$repo = 'https://github.com/sparsh-kamat/instant-gallery'

# The CHANGELOG section for this version, without its own heading.
$lines = Get-Content (Join-Path $root 'CHANGELOG.md') -Encoding utf8
$start = -1
for ($i = 0; $i -lt $lines.Count; $i++) {
    if ($lines[$i] -match "^## \[$([regex]::Escape($version))\]") { $start = $i + 1; break }
}
if ($start -lt 0) { throw "CHANGELOG.md has no section for $version" }
$section = New-Object System.Collections.Generic.List[string]
for ($i = $start; $i -lt $lines.Count; $i++) {
    if ($lines[$i] -match '^## \[' -or $lines[$i] -match '^\[[^\]]+\]: ') { break }
    # "### Added" -> "#### Added" so it sits under "What's new".
    $section.Add(($lines[$i] -replace '^### ', '#### '))
}
$changes = ($section -join "`n").Trim()

$exe = "InstantGallery-$Tag-windows-x64.exe"
$zip = "InstantGallery-$Tag-windows-x64.zip"
$notes = @"
## What's new

$changes

## Download

| File | What it is |
| --- | --- |
| [**$exe**]($repo/releases/download/$Tag/$exe) | The app. No installer: download and run it. |
| [$zip]($repo/releases/download/$Tag/$zip) | The same app with the license and readme. |
| [SHA256SUMS.txt]($repo/releases/download/$Tag/SHA256SUMS.txt) | Checksums to verify the downloads. |

Requires Windows 10 version 2004 or later, or Windows 11 (64-bit).

> [!NOTE]
> The download is not code-signed yet, so Windows SmartScreen may say it "protected your PC". Choose **More info** and then **Run anyway**. Every build is made from this repository by GitHub Actions, and its checksum is listed in SHA256SUMS.txt.

See the [full changelog]($repo/blob/main/CHANGELOG.md) for earlier versions.
"@
[IO.File]::WriteAllText((Join-Path (Get-Location) $OutFile), $notes + "`n", (New-Object Text.UTF8Encoding $false))
Write-Host "Wrote $OutFile for $Tag"
