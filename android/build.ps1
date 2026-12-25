#requires -Version 7.2
[CmdletBinding()]
param(
    [string] $Sdk = $env:ANDROID_HOME,
    [string] $Tools = '36.0.0',
    [string] $SigningDir,
    [switch] $SkipNative,
    [switch] $Offline,
    [ValidateSet('arm64-v8a','x86_64')]
    [string[]] $Abi = @('arm64-v8a','x86_64')
)
$ErrorActionPreference = 'Stop'
if (!$Sdk) { $Sdk = $env:ANDROID_SDK_ROOT }
if (!$Sdk) { throw 'Set ANDROID_HOME or pass -Sdk.' }
$Sdk = (Resolve-Path -LiteralPath $Sdk).Path
$bin = Join-Path $Sdk "build-tools\$Tools"
$platform = Join-Path $Sdk 'platforms\android-36\android.jar'
$root = $PSScriptRoot
$out = Join-Path $root 'out'
$temp = Join-Path $out ("apk-" + [guid]::NewGuid().ToString('N').Substring(0,8))
$version = '0.10.0'
function Invoke-AndroidBuildTool([string]$executable, [string[]]$parameters) {
    & $executable @parameters
    if ($LASTEXITCODE -ne 0) { throw "$executable failed ($LASTEXITCODE)" }
}
if (!$SkipNative) {
    $ndk = Get-ChildItem -LiteralPath "$Sdk\ndk" -Directory | Sort-Object { [version]$_.Name } -Descending | Select-Object -First 1
    & "$root\native\build.ps1" -Ndk $ndk.FullName -Abi $Abi -Offline:$Offline
}
New-Item -ItemType Directory -Force -Path "$temp\classes", "$temp\gen", "$temp\dex", "$temp\tests" | Out-Null
$java = "$root\src\app\vitro\mobile"
Invoke-AndroidBuildTool javac @('-encoding','UTF-8','--release','8','-d',"$temp\tests","$java\Viewport.java","$java\SavedLogin.java","$root\tests\ViewportTest.java")
Invoke-AndroidBuildTool java @('-ea','-cp',"$temp\tests",'app.vitro.mobile.ViewportTest')
$aapt = "$bin\aapt2.exe"
$raw = "$temp\unsigned.apk"
Invoke-AndroidBuildTool $aapt @('compile','--dir',"$root\res",'-o',"$temp\res.zip")
Invoke-AndroidBuildTool $aapt @('link','-I',$platform,'--manifest',"$root\AndroidManifest.xml",
    '--min-sdk-version','30','--target-sdk-version','36','--version-code','1000','--version-name',$version,
    '--java',"$temp\gen",'-o',$raw,"$temp\res.zip")
$files = Get-ChildItem -LiteralPath "$root\src","$temp\gen" -Recurse -File -Filter '*.java' | Select-Object -ExpandProperty FullName
Invoke-AndroidBuildTool javac (@('-encoding','UTF-8','-Xlint:all','--release','8','-classpath',$platform,'-d',"$temp\classes") + $files)
Invoke-AndroidBuildTool jar @('cf',"$temp\classes.jar",'-C',"$temp\classes",'.')
Invoke-AndroidBuildTool "$bin\d8.bat" @('--release','--min-api','30','--lib',$platform,'--output',"$temp\dex","$temp\classes.jar")
$archive = [IO.Compression.ZipFile]::Open($raw, [IO.Compression.ZipArchiveMode]::Update)
try {
    $store = [IO.Compression.CompressionLevel]::NoCompression
    [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive,"$temp\dex\classes.dex",'classes.dex',$store) | Out-Null
    foreach ($arch in $Abi) {
        $so = "$out\jniLibs\$arch\libvitro_mobile.so"
        if ((Get-Item -LiteralPath $so).Length -lt 1000000) { throw "Incomplete $arch library" }
        [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive,$so,"lib/$arch/libvitro_mobile.so",$store) | Out-Null
    }
} finally { $archive.Dispose() }
$aligned = "$temp\aligned.apk"
Invoke-AndroidBuildTool "$bin\zipalign.exe" @('-P','16','-f','4',$raw,$aligned)
Invoke-AndroidBuildTool $aapt @('dump','badging',$aligned) | Select-String 'package:|sdkVersion|targetSdkVersion|native-code|uses-permission|launchable-activity'
if (!$SigningDir) { Write-Output "Unsigned package $aligned"; return }
if (![IO.Path]::IsPathFullyQualified($SigningDir)) { throw 'Specify an absolute -SigningDir outside the source tree.' }
$SigningDir = [IO.Path]::GetFullPath($SigningDir)
$repo = Split-Path -Parent $root
if ($SigningDir.StartsWith($repo + '\',[StringComparison]::OrdinalIgnoreCase)) { throw 'Keep the signing identity outside the repository.' }
New-Item -ItemType Directory -Force -Path $SigningDir | Out-Null
$ks = Join-Path $SigningDir 'vitro.p12'
$secret = Join-Path $SigningDir 'vitro.dpapi'
$signed = "$temp\Vitro-$version-Android.apk"
try {
    if (!(Test-Path -LiteralPath $ks) -and !(Test-Path -LiteralPath $secret)) {
        $env:VITRO_SIGN_PASS = [Convert]::ToBase64String([Security.Cryptography.RandomNumberGenerator]::GetBytes(32))
        $protected = ConvertTo-SecureString $env:VITRO_SIGN_PASS -AsPlainText -Force
        ConvertFrom-SecureString $protected | Set-Content -LiteralPath $secret -Encoding ascii
        Invoke-AndroidBuildTool keytool @('-genkeypair','-alias','vitro','-storetype','PKCS12','-keystore',$ks,
            '-storepass:env','VITRO_SIGN_PASS','-keyalg','RSA','-keysize','3072','-validity','10000','-dname','CN=Vitro Android')
    }
    if (!(Test-Path -LiteralPath $ks) -or !(Test-Path -LiteralPath $secret)) { throw 'Incomplete signing identity.' }
    $protected = Get-Content -LiteralPath $secret | ConvertTo-SecureString
    $env:VITRO_SIGN_PASS = [Net.NetworkCredential]::new('', $protected).Password
    Invoke-AndroidBuildTool "$bin\apksigner.bat" @('sign','--ks',$ks,'--ks-key-alias','vitro','--ks-pass','env:VITRO_SIGN_PASS',
        '--out',$signed,$aligned)
} finally { $env:VITRO_SIGN_PASS = $null }
Invoke-AndroidBuildTool "$bin\apksigner.bat" @('verify','--verbose','--print-certs',$signed)
Invoke-AndroidBuildTool "$bin\zipalign.exe" @('-c','-P','16','4',$signed)
Copy-Item -LiteralPath $signed -Destination $out -Force
Get-FileHash -LiteralPath "$out\Vitro-$version-Android.apk" | Format-List Path,Hash
