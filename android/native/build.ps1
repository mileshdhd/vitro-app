[CmdletBinding()]
param(
    [string] $Ndk = $env:ANDROID_NDK_HOME,
    [ValidateSet("arm64-v8a", "x86_64")]
    [string[]] $Abi = @("arm64-v8a", "x86_64"),
    [ValidateRange(24, 35)]
    [int] $Api = 24,
    [switch] $Offline
)

$ErrorActionPreference = "Stop"
if (!$Ndk) { $Ndk = $env:ANDROID_NDK_ROOT }
if (!$Ndk) {
    $sdk = if ($env:ANDROID_HOME) { $env:ANDROID_HOME } else { $env:ANDROID_SDK_ROOT }
    if ($sdk) {
        $Ndk = Get-ChildItem -Directory -LiteralPath (Join-Path $sdk "ndk") |
            Sort-Object { [version]$_.Name } -Descending |
            Select-Object -First 1 -ExpandProperty FullName
    }
}
if (!$Ndk) { throw "Specify -Ndk or set ANDROID_NDK_HOME to the Android NDK directory." }
$tools = (Resolve-Path -LiteralPath (Join-Path $Ndk "toolchains\llvm\prebuilt\windows-x86_64\bin")).Path
$clang = Join-Path $tools "clang.exe"
if (!(Test-Path -LiteralPath $clang -PathType Leaf)) { throw "NDK clang.exe not found at $tools" }
$out = Join-Path (Split-Path -Parent $PSScriptRoot) "out"
$targetDir = Join-Path $out "native-target"
$temp = Join-Path $targetDir "tmp"
New-Item -ItemType Directory -Path $temp -Force | Out-Null
$manifest = Join-Path $PSScriptRoot "Cargo.toml"
foreach ($architecture in $Abi) {
    $target = if ($architecture -eq "arm64-v8a") { "aarch64-linux-android" } else { "x86_64-linux-android" }
    $short = $target.Replace("-", "_")
    $cargoPrefix = "CARGO_TARGET_" + $short.ToUpperInvariant()
    $flags = "--target=$target$Api"
    $settings = @{
        "TEMP" = $temp
        "TMP" = $temp
        "TMPDIR" = $temp
        "CC_$short" = $clang
        "CXX_$short" = (Join-Path $tools "clang++.exe")
        "CFLAGS_$short" = $flags
        "CXXFLAGS_$short" = $flags
        "AR_$short" = (Join-Path $tools "llvm-ar.exe")
        "$($cargoPrefix)_LINKER" = $clang
        "$($cargoPrefix)_RUSTFLAGS" = "-C link-arg=$flags -C link-arg=-Wl,-z,max-page-size=16384"
    }
    $saved = @{}
    try {
        foreach ($key in $settings.Keys) {
            $saved[$key] = [Environment]::GetEnvironmentVariable($key, "Process")
            [Environment]::SetEnvironmentVariable($key, $settings[$key], "Process")
        }
        $options = @("build", "--release", "--manifest-path", $manifest, "--target-dir", $targetDir, "--target", $target)
        if (Test-Path -LiteralPath (Join-Path $PSScriptRoot "Cargo.lock")) { $options += "--locked" }
        if ($Offline) { $options += "--offline" }
        & cargo @options
        if ($LASTEXITCODE -ne 0) { throw "Rust build failed for $target" }
        $dest = Join-Path $out "jniLibs\$architecture"
        New-Item -ItemType Directory -Path $dest -Force | Out-Null
        Copy-Item -LiteralPath (Join-Path $targetDir "$target\release\libvitro_mobile.so") -Destination $dest -Force
        Write-Output "Built $dest\libvitro_mobile.so"
    } finally {
        foreach ($key in $saved.Keys) {
            [Environment]::SetEnvironmentVariable($key, $saved[$key], "Process")
        }
    }
}
