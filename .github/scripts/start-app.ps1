# Start the app on a real Windows desktop and check that its window opens
# and stays open: as a user would, with the software renderer forced, and
# where OpenGL fails, when the app has to switch renderers by itself. Takes
# a screenshot of each.
param([Parameter(Mandatory)][string]$Exe)
$ErrorActionPreference = 'Stop'

Add-Type -AssemblyName System.Drawing
Add-Type @'
using System;
using System.Text;
using System.Runtime.InteropServices;
public static class Win {
    public delegate bool Each(IntPtr h, IntPtr p);
    [StructLayout(LayoutKind.Sequential)] public struct Rect { public int L, T, R, B; }
    [DllImport("user32.dll")] public static extern bool EnumWindows(Each f, IntPtr p);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out Rect r);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
}
'@
[void][Win]::SetProcessDPIAware()

$Exe = (Resolve-Path $Exe).Path
$name = [IO.Path]::GetFileNameWithoutExtension($Exe)
$shots = Split-Path $Exe
$data = Join-Path $env:APPDATA 'PLO5 Equity Lab'

# visible windows of the app; it may have started a second copy of itself
function Get-AppWindows {
    $ids = @(Get-Process -Name $name -ErrorAction SilentlyContinue | ForEach-Object Id)
    $found = [Collections.Generic.List[object]]::new()
    [void][Win]::EnumWindows({
        param($h, $p)
        $id = [uint32]0
        [void][Win]::GetWindowThreadProcessId($h, [ref]$id)
        if (($ids -contains [int]$id) -and [Win]::IsWindowVisible($h)) {
            $t = [Text.StringBuilder]::new(200); $c = [Text.StringBuilder]::new(200)
            [void][Win]::GetWindowText($h, $t, 200); [void][Win]::GetClassName($h, $c, 200)
            $found.Add([pscustomobject]@{ Handle = $h; Id = $id; Title = "$t"; Class = "$c" })
        }
        $true
    }, [IntPtr]::Zero)
    $found
}

function Test-Start([string]$label, [bool]$gpuFails = $false) {
    $first = Start-Process $Exe -PassThru
    $w = $null
    foreach ($i in 1..60) {
        Start-Sleep -Milliseconds 500
        $all = @(Get-AppWindows)
        if ($all | Where-Object Class -eq '#32770') { throw "${label}: the app showed an error message instead of its window" }
        $w = $all | Where-Object Title -eq 'PLO5 Equity Lab' | Select-Object -First 1
        if ($w) { break }
    }
    if (-not $w) { throw "${label}: no window after 30 seconds" }
    Start-Sleep 6
    if (-not (Get-Process -Id $w.Id -ErrorAction SilentlyContinue)) { throw "${label}: the app closed by itself" }

    # is something drawn? A blank window has one colour
    [void][Win]::SetForegroundWindow($w.Handle)
    Start-Sleep 1
    $r = New-Object Win+Rect
    [void][Win]::GetWindowRect($w.Handle, [ref]$r)
    $bmp = [Drawing.Bitmap]::new($r.R - $r.L, $r.B - $r.T)
    [Drawing.Graphics]::FromImage($bmp).CopyFromScreen($r.L, $r.T, 0, 0, $bmp.Size)
    $bmp.Save((Join-Path $shots "screenshot-$label.png"))
    $colours = [Collections.Generic.HashSet[int]]::new()
    for ($y = 40; $y -lt $bmp.Height - 10; $y += 7) {
        for ($x = 10; $x -lt $bmp.Width - 10; $x += 7) { [void]$colours.Add($bmp.GetPixel($x, $y).ToArgb()) }
    }
    $gpu = Join-Path $data 'renderer.txt'
    $state = if (Test-Path $gpu) { (Get-Content $gpu) -join ' ' } else { 'no GPU failure recorded' }
    $state += if ($w.Id -eq $first.Id) { ', first process' } else { ', restarted itself' }
    $libs = (Get-Process -Id $w.Id).Modules | Where-Object ModuleName -match '^(opengl|libEGL|libGLES|atio|d3d|dxgi|vulkan|.*gallium|osmesa|openglon12)' | ForEach-Object FileName
    $state += ", graphics libraries: $(if ($libs) { $libs -join ' ' } else { 'none' })"
    Write-Host "::notice title=Windows start ($label)::window $($bmp.Width)x$($bmp.Height), $($colours.Count) colours sampled, $state"
    if ($colours.Count -lt 50) { throw "${label}: the window is blank" }
    if ($gpuFails -and $w.Id -eq $first.Id) { throw "${label}: OpenGL did not fail, so this shows nothing" }
    if ($gpuFails -and $state -notmatch 'failures=1 ') { throw "${label}: the GPU failure was not recorded" }
    Get-Process -Name $name | Stop-Process -Force
    Start-Sleep 1
}

Test-Start 'default'
$env:SLINT_BACKEND = 'winit-software'
Test-Start 'software'
Remove-Item Env:SLINT_BACKEND

# OpenGL comes from opengl32.dll or else libEGL.dll: name a missing file for
# the first, and put a broken file next to a copy of the app for the second
$dir = Join-Path $env:RUNNER_TEMP 'no-opengl'
[void](New-Item -ItemType Directory -Force $dir)
$Exe = (Copy-Item $Exe $dir -PassThru).FullName
Set-Content (Join-Path $dir 'libEGL.dll') 'not a library'
Set-Content (Join-Path $dir 'atioglxx.dll') 'not a library'
$env:GLUTIN_WGL_OPENGL_DLL = 'no-such-library.dll'
Test-Start 'no-opengl' $true
