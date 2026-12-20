<#
.SYNOPSIS
  Writes the GitHub release notes for a tag from CHANGELOG.md.

.EXAMPLE
  ./scripts/release-notes.ps1 -Tag v0.2.1 -OutFile notes.md
  ./scripts/release-notes.ps1 -Tag v0.2.2 -Signed   # the exe was signed through SignPath
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Tag,
    [string]$OutFile = 'release-notes.md',
    [switch]$Signed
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
$policy = "[Code signing policy]($repo/blob/main/CODE_SIGNING_POLICY.md)"
if ($Signed) {
    $trust = "> [!NOTE]`n> The exe is signed (free code signing provided by SignPath.io, certificate by SignPath Foundation). For a new version Windows SmartScreen may still say it `"protected your PC`" until enough people have run it: choose **More info** and then **Run anyway**. $policy."
} else {
    $trust = "> [!NOTE]`n> This download is not code-signed, so Windows SmartScreen may say it `"protected your PC`". Choose **More info** and then **Run anyway**. Every build is made from this repository by GitHub Actions, and its checksum is listed in SHA256SUMS.txt. $policy."
}
$zip = "InstantGallery-$Tag-windows-x64.zip"
$setup = "InstantGallery-$Tag-setup.exe"
$notes = @"
## What's new

$changes

## Download

**Easiest: [get Instant Gallery from the Microsoft Store](https://apps.microsoft.com/detail/9P1SVT1P1V07)**. It updates automatically and shows no security warning.

Or download it from GitHub:

| File | What it is |
| --- | --- |
| [**$setup**]($repo/releases/download/$Tag/$setup) | Installer: installs for you only, no admin needed, adds Instant Gallery to Open with and Start. |
| [$exe]($repo/releases/download/$Tag/$exe) | Portable app. No installer: download and run it. |
| [$zip]($repo/releases/download/$Tag/$zip) | The same app with the license and readme. |
| [SHA256SUMS.txt]($repo/releases/download/$Tag/SHA256SUMS.txt) | Checksums to verify the downloads. |

Requires Windows 10 version 2004 or later, or Windows 11 (64-bit).

$trust

See the [full changelog]($repo/blob/main/CHANGELOG.md) for earlier versions.
"@
[IO.File]::WriteAllText([IO.Path]::GetFullPath($OutFile, (Get-Location).Path), $notes + "`n", (New-Object Text.UTF8Encoding $false))
Write-Host "Wrote $OutFile for $Tag"
