<#
  Starts the finished Vitro.exe on a real Windows desktop and takes pictures: the first page, the VPN
  window, a VPN network with the real Wintun driver, and the same window after the network was
  deleted. The clicks go to fixed places of the 1000 x 680 and 600 x 625 windows at 100 %. Before
  that the program starts several times in a row: its window has to come every time. The last line
  of the report is "verdict: good" or "verdict: bad".
#>
param(
    [Parameter(Mandatory)] [string] $Exe,
    [string] $Out = 'results/app'
)

$ErrorActionPreference = 'Continue'
$ProgressPreference = 'SilentlyContinue'
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path
$report = Join-Path $Out 'app.txt'
Set-Content $report "The program on a real desktop, $(Get-Date -Format u)" -Encoding utf8
function Say([string] $text) { Write-Host $text; Add-Content $report $text -Encoding utf8 }

Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class Desk {
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
    delegate bool Each(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] static extern bool EnumWindows(Each f, IntPtr l);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] static extern bool GetClientRect(IntPtr h, out RECT r);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowTextW(IntPtr h, StringBuilder text, int n);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int w, int ht, uint flags);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint f, uint x, uint y, uint d, UIntPtr e);
    [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    // The window with this title that a person sees. The icon near the clock has a hidden one with
    // the same title, so FindWindow is not enough.
    public static IntPtr Find(string title) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((h, l) => {
            var text = new StringBuilder(64);
            GetWindowTextW(h, text, 64);
            RECT r;
            if (text.ToString() != title || !IsWindowVisible(h) || !GetClientRect(h, out r) || r.Right < 300) return true;
            found = h;
            return false;
        }, IntPtr.Zero);
        return found;
    }
}
'@

function Save-Screen([string] $name) {
    $b = [System.Windows.Forms.SystemInformation]::VirtualScreen
    $bmp = [System.Drawing.Bitmap]::new($b.Width, $b.Height)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.CopyFromScreen($b.Location, [System.Drawing.Point]::Empty, $b.Size)
    $bmp.Save((Join-Path $Out "$name.png"))
    $g.Dispose(); $bmp.Dispose()
}

function Wait-Window([string] $title, [int] $seconds) {
    for ($i = 0; $i -lt $seconds * 4; $i++) {
        $h = [Desk]::Find($title)
        if ($h -ne [IntPtr]::Zero) { return $h }
        Start-Sleep -Milliseconds 250
    }
    [IntPtr]::Zero
}

function Click([IntPtr] $window, [int] $x, [int] $y) {
    $p = [Desk+POINT]::new(); $p.X = $x; $p.Y = $y
    [void][Desk]::ClientToScreen($window, [ref] $p)
    [void][Desk]::SetCursorPos($p.X, $p.Y)
    Start-Sleep -Milliseconds 150
    [Desk]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 60
    [Desk]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 400
}

# Tells whether the VPN adapter is there with an address of its network.
function Show-Adapter([string] $when) {
    $up = $false
    $a = Get-NetAdapter -Name 'Vitro*' -IncludeHidden -ErrorAction SilentlyContinue
    if (-not $a) { Say "$when`: no Vitro adapter" }
    foreach ($x in $a) {
        $ip = (Get-NetIPAddress -InterfaceIndex $x.ifIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue).IPAddress -join ', '
        Say "$when`: adapter '$($x.Name)' ($($x.InterfaceDescription)) $($x.Status), address $ip"
        if ($ip -like '*10.201.*') { $up = $true }
    }
    $up
}

# Starts the program with new settings and returns the seconds until its window came, or nothing.
# Without OpenGL the program starts a second copy of itself: the log tells when the window is there.
function Start-Vitro([string] $data, [int] $seconds) {
    Remove-Item $data -Recurse -Force -ErrorAction SilentlyContinue
    $clock = [Diagnostics.Stopwatch]::StartNew()
    [void](Start-Process $Exe -ArgumentList '--data-dir', $data -PassThru)
    while ($clock.Elapsed.TotalSeconds -lt $seconds) {
        if ((Get-Content "$data\vitro.log" -Raw -ErrorAction SilentlyContinue) -match 'window opened') { return $clock.Elapsed.TotalSeconds }
        Start-Sleep -Milliseconds 50
    }
}

$bad = [System.Collections.Generic.List[string]]::new()
$times = foreach ($i in 1..8) {
    $data = Join-Path ([IO.Path]::GetTempPath()) "vitro-app-start-$i"
    $took = Start-Vitro $data 30
    if ($null -eq $took) {
        Say "start $i`: no window"
        Save-Screen "0-start-$i"
        Get-Content "$data\vitro.log" -ErrorAction SilentlyContinue | ForEach-Object { Say "    $_" }
        $bad.Add("no window at start $i")
    } else { '{0:n1}' -f $took }
    Get-Process Vitro -ErrorAction SilentlyContinue | Stop-Process -Force
    Start-Sleep 1
}
Say "seconds until the window came, start after start: $($times -join ', ')"

$data = Join-Path ([IO.Path]::GetTempPath()) 'vitro-app-check'
[void](Start-Vitro $data 60)
Start-Sleep 8
$main = Wait-Window 'Vitro' 10
$owner = 0u
[void][Desk]::GetWindowThreadProcessId($main, [ref] $owner)
Say "main window: $(if ($main -ne [IntPtr]::Zero) { "open, process $owner" } else { 'not found' })"
if ($main -eq [IntPtr]::Zero) { $bad.Add('no window') }
[void][Desk]::SetWindowPos($main, [IntPtr]::Zero, 0, 0, 0, 0, 0x41)
[void][Desk]::SetForegroundWindow($main)
Start-Sleep 5
Save-Screen '1-home'
[void](Show-Adapter 'before')

# What runs as Vitro, to explain a window that did not come.
function Show-Processes {
    Get-CimInstance Win32_Process -Filter "Name='Vitro.exe'" | ForEach-Object { Say "    process $($_.ProcessId) of $($_.ParentProcessId): $($_.CommandLine)" }
}

# The button of the VPN lies under a text whose height depends on the network: try the places in turn.
$vpn = [IntPtr]::Zero
foreach ($y in 523, 508, 538, 553, 493) {
    Click $main 161 $y
    $vpn = Wait-Window 'Vitro VPN' 5
    if ($vpn -ne [IntPtr]::Zero) { Say "VPN window: open (button at $y)"; break }
    Say "VPN window: not there after a click at $y"
    Show-Processes
    Save-Screen "2-click-at-$y"
}
if ($vpn -eq [IntPtr]::Zero) {
    $bad.Add('no VPN window')
    Get-Content "$data\vitro.log" | Select-Object -Last 8 | ForEach-Object { Say "    $_" }
    # The same start without the button, to see where it ends.
    $token = [Convert]::ToHexString([Security.Cryptography.RandomNumberGenerator]::GetBytes(16)).ToLower()
    $stop = [Threading.EventWaitHandle]::new($false, 'ManualReset', "Local\Vitro.VPN.Exit.$token")
    $show = [Threading.EventWaitHandle]::new($false, 'AutoReset', "Local\Vitro.VPN.Show.$token")
    $run = Start-Process $Exe -ArgumentList '--vpn-window', $owner, 'ru', $token, '--dx' -PassThru
    $direct = Wait-Window 'Vitro VPN' 8
    Say "started without the button: window $(if ($direct -ne [IntPtr]::Zero) { 'open' } else { 'not found' }), process $(if ($run.HasExited) { "ended with $($run.ExitCode)" } else { 'running' })"
    Show-Processes
    Save-Screen '2-without-the-button'
    [void]$stop.Set()
    Start-Sleep 3
}
else {
    [void][Desk]::SetWindowPos($vpn, [IntPtr]::Zero, 200, 0, 0, 0, 0x41)
    Start-Sleep 2
    Save-Screen '2-vpn'
    # The name, then "Create network".
    Click $vpn 299 193
    [System.Windows.Forms.SendKeys]::SendWait('Test')
    Start-Sleep 1
    Click $vpn 299 389
    # The question whether the network may use the relay of iroh.
    Start-Sleep 1
    Save-Screen '3-vpn-relay'
    Click $vpn 353 396
    $up = $false
    for ($i = 0; $i -lt 8 -and -not $up; $i++) { Start-Sleep 5; $up = Show-Adapter "after $(5 * $i + 5) s" }
    if (-not $up) { $bad.Add('no VPN network') }
    Start-Sleep 5
    Save-Screen '4-vpn-network'
    # "Delete network" at the top, then the same words in the question.
    Click $vpn 518 40
    Start-Sleep 1
    Save-Screen '5-vpn-question'
    Click $vpn 242 380
    Start-Sleep 8
    Save-Screen '6-vpn-deleted'
    if (Show-Adapter 'network deleted') { $bad.Add('the adapter is still there') }
}
$alive = Get-Process -Id $owner -ErrorAction SilentlyContinue
Say "main program after the VPN: $(if ($alive) { 'running' } else { 'gone' })"
if (-not $alive) { $bad.Add('the program is gone') }
if ($vpn -ne [IntPtr]::Zero) { [void][Desk]::PostMessageW($vpn, 0x10, [IntPtr]::Zero, [IntPtr]::Zero); Start-Sleep 4 }
if ($alive) { Stop-Process -Id $owner -Force; Start-Sleep 6 }
# The VPN window ends together with the main one.
Get-Process Vitro -ErrorAction SilentlyContinue | ForEach-Object { Say "still running: $($_.Id)"; $bad.Add('a process stayed'); Stop-Process $_ -Force }
if (Show-Adapter 'at the end') { $bad.Add('the adapter stayed') }
if (Test-Path "$data\vitro.log") { Copy-Item "$data\vitro.log" (Join-Path $Out 'vitro.log') }
Say "verdict: $(if ($bad.Count) { "bad, $($bad -join '; ')" } else { 'good' })"
exit 0
