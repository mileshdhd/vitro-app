<#
  Runs the tests on a real Windows desktop: the ordinary ones, then every ignored test that needs a
  desktop, each alone and with a time limit.
#>
param([string] $Out = 'results/tests')

$ErrorActionPreference = 'Continue'
$ProgressPreference = 'SilentlyContinue'
New-Item -ItemType Directory -Force $Out | Out-Null
$summary = Join-Path $Out 'summary.txt'
Set-Content $summary "Tests, $(Get-Date -Format u)" -Encoding utf8
function Say([string] $text) { Write-Host $text; Add-Content $summary $text -Encoding utf8 }

function Save-Screen([string] $name) {
    try {
        Add-Type -AssemblyName System.Windows.Forms, System.Drawing
        $b = [System.Windows.Forms.SystemInformation]::VirtualScreen
        $bmp = [System.Drawing.Bitmap]::new($b.Width, $b.Height)
        $g = [System.Drawing.Graphics]::FromImage($bmp)
        $g.CopyFromScreen($b.Location, [System.Drawing.Point]::Empty, $b.Size)
        $bmp.Save((Join-Path (Resolve-Path $Out) "$name.png"))
        $g.Dispose(); $bmp.Dispose()
    } catch { Say "no picture of the screen: $($_.Exception.Message)" }
}

function Test-Program([string] $package) {
    $lines = cargo test --release --locked -p $package --no-run --message-format=json
    foreach ($line in $lines) {
        if ($line -notlike '*"executable":"*') { continue }
        $m = $line | ConvertFrom-Json
        if ($m.profile.test -and $m.executable) { [pscustomobject]@{ Name = $m.target.name; Kind = $m.target.kind[0]; Path = $m.executable; Folder = Split-Path $m.manifest_path } }
    }
}

# Runs a test program with a limit. Returns the last line that counts.
function Run([object] $program, [string[]] $arguments, [string] $log, [int] $seconds) {
    $file = Join-Path $Out "$log.txt"
    $p = Start-Process $program.Path -ArgumentList $arguments -WorkingDirectory $program.Folder -NoNewWindow -PassThru -RedirectStandardOutput $file -RedirectStandardError "$file.err"
    $null = $p.Handle
    $ended = $p.WaitForExit($seconds * 1000)
    if (-not $ended) { Save-Screen "$log-stuck"; Stop-Process -Id $p.Id -Force; Start-Sleep 1 }
    Get-Content "$file.err" -ErrorAction SilentlyContinue | Add-Content $file -Encoding utf8
    Remove-Item "$file.err" -Force -ErrorAction SilentlyContinue
    $result = Select-String -Path $file -Pattern '^test result: .*' | ForEach-Object { $_.Matches[0].Value } | Select-Object -Last 1
    $failed = Select-String -Path $file -Pattern '^test (\S+) .*FAILED|panicked at .*' | ForEach-Object { '      ' + $_.Line } | Select-Object -First 12
    $text = if (-not $ended) { "stopped after $seconds s" } elseif ($result) { $result } else { "ended with $($p.ExitCode)" }
    @($text) + @($failed) -join "`n"
}

Say ((Get-CimInstance Win32_OperatingSystem | Select-Object Caption, Version | Format-List | Out-String).Trim())
Say ((Get-CimInstance Win32_VideoController | Select-Object Name, CurrentHorizontalResolution, CurrentVerticalResolution | Format-List | Out-String).Trim())
Save-Screen 'desktop'

$core = @(Test-Program 'vitro-core')
$app = @(Test-Program 'vitro')
Say "`n== Ordinary tests"
foreach ($p in $core) { Say "$($p.Name) ($($p.Kind)): $(Run $p @('--color=never') "core-$($p.Name)" 400)" }
foreach ($p in $app) { Say "$($p.Name) ($($p.Kind)): $(Run $p @('--test-threads=1') "app-$($p.Name)" 400)" }

Say "`n== Tests that need a desktop, one by one"
$skip = 'fixture_process|iroh_|internet_|numeric_code|room_can_add_then_remove_internet|six_guests_share_one_internet'
foreach ($p in $app) {
    $names = & $p.Path --ignored --list 2>$null | Where-Object { $_ -match '^(\S+): test$' } | ForEach-Object { $_ -replace ': test$' }
    foreach ($name in $names | Where-Object { $_ -notmatch $skip }) {
        $log = 'desktop-' + ($name -replace '.*::')
        Say "$name`: $(Run $p @('--ignored', '--exact', '--nocapture', '--test-threads=1', $name) $log 150)"
    }
}
exit 0
