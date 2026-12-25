<#
  Runs the tests on a real Windows desktop: the ordinary ones, then every ignored test that needs a
  desktop, each alone and with a time limit. The tests with a real browser run again, several times,
  in Chrome and in Edge.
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

function Test-Program([string] $package, [string[]] $with = @()) {
    $lines = cargo test --release --locked -p $package @with --no-run --message-format=json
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
    if (-not $ended) { Save-Screen "$log-stuck"; Stop-Process -Id $p.Id -Force }
    # The windows of a failed test stay open and hold its log.
    Get-Process -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $program.Path } | Stop-Process -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 300
    Get-Content "$file.err" -ErrorAction SilentlyContinue | Add-Content $file -Encoding utf8
    Remove-Item "$file.err" -Force -ErrorAction SilentlyContinue
    $result = Select-String -Path $file -Pattern '^test result: .*' | ForEach-Object { $_.Matches[0].Value } | Select-Object -Last 1
    $failed = Select-String -Path $file -Pattern '^test \S+ .*FAILED|panicked at .*|^attempt \d+: ' -CaseSensitive |
        ForEach-Object { '      ' + $_.Line.Substring(0, [Math]::Min(400, $_.Line.Length)) } | Select-Object -First 12
    $text = if (-not $ended) { "stopped after $seconds s" } elseif ($result) { $result } else { "ended with $($p.ExitCode)" }
    @($text) + @($failed) -join "`n"
}

# Every program of the runner has administrator rights. Vitro does not offer such windows to a guest,
# so the tests are told to take their own ones all the same.
$env:VITRO_TEST_LENIENT = '1'

Say ((Get-CimInstance Win32_OperatingSystem | Select-Object Caption, Version | Format-List | Out-String).Trim())
Say ((Get-CimInstance Win32_VideoController | Select-Object Name, CurrentHorizontalResolution, CurrentVerticalResolution | Format-List | Out-String).Trim())
Save-Screen 'desktop'

$core = @(Test-Program 'vitro-core' @('--features', 'internet'))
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

# The public network of iroh is not ours: a failure here has to be read, it need not be a fault of Vitro.
Say "`n== The permanent code over the public iroh network"
foreach ($p in $core | Where-Object { $_.Kind -eq 'test' }) {
    $name = 'computers::internet_code_and_access_outlive_a_restart'
    Say "$name`: $(Run $p @('--ignored', '--exact', '--nocapture', '--test-threads=1', $name) 'online-code' 150)"
    Get-Content (Join-Path $Out 'online-code.txt') | Where-Object { $_ -match '^(code ready|a whole visit)' } | ForEach-Object { Say "      $_" }
}

Say "`n== A guest and the host in one browser, again and again"
$browsers = @{
    chrome = "$env:ProgramFiles\Google\Chrome\Application\chrome.exe"
    edge   = "${env:ProgramFiles(x86)}\Microsoft\Edge\Application\msedge.exe"
}
foreach ($browser in $browsers.Keys | Sort-Object) {
    $env:VITRO_TEST_BROWSER = $browsers[$browser]
    if (-not (Test-Path $env:VITRO_TEST_BROWSER)) { Say "$browser`: not installed"; continue }
    Say "$browser $((Get-Item $env:VITRO_TEST_BROWSER).VersionInfo.ProductVersion)"
    foreach ($round in 1..3) {
        foreach ($p in $app) { Say "  $round`: $(Run $p @('--ignored', '--nocapture', '--test-threads=1', 'covered_browser_test') "browser-$browser-$round" 150)" }
    }
}
exit 0
