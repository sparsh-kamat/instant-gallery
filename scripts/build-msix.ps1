<#
.SYNOPSIS
  Builds the Instant Gallery MSIX package (dist\InstantGallery_<ver>_x64.msix).

.DESCRIPTION
  Builds the release exe, stages it with the manifest template and assets,
  fills the identity placeholders, generates resources.pri and packs with
  makeappx. The package is unsigned unless -SignWithDevCert is given; the
  Microsoft Store signs submissions itself.

  The identity defaults are FAKE test values. For a Store submission pass the
  values from Partner Center (Product management > Product identity).

.PARAMETER SignWithDevCert
  Local sideload testing only: creates or reuses a self-signed code-signing
  certificate in CurrentUser\My whose subject equals -Publisher and signs the
  package with it. The certificate is not installed or trusted anywhere else.
#>
[CmdletBinding()]
param(
    [string]$IdentityName = 'InstantGallery.Dev',
    [string]$Publisher = 'CN=InstantGalleryDev',
    [string]$PublisherDisplayName = 'Instant Gallery (dev)',
    [string]$OutDir,
    [switch]$SignWithDevCert,
    [switch]$SkipBuild
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if (-not $OutDir) { $OutDir = Join-Path $root 'dist' }
New-Item -ItemType Directory -Force $OutDir | Out-Null
$OutDir = (Resolve-Path $OutDir).Path

function Find-SdkTool([string]$name) {
    $cmd = Get-Command $name -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
    $hit = Get-ChildItem $kits -Directory -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match '^10\.' } | Sort-Object { [version]$_.Name } -Descending |
        ForEach-Object { Join-Path $_.FullName "x64\$name" } | Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $hit) { throw "$name not found. Install the Windows 10/11 SDK." }
    return $hit
}
$makeappx = Find-SdkTool 'makeappx.exe'
$makepri = Find-SdkTool 'makepri.exe'

Push-Location $root
try {
    if (-not $SkipBuild) {
        cargo build --release -p instant-gallery --locked
        if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
    }
    $meta = cargo metadata --format-version 1 --no-deps --locked | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed' }
    $pkg = $meta.packages | Where-Object { $_.name -eq 'instant-gallery' } | Select-Object -First 1
    $exe = Join-Path $meta.target_directory 'release\instant-gallery.exe'
    if (-not (Test-Path $exe)) { throw "Release exe not found at $exe" }
} finally { Pop-Location }

if ($pkg.version -notmatch '^(\d+)\.(\d+)\.(\d+)') { throw "Unexpected version '$($pkg.version)'" }
$msixVersion = "$($Matches[1]).$($Matches[2]).$($Matches[3]).0"   # Store requires revision 0

$layout = Join-Path ([IO.Path]::GetTempPath()) ('ig-msix-' + [guid]::NewGuid())
New-Item -ItemType Directory $layout | Out-Null
try {
    Copy-Item $exe (Join-Path $layout 'instant-gallery.exe')
    Copy-Item (Join-Path $root 'LICENSE') $layout
    Copy-Item (Join-Path $root 'packaging\msix\Assets') (Join-Path $layout 'Assets') -Recurse

    $esc = { param($s) [Security.SecurityElement]::Escape($s) }
    $xml = Get-Content (Join-Path $root 'packaging\msix\AppxManifest.xml') -Raw
    $xml = $xml.Replace('{{IDENTITY_NAME}}', (& $esc $IdentityName)).
        Replace('{{PUBLISHER}}', (& $esc $Publisher)).
        Replace('{{PUBLISHER_DISPLAY_NAME}}', (& $esc $PublisherDisplayName)).
        Replace('{{VERSION}}', $msixVersion)
    if ($xml -match '\{\{[A-Z_]+\}\}') { throw 'Unfilled placeholder left in manifest' }
    [IO.File]::WriteAllText((Join-Path $layout 'AppxManifest.xml'), $xml, (New-Object Text.UTF8Encoding $false))

    # resources.pri so scale-/targetsize- qualified assets resolve.
    $priCfg = Join-Path $layout 'priconfig.xml'
    & $makepri createconfig /cf $priCfg /dq en-US /pv 10.0.0 /o | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'makepri createconfig failed' }
    # Single package, not a bundle: keep every scale in one resources.pri
    # instead of splitting them into resource packs that never get installed.
    $cfg = [xml](Get-Content $priCfg -Raw)
    $cfg.SelectNodes('//packaging') | ForEach-Object { [void]$_.ParentNode.RemoveChild($_) }
    $cfg.Save($priCfg)
    & $makepri new /pr $layout /cf $priCfg /mn (Join-Path $layout 'AppxManifest.xml') /of (Join-Path $layout 'resources.pri') /o | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'makepri new failed' }
    Remove-Item $priCfg

    $msix = Join-Path $OutDir "InstantGallery_$($pkg.version)_x64.msix"
    & $makeappx pack /d $layout /p $msix /o | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'makeappx pack failed' }
} finally {
    Remove-Item -Recurse -Force $layout -ErrorAction SilentlyContinue
}

if ($SignWithDevCert) {
    $signtool = Find-SdkTool 'signtool.exe'
    $cert = Get-ChildItem Cert:\CurrentUser\My | Where-Object { $_.Subject -eq $Publisher -and $_.NotAfter -gt (Get-Date) -and
        ($_.EnhancedKeyUsageList.ObjectId -contains '1.3.6.1.5.5.7.3.3') } | Select-Object -First 1
    if (-not $cert) {
        $cert = New-SelfSignedCertificate -Type Custom -Subject $Publisher -KeyUsage DigitalSignature `
            -FriendlyName 'Instant Gallery dev signing' -CertStoreLocation 'Cert:\CurrentUser\My' `
            -TextExtension @('2.5.29.37={text}1.3.6.1.5.5.7.3.3', '2.5.29.19={text}')
        Write-Host "Created self-signed certificate $($cert.Thumbprint) in CurrentUser\My"
    }
    & $signtool sign /fd SHA256 /sha1 $cert.Thumbprint $msix
    if ($LASTEXITCODE -ne 0) { throw 'signtool sign failed' }
    Write-Host 'Signed with a self-signed dev certificate (not trusted by Windows until you trust it yourself).'
}

$f = Get-Item $msix
Write-Host ("Built {0} ({1:N1} MB), version {2}, identity {3}" -f $f.FullName, ($f.Length / 1MB), $msixVersion, $IdentityName)
if ($env:GITHUB_OUTPUT) { "msix=$($f.FullName)" | Out-File -FilePath $env:GITHUB_OUTPUT -Append -Encoding utf8 }
