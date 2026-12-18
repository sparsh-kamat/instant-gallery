<#
Drives Instant Gallery against the demo library, for Store screenshots and the
trailer. Sets IG_DB so the app only ever sees the demo index (never your real
folders), sizes the window so the client area is exactly 1920x1080, then runs
a list of steps.

  pwsh drive.ps1 -Exe path\instant-gallery.exe -DemoDb <work>\demo.db -OutDir out `
      -Steps "csize:1920,1080;top:;wait:6000;cshot:01" -ArgStr "--dark"

Steps are separated by ';' and are  name:args
  csize:W,H   set the client area size         top:        keep the window topmost
  wait:ms     sleep                            park:       move the cursor off the window
  cshot:name  save the client area as <OutDir>\name.png (PrintWindow, no title bar)
  mc:fx,fy    real mouse click at fraction of the client area (shows hover states)
  mm:fx,fy    real mouse move
  scroll:fx,fy,delta,count,ms   real wheel events (delta in wheel units, 120 = one notch)
  mdrag:fx0,fy0,fx1,fy1         real left-button drag
  vk:0x27     key press (virtual-key code, posted to the window)
  rec:file.mkv / recstop        start / stop an ffmpeg gdigrab recording of the client
                                area at 30 fps (needs -Ffmpeg), no mouse cursor drawn
The app log (RUST_LOG=info) goes to <OutDir>\log.txt.
#>
param(
    [Parameter(Mandatory)][string]$Exe,
    [Parameter(Mandatory)][string]$DemoDb,
    [Parameter(Mandatory)][string]$OutDir,
    [Parameter(Mandatory)][string]$Steps,
    [string]$ArgStr = '',
    [string]$Ffmpeg = 'ffmpeg'
)
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class W {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint flags);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern uint MapVirtualKey(uint code, uint type);
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
    [DllImport("user32.dll")] public static extern void mouse_event(uint f, int dx, int dy, uint d, UIntPtr e);
    public delegate bool EnumProc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, IntPtr l);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x, int y, int w, int hh, uint f);
    public static IntPtr MainOf(uint pid) {
        IntPtr best = IntPtr.Zero; long area = 0;
        EnumWindows((h, l) => {
            uint p; GetWindowThreadProcessId(h, out p);
            if (p == pid && IsWindowVisible(h)) {
                RECT r; GetWindowRect(h, out r);
                long a = (long)(r.R - r.L) * (r.B - r.T);
                if (a > area) { area = a; best = h; }
            }
            return true;
        }, IntPtr.Zero);
        return area > 200 * 200 ? best : IntPtr.Zero;
    }
}
"@
[W]::SetProcessDPIAware() | Out-Null
$env:IG_DB = $DemoDb
$env:RUST_LOG = 'info'
Remove-Item Env:IG_MOCK -ErrorAction SilentlyContinue
$ExeArgs = @($ArgStr.Split(' ') | Where-Object { $_ })
New-Item -ItemType Directory -Force $OutDir | Out-Null
$p = Start-Process -FilePath $Exe -ArgumentList $ExeArgs -PassThru -RedirectStandardError (Join-Path $OutDir 'log.txt')
$rec = $null
function Post-Key([IntPtr]$h, [int]$vk) {
    $scan = [W]::MapVirtualKey([uint32]$vk, 0)
    $down = [IntPtr](1 -bor ($scan -shl 16))
    $up = [IntPtr]([int64](1 -bor ($scan -shl 16)) -bor 0xC0000000L)
    [W]::PostMessage($h, 0x100, [IntPtr]$vk, $down) | Out-Null
    Start-Sleep -Milliseconds 40
    [W]::PostMessage($h, 0x101, [IntPtr]$vk, $up) | Out-Null
}
function To-Screen([IntPtr]$h, [double]$fx, [double]$fy, $cw, $ch) {
    $pt = New-Object W+POINT; $pt.X = [int]($cw * $fx); $pt.Y = [int]($ch * $fy)
    [W]::ClientToScreen($h, [ref]$pt) | Out-Null
    return $pt
}
try {
    $deadline = (Get-Date).AddSeconds(30)
    $h = [IntPtr]::Zero
    while ($h -eq [IntPtr]::Zero -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 100; $h = [W]::MainOf([uint32]$p.Id) }
    if ($h -eq [IntPtr]::Zero) { throw 'no window' }
    foreach ($step in $Steps.Split(';')) {
        if (-not $step) { continue }
        $kind, $arg = $step.Split(':', 2)
        $h2 = [W]::MainOf([uint32]$p.Id); if ($h2 -ne [IntPtr]::Zero) { $h = $h2 }
        $c = New-Object W+RECT; [W]::GetClientRect($h, [ref]$c) | Out-Null
        $cw = $c.R; $ch = $c.B
        switch ($kind) {
            'wait' { Start-Sleep -Milliseconds ([int]$arg) }
            'top' { [W]::SetWindowPos($h, [IntPtr](-1), 0, 0, 0, 0, 0x43) | Out-Null }
            'park' { [W]::SetCursorPos(5000, 5000) | Out-Null }
            'vk' { Post-Key $h ([Convert]::ToInt32($arg, 16)) }
            'csize' {
                $a = $arg.Split(','); $wr = New-Object W+RECT; $cr = New-Object W+RECT
                [W]::SetWindowPos($h, [IntPtr]::Zero, 0, 0, [int]$a[0] + 40, [int]$a[1] + 80, 0x14) | Out-Null; Start-Sleep -Milliseconds 500
                [W]::GetWindowRect($h, [ref]$wr) | Out-Null; [W]::GetClientRect($h, [ref]$cr) | Out-Null
                $nw = ($wr.R - $wr.L) - $cr.R + [int]$a[0]; $nh = ($wr.B - $wr.T) - $cr.B + [int]$a[1]
                [W]::SetWindowPos($h, [IntPtr]::Zero, 0, 0, $nw, $nh, 0x14) | Out-Null; Start-Sleep -Milliseconds 800
                [W]::GetClientRect($h, [ref]$cr) | Out-Null; [Console]::Error.WriteLine("CLIENT $($cr.R)x$($cr.B)")
            }
            'mm' { $a = $arg.Split(','); $pt = To-Screen $h ([double]$a[0]) ([double]$a[1]) $cw $ch; [W]::SetCursorPos($pt.X, $pt.Y) | Out-Null }
            'mc' {
                $a = $arg.Split(','); $pt = To-Screen $h ([double]$a[0]) ([double]$a[1]) $cw $ch
                [W]::SetForegroundWindow($h) | Out-Null; [W]::SetCursorPos($pt.X, $pt.Y) | Out-Null; Start-Sleep -Milliseconds 250
                [W]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 60; [W]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero)
            }
            'scroll' {
                $a = $arg.Split(','); $pt = To-Screen $h ([double]$a[0]) ([double]$a[1]) $cw $ch
                [W]::SetForegroundWindow($h) | Out-Null; [W]::SetCursorPos($pt.X, $pt.Y) | Out-Null; Start-Sleep -Milliseconds 200
                $d = [BitConverter]::ToUInt32([BitConverter]::GetBytes([int]$a[2]), 0)
                for ($i = 0; $i -lt [int]$a[3]; $i++) { [W]::mouse_event(0x800, 0, 0, $d, [UIntPtr]::Zero); Start-Sleep -Milliseconds ([int]$a[4]) }
            }
            'mdrag' {
                $a = $arg.Split(','); $p0 = To-Screen $h ([double]$a[0]) ([double]$a[1]) $cw $ch; $p1 = To-Screen $h ([double]$a[2]) ([double]$a[3]) $cw $ch
                [W]::SetForegroundWindow($h) | Out-Null; [W]::SetCursorPos($p0.X, $p0.Y) | Out-Null; Start-Sleep -Milliseconds 200
                [W]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 80
                for ($i = 1; $i -le 40; $i++) { [W]::SetCursorPos($p0.X + [int](($p1.X - $p0.X) * $i / 40), $p0.Y + [int](($p1.Y - $p0.Y) * $i / 40)) | Out-Null; Start-Sleep -Milliseconds 20 }
                [W]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero)
            }
            'rec' {
                $pt = To-Screen $h 0 0 $cw $ch
                $psi = New-Object System.Diagnostics.ProcessStartInfo
                $psi.FileName = $Ffmpeg; $psi.UseShellExecute = $false; $psi.RedirectStandardInput = $true; $psi.RedirectStandardError = $true; $psi.CreateNoWindow = $true
                $psi.Arguments = "-y -f gdigrab -framerate 30 -draw_mouse 0 -offset_x $($pt.X) -offset_y $($pt.Y) -video_size ${cw}x${ch} -i desktop -c:v libx264 -preset veryfast -crf 14 -pix_fmt yuv420p `"$arg`""
                $rec = [System.Diagnostics.Process]::Start($psi)
                Start-Sleep -Milliseconds 800
            }
            'recstop' { if ($rec) { $rec.StandardInput.WriteLine('q'); $rec.WaitForExit(20000) | Out-Null; $rec = $null } }
            'cshot' {
                $r = New-Object W+RECT; [W]::GetWindowRect($h, [ref]$r) | Out-Null
                $w = $r.R - $r.L; $hh = $r.B - $r.T
                $bmp = New-Object System.Drawing.Bitmap $w, $hh
                $g = [System.Drawing.Graphics]::FromImage($bmp)
                $hdc = $g.GetHdc(); [W]::PrintWindow($h, $hdc, 2) | Out-Null; $g.ReleaseHdc($hdc)
                $pt = New-Object W+POINT; [W]::ClientToScreen($h, [ref]$pt) | Out-Null
                $crop = $bmp.Clone((New-Object System.Drawing.Rectangle ($pt.X - $r.L), ($pt.Y - $r.T), $cw, $ch), $bmp.PixelFormat)
                $file = Join-Path $OutDir "$arg.png"
                $crop.Save($file, [System.Drawing.Imaging.ImageFormat]::Png); $g.Dispose(); $bmp.Dispose(); $crop.Dispose()
                "saved $file (client ${cw}x${ch})"
            }
        }
    }
} finally {
    if ($rec -and -not $rec.HasExited) { $rec.StandardInput.WriteLine('q'); $rec.WaitForExit(20000) | Out-Null }
    if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force }
}
