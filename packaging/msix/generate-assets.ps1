<#
Regenerates the MSIX logo PNGs in packaging/msix/Assets from assets/icon.svg.
The SVG is rasterised once by headless Microsoft Edge (transparent background)
and every size is then resampled from that master with System.Drawing.
Run from anywhere: pwsh packaging/msix/generate-assets.ps1
#>
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
$root = Resolve-Path (Join-Path $PSScriptRoot '..\..')
$svg = Get-Content (Join-Path $root 'assets\icon.svg') -Raw
$out = Join-Path $PSScriptRoot 'Assets'
New-Item -ItemType Directory -Force $out | Out-Null

$edge = @('C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe',
          'C:\Program Files\Microsoft\Edge\Application\msedge.exe') | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $edge) { throw 'Microsoft Edge not found (needed to rasterise the SVG).' }

# The icon artwork sits inside an 8px margin of the 256 viewBox; crop to the
# rounded square so "full icon" really fills the canvas.
$tmp = Join-Path ([IO.Path]::GetTempPath()) ('igicon-' + [guid]::NewGuid())
New-Item -ItemType Directory $tmp | Out-Null
$cropped = $svg -replace 'viewBox="0 0 256 256" width="256" height="256"', 'viewBox="8 8 240 240" width="1024" height="1024"'
$html = Join-Path $tmp 'icon.html'
Set-Content $html "<!DOCTYPE html><html><body style=`"margin:0;background:transparent`">$cropped</body></html>" -Encoding utf8
$master = Join-Path $tmp 'master.png'
& $edge --headless=new --disable-gpu --hide-scrollbars --default-background-color=00000000 `
    --window-size=1024,1024 "--screenshot=$master" ([uri]$html).AbsoluteUri | Out-Null
for ($i = 0; $i -lt 50 -and -not (Test-Path $master); $i++) { Start-Sleep -Milliseconds 200 }
if (-not (Test-Path $master)) { throw 'Edge did not produce the master PNG.' }
$m = [System.Drawing.Image]::FromFile($master)
if ($m.Width -lt 1000 -or $m.Height -lt 1000) { Write-Warning "Master is $($m.Width)x$($m.Height); expected 1024x1024" }

function New-Logo([string]$name, [int]$w, [int]$h, [double]$fill) {
    # $fill = fraction of the shorter canvas side that the icon occupies, centred.
    $bmp = New-Object System.Drawing.Bitmap $w, $h, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.Clear([System.Drawing.Color]::Transparent)
    $g.InterpolationMode = 'HighQualityBicubic'; $g.SmoothingMode = 'HighQuality'
    $g.PixelOffsetMode = 'HighQuality'; $g.CompositingQuality = 'HighQuality'
    $s = [math]::Round([math]::Min($w, $h) * $fill)
    $g.DrawImage($m, [int](($w - $s) / 2), [int](($h - $s) / 2), [int]$s, [int]$s)
    $g.Dispose()
    $bmp.Save((Join-Path $out $name), [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
}

# Square 44x44 (app list, taskbar): icon fills most of the tile.
foreach ($sc in 100, 125, 150, 200, 400) { $d = [int](44 * $sc / 100); New-Logo "Square44x44Logo.scale-$sc.png" $d $d 0.92 }
# targetsize + unplated variants: the full icon, edge to edge.
foreach ($t in 16, 24, 32, 48, 256) {
    New-Logo "Square44x44Logo.targetsize-$t.png" $t $t 1.0
    New-Logo "Square44x44Logo.targetsize-${t}_altform-unplated.png" $t $t 1.0
}
# Medium tile: icon ~66% of the tile with breathing room.
foreach ($sc in 100, 125, 150, 200, 400) { $d = [int](150 * $sc / 100); New-Logo "Square150x150Logo.scale-$sc.png" $d $d 0.66 }
# Wide tile: icon centred, ~66% of the height.
foreach ($sc in 100, 200) { New-Logo "Wide310x150Logo.scale-$sc.png" (310 * $sc / 100) (150 * $sc / 100) 0.66 }
# Store logo (package listing).
foreach ($sc in 100, 200) { $d = 50 * $sc / 100; New-Logo "StoreLogo.scale-$sc.png" $d $d 0.92 }

$m.Dispose()
Remove-Item -Recurse -Force $tmp
Get-ChildItem $out -Filter *.png | Measure-Object | ForEach-Object { "Generated $($_.Count) PNGs in $out" }
