$ErrorActionPreference='Stop'
$android=Split-Path -Parent $PSScriptRoot
$target=Join-Path $android 'out\host-native'
$manifest=Join-Path $android 'native\Cargo.toml'
New-Item -ItemType Directory -Path "$target\debug\smoke" -Force | Out-Null
& javac --release 8 -encoding UTF-8 -d "$target\debug\smoke" "$android\src\app\vitro\mobile\Bridge.java" "$PSScriptRoot\BridgeSmoke.java"
if ($LASTEXITCODE) { throw 'javac failed' }
& cargo build --locked --offline --manifest-path $manifest --target-dir $target --lib --example jvm
if ($LASTEXITCODE) { throw 'JNI fixture build failed' }
& "$target\debug\examples\jvm.exe"
if ($LASTEXITCODE) { throw 'JNI test failed' }
