<#
  Checks finished programs with Microsoft Defender on a GitHub runner.

  The runner image switches most of Defender off. This script turns it on with the settings of a home
  PC: the cloud part is on, and an unknown program may be sent to Microsoft for a look. The source and
  the programs are public, so nothing private leaves. Then it
    1. scans every file of the folder on demand, which changes nothing,
    2. unpacks every archive with the real-time protection on, as a person does, starts the program
       and looks whether Defender takes the file away,
    3. waits and looks again, because a verdict of the cloud can come minutes later.

  The archives have to be ZIP files with Vitro.exe at the top. The last line of the report is
  "verdict: clean", "verdict: found <names>" or "verdict: incomplete <what did not work>". A clean
  verdict needs the real-time protection and the cloud: the alarm of 0.11.0 came from them.
#>
param(
    [Parameter(Mandatory)] [string] $Folder,
    [string] $Report = 'results/defender.txt',
    [int] $RunSeconds = 25,
    [int] $WaitSeconds = 180
)

$ErrorActionPreference = 'Continue'
$ProgressPreference = 'SilentlyContinue'
New-Item -ItemType Directory -Force (Split-Path $Report) | Out-Null
Set-Content $Report "Microsoft Defender, $(Get-Date -Format u)" -Encoding utf8
function Say([string] $text) { Write-Host $text; Add-Content $Report $text -Encoding utf8 }

function Find-Tool {
    $newest = Get-ChildItem "$env:ProgramData\Microsoft\Windows Defender\Platform" -Directory -ErrorAction SilentlyContinue |
        Sort-Object { [version]($_.Name -replace '-.*$') } -Descending |
        ForEach-Object { Join-Path $_.FullName 'MpCmdRun.exe' } | Where-Object { Test-Path $_ } | Select-Object -First 1
    if ($newest) { $newest } else { "$env:ProgramFiles\Windows Defender\MpCmdRun.exe" }
}

function Show-State {
    Say ((Get-MpComputerStatus | Select-Object AMServiceEnabled, AMRunningMode, AMEngineVersion, AMProductVersion, AntivirusEnabled,
        RealTimeProtectionEnabled, OnAccessProtectionEnabled, IoavProtectionEnabled, BehaviorMonitorEnabled, AntivirusSignatureVersion,
        AntivirusSignatureLastUpdated | Format-List | Out-String).Trim())
    Say ((Get-MpPreference | Select-Object MAPSReporting, SubmitSamplesConsent, CloudBlockLevel, DisableBlockAtFirstSeen, PUAProtection,
        ExclusionPath | Format-List | Out-String).Trim())
}

Say "`n== Before"
Say ((Get-CimInstance Win32_OperatingSystem | Select-Object Caption, Version | Format-List | Out-String).Trim())
Show-State

# The cloud part gives most of the verdicts that end in !ml. "Block at first sight" needs the sending of samples.
Set-MpPreference -MAPSReporting Advanced -SubmitSamplesConsent SendSafeSamples -DisableBlockAtFirstSeen $false -PUAProtection Enabled -DisableArchiveScanning $false
& (Find-Tool) -SignatureUpdate 2>&1 | Out-String | ForEach-Object { Say $_.Trim() }
$tool = Find-Tool

Say "`n== After"
Show-State

$found = [System.Collections.Generic.SortedSet[string]]::new()
$missing = [System.Collections.Generic.List[string]]::new()
function Scan([string] $file, [switch] $trial) {
    $text = & $tool -Scan -ScanType 3 -File $file -DisableRemediation 2>&1 | Out-String
    $code = $LASTEXITCODE
    $names = [regex]::Matches($text, '(?m)^\s*Threat\s*:\s*(\S+)') | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique
    if ($names -and -not $trial) { foreach ($n in $names) { [void]$found.Add("$n in $(Split-Path $file -Leaf)") } }
    $verdict = if ($names) { $names -join ', ' } elseif ($code -eq 0) { 'clean' } else { "code $code`n$text" }
    Say ("{0,-40} {1,11:N0}  {2}  {3}" -f (Split-Path $file -Leaf), (Get-Item $file).Length, (Get-FileHash $file).Hash.Substring(0, 12).ToLower(), $verdict)
}

Say "`n== Scan on demand, nothing is changed"
$work = 'C:\vitro-scan'
New-Item -ItemType Directory -Force $work | Out-Null
# The harmless standard test file shows that the scan works. In two parts, or this script itself is an alarm.
$test = Join-Path $work 'eicar.com'
[IO.File]::WriteAllText($test, 'X5O!P%@AP[4\PZX54(P^)7CC)7}$EICAR-STANDARD-' + 'ANTIVIRUS-TEST-FILE!$H+H*')
Scan $test -trial
Remove-Item $test -Force
foreach ($file in Get-ChildItem $Folder -File | Sort-Object Name) {
    Scan $file.FullName
    if ($file.Extension -eq '.zip') {
        $to = Join-Path $work $file.BaseName
        Expand-Archive $file.FullName $to -Force
        foreach ($exe in Get-ChildItem $to -Filter *.exe) {
            $named = Join-Path $to "$($file.BaseName).exe"
            Move-Item $exe.FullName $named
            Scan $named
        }
    }
}
Remove-Item $work -Recurse -Force

Say "`n== As a person does it: real-time protection on, unpack, start"
# Defender stops for a while when it takes a new version of itself: ask until everything is on.
$on = $false
for ($i = 0; $i -lt 36 -and -not $on; $i++) {
    if ((Get-Service WinDefend).Status -ne 'Running') { Start-Service WinDefend -ErrorAction SilentlyContinue }
    Get-MpPreference -ErrorAction SilentlyContinue | ForEach-Object { $_.ExclusionPath } | Where-Object { $_ } | ForEach-Object { Remove-MpPreference -ExclusionPath $_ -ErrorAction SilentlyContinue }
    Set-MpPreference -DisableRealtimeMonitoring $false -DisableIOAVProtection $false -DisableBehaviorMonitoring $false -DisableScriptScanning $false -ErrorAction SilentlyContinue
    Start-Sleep 5
    $s = Get-MpComputerStatus -ErrorAction SilentlyContinue
    $on = $s.AMServiceEnabled -and $s.RealTimeProtectionEnabled -and $s.OnAccessProtectionEnabled -and $s.BehaviorMonitorEnabled -and -not (Get-MpPreference).ExclusionPath
}
Show-State
if (-not $on) { $missing.Add('real-time protection') }
$tool = Find-Tool
for ($i = 0; $i -lt 6; $i++) {
    $cloud = (& $tool -ValidateMapsConnection 2>&1 | Out-String).Trim()
    if ($cloud -match 'successfully established') { break }
    Start-Sleep 10
}
Say $cloud
if ($cloud -notmatch 'successfully established') { $missing.Add('cloud') }
# The test file again, now for the real-time protection: it has to disappear or to be refused.
New-Item -ItemType Directory -Force 'C:\Vitro-check' | Out-Null
# Defender can need a moment after it was switched on: write the file again until it is noticed.
$caught = $false
for ($i = 1; $i -le 12 -and -not $caught; $i++) {
    $test = "C:\Vitro-check\eicar-$i.com"
    try { [IO.File]::WriteAllText($test, 'X5O!P%@AP[4\PZX54(P^)7CC)7}$EICAR-STANDARD-' + 'ANTIVIRUS-TEST-FILE!$H+H*') } catch {}
    Start-Sleep 5
    $caught = try { [IO.File]::ReadAllText($test).Length -eq 0 } catch { $true }
    if (-not $caught) { Remove-Item $test -Force -ErrorAction SilentlyContinue }
}
Say "test file under the real-time protection: $(if ($caught) { "taken away (file $($i - 1))" } else { 'not noticed' })"
if (-not $caught) { $missing.Add('alarm for the test file') }

function Look([string] $exe) {
    if (-not (Test-Path $exe)) { return 'gone' }
    try { $s = [IO.File]::OpenRead($exe); $n = $s.Read([byte[]]::new(4096), 0, 4096); $s.Dispose(); "there ($n bytes read)" } catch { "blocked: $($_.Exception.Message)" }
}

$programs = [ordered]@{}
foreach ($file in Get-ChildItem $Folder -File -Filter *.zip | Sort-Object Name) {
    $to = "C:\Vitro-check\$($file.BaseName)"
    try { Expand-Archive $file.FullName $to -Force -ErrorAction Stop } catch { Say "$($file.BaseName): unpacking failed: $($_.Exception.Message)" }
    $exe = Join-Path $to 'Vitro.exe'
    $programs[$file.BaseName] = $exe
    # A second copy with the mark of a download: the cloud looks harder at those.
    $marked = Join-Path $to 'downloaded.exe'
    if (Test-Path $exe) {
        Copy-Item $exe $marked -ErrorAction SilentlyContinue
        Set-Content $marked -Stream Zone.Identifier -Value "[ZoneTransfer]`r`nZoneId=3" -ErrorAction SilentlyContinue
        [void](Look $marked)
    }
    Start-Sleep 15
    $line = "$($file.BaseName): after unpacking $(Look $exe)"
    if (Test-Path $exe) {
        try {
            $run = Start-Process $exe -ArgumentList '--data-dir', "$to\data" -PassThru -ErrorAction Stop
            Start-Sleep $RunSeconds
            # Without OpenGL the program starts a second copy of itself and ends.
            $line += if (Get-Process Vitro -ErrorAction SilentlyContinue) { ", ran $RunSeconds s" } else { ", ended with $($run.ExitCode)" }
            Get-Process Vitro -ErrorAction SilentlyContinue | Stop-Process -Force
        } catch { $line += ", start refused: $($_.Exception.Message)" }
        Start-Sleep 5
        $line += ", then $(Look $exe)"
    }
    Say $line
}

Say "`n== $WaitSeconds seconds later"
Start-Sleep $WaitSeconds
foreach ($name in $programs.Keys) {
    foreach ($exe in $programs[$name], (Join-Path (Split-Path $programs[$name]) 'downloaded.exe')) {
        if (Test-Path $exe) { Scan $exe } else { Say "$name`: $(Split-Path $exe -Leaf) is gone"; [void]$found.Add("gone: $name/$(Split-Path $exe -Leaf)") }
    }
}

Say "`n== What Defender wrote down"
Say ((Get-MpThreat | Select-Object ThreatName, SeverityID, IsActive, Resources | Format-List | Out-String).Trim())
Say ((Get-MpThreatDetection | Select-Object InitialDetectionTime, ActionSuccess, ProcessName, Resources | Format-List | Out-String).Trim())
Say "`nverdict: $(if ($found.Count) { "found $($found -join '; ')" } elseif ($missing.Count) { "incomplete $($missing -join '; ')" } else { 'clean' })"
exit 0
