# Start the app on a real Windows desktop and check that its window opens
# and stays open, as is and with the software renderer forced (with a
# screenshot of each), then change a setting and restart it through the
# interface that screen readers use.
param([Parameter(Mandatory)][string]$Exe)
$ErrorActionPreference = 'Stop'
if (-not $env:CI) { throw 'This replaces the settings of the app: for CI only.' }

Add-Type -AssemblyName System.Drawing, UIAutomationClient, UIAutomationTypes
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

function Wait-Window([string]$label) {
    foreach ($i in 1..60) {
        Start-Sleep -Milliseconds 500
        $all = @(Get-AppWindows)
        if ($all | Where-Object Class -eq '#32770') { throw "${label}: the app showed an error message instead of its window" }
        $w = $all | Where-Object Title -eq 'PLO5 Equity Lab' | Select-Object -First 1
        if ($w) { return $w }
    }
    throw "${label}: no window after 30 seconds"
}

# the control with this spoken name
function Find-Control($w, [string]$label, [int]$seconds = 20) {
    $by = [Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::NameProperty, $label)
    foreach ($i in 1..($seconds * 2)) {
        $e = [Windows.Automation.AutomationElement]::FromHandle($w.Handle).FindFirst([Windows.Automation.TreeScope]::Descendants, $by)
        if ($e) { return $e }
        Start-Sleep -Milliseconds 500
    }
}

# press it, or select it if it is one of several choices
function Use-Control($w, [string]$label) {
    $e = Find-Control $w $label
    if (-not $e) { throw "no control named '$label'" }
    $p = $null
    if ($e.TryGetCurrentPattern([Windows.Automation.InvokePattern]::Pattern, [ref]$p)) { $p.Invoke() }
    elseif ($e.TryGetCurrentPattern([Windows.Automation.SelectionItemPattern]::Pattern, [ref]$p)) { $p.Select() }
    elseif ($e.TryGetCurrentPattern([Windows.Automation.TogglePattern]::Pattern, [ref]$p)) { $p.Toggle() }
    else { throw "'$label' cannot be pressed; it offers: $($e.GetSupportedPatterns().ProgrammaticName -join ', ')" }
}

function Test-Start([string]$label) {
    [void](Start-Process $Exe)
    $w = Wait-Window $label
    Start-Sleep 6
    if (-not (Get-Process -Id $w.Id -ErrorAction SilentlyContinue)) { throw "${label}: the app closed by itself" }

    # is something drawn? A blank window has one colour
    [void][Win]::SetForegroundWindow($w.Handle)
    Start-Sleep 1
    $r = New-Object Win+Rect
    [void][Win]::GetWindowRect($w.Handle, [ref]$r)
    $bmp = [Drawing.Bitmap]::new($r.R - $r.L, $r.B - $r.T)
    [Drawing.Graphics]::FromImage($bmp).CopyFromScreen($r.L, $r.T, 0, 0, $bmp.Size)
    $bmp.Save((Join-Path (Split-Path $Exe) "screenshot-$label.png"))
    $colours = [Collections.Generic.HashSet[int]]::new()
    for ($y = 40; $y -lt $bmp.Height - 10; $y += 7) {
        for ($x = 10; $x -lt $bmp.Width - 10; $x += 7) { [void]$colours.Add($bmp.GetPixel($x, $y).ToArgb()) }
    }
    $gpu = Join-Path $data 'renderer.txt'
    $state = if (Test-Path $gpu) { (Get-Content $gpu) -join ' ' } else { 'no GPU failure recorded' }
    Write-Host "::notice title=Windows start ($label)::window $($bmp.Width)x$($bmp.Height), $($colours.Count) colours sampled, $state"
    if ($colours.Count -lt 50) { throw "${label}: the window is blank" }
    Get-Process -Name $name | Stop-Process -Force
    Start-Sleep 1
}

Test-Start 'default'
$env:SLINT_BACKEND = 'winit-software'
Test-Start 'software'
Remove-Item Env:SLINT_BACKEND

# Work it the way a screen reader does: with software drawing chosen, pick
# the GPU and restart. That must give a new process with a new window.
[void](New-Item -ItemType Directory -Force $data)
Set-Content (Join-Path $data 'state.json') '{"settings":{"view":3,"renderer":2}}'
$first = Start-Process $Exe -PassThru
$w = Wait-Window 'restart'
Use-Control $w 'GPU'
Use-Control $w 'Restart to apply'
if (-not $first.WaitForExit(15000)) { throw 'restart: the first copy is still running' }
$new = Wait-Window 'restart'
if ($new.Id -eq $first.Id) { throw 'restart: no new copy' }
$text = @('Now drawing with the GPU.', 'Now drawing without the GPU: its driver offers no OpenGL 2. Every start checks again.') |
    Where-Object { Find-Control $new $_ 10 }
if (-not $text) { throw 'restart: Settings does not say what draws the window' }
Write-Host "::notice title=Windows restart::a new copy opened; Settings says: $text"
Get-Process -Name $name | Stop-Process -Force
