<#
  Starts the finished Vitro.exe on a real Windows desktop and takes pictures: the first page, the VPN
  window, a VPN network with the real Wintun driver, and the same window after the network was
  deleted. The clicks go to fixed places of the 1000 x 680 and 600 x 625 windows at 100 %.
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
public static class Desk {
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindowW(string cls, string title);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int w, int ht, uint flags);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint f, uint x, uint y, uint d, UIntPtr e);
    [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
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
        $h = [Desk]::FindWindowW([NullString]::Value, $title)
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

function Show-Adapter([string] $when) {
    $a = Get-NetAdapter -Name 'Vitro*' -IncludeHidden -ErrorAction SilentlyContinue
    if ($a) { foreach ($x in $a) { Say "$when`: adapter '$($x.Name)' ($($x.InterfaceDescription)) $($x.Status), address $((Get-NetIPAddress -InterfaceIndex $x.ifIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue).IPAddress -join ', ')" } }
    else { Say "$when`: no Vitro adapter" }
}

$data = Join-Path ([IO.Path]::GetTempPath()) 'vitro-app-check'
Remove-Item $data -Recurse -Force -ErrorAction SilentlyContinue
$run = Start-Process $Exe -ArgumentList '--data-dir', $data -PassThru
$main = Wait-Window 'Vitro' 30
Say "main window: $(if ($main -ne [IntPtr]::Zero) { 'open' } else { 'not found' })"
[void][Desk]::SetWindowPos($main, [IntPtr]::Zero, 0, 0, 0, 0, 0x41)
[void][Desk]::SetForegroundWindow($main)
Start-Sleep 12
Save-Screen '1-home'
Show-Adapter 'before'

# The button of the VPN lies under a text whose height depends on the network: try the places in turn.
$vpn = [IntPtr]::Zero
foreach ($y in 523, 508, 493, 478, 463, 538, 553) {
    Click $main 161 $y
    $vpn = Wait-Window 'Vitro VPN' 4
    if ($vpn -ne [IntPtr]::Zero) { Say "VPN window: open (button at $y)"; break }
}
if ($vpn -eq [IntPtr]::Zero) { Say 'VPN window: not found'; Save-Screen '2-no-vpn-window' }
else {
    [void][Desk]::SetWindowPos($vpn, [IntPtr]::Zero, 200, 0, 0, 0, 0x41)
    Start-Sleep 2
    Save-Screen '2-vpn'
    Click $vpn 299 193
    [System.Windows.Forms.SendKeys]::SendWait('Test')
    Start-Sleep 1
    Click $vpn 299 389
    Start-Sleep 25
    Save-Screen '3-vpn-network'
    Show-Adapter 'network created'
}
$alive = -not $run.HasExited
Say "main program after the VPN: $(if ($alive) { 'running' } else { "ended with $($run.ExitCode)" })"
if ($vpn -ne [IntPtr]::Zero) { [void][Desk]::PostMessageW($vpn, 0x10, [IntPtr]::Zero, [IntPtr]::Zero); Start-Sleep 4; Save-Screen '4-vpn-close' }
if ($alive) { Stop-Process $run -Force; Start-Sleep 6 }
Get-Process Vitro -ErrorAction SilentlyContinue | ForEach-Object { Say "still running: $($_.Id)"; Stop-Process $_ -Force }
Show-Adapter 'at the end'
if (Test-Path "$data\vitro.log") { Copy-Item "$data\vitro.log" (Join-Path $Out 'vitro.log') }
exit 0
