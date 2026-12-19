# Lumo 2.0 za Android, build na Windows-u: pravi APK za 64-bitne (arm64-v8a) i 32-bitne
# (armeabi-v7a) uredjaje + univerzalni APK. Pokretanje: dupli klik na build.cmd (ili .\build.ps1).
# Dodatni Gradle argumenti se prosledjuju dalje (npr. .\build.ps1 -Pabis=arm64-v8a ili -PskipRust).
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot

function Fail($msg) { Write-Host $msg -ForegroundColor Red; exit 1 }

function Invoke-Native([string]$failMsg, [scriptblock]$cmd) {
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & $cmd
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $prev
    }
    if ($code -ne 0) { Fail $failMsg }
}

# Android SDK
if (-not $env:ANDROID_HOME -or -not (Test-Path $env:ANDROID_HOME)) {
    $env:ANDROID_HOME = Join-Path $env:LOCALAPPDATA 'Android\Sdk'
}
if (-not (Test-Path $env:ANDROID_HOME)) {
    Fail 'Nije pronadjen Android SDK. Instaliraj Android Studio i prodji pocetni vodic (SDK ide u %LOCALAPPDATA%\Android\Sdk).'
}
$env:ANDROID_SDK_ROOT = $env:ANDROID_HOME
$ndk = Join-Path $env:ANDROID_HOME 'ndk'
if (-not (Test-Path $ndk) -or -not (Get-ChildItem $ndk -ErrorAction SilentlyContinue)) {
    Fail 'U SDK-u nema NDK-a. Android Studio -> Settings -> Languages & Frameworks -> Android SDK -> SDK Tools -> NDK (Side by side).'
}
"sdk.dir=$($env:ANDROID_HOME -replace '\\','/')" | Set-Content -Encoding ASCII local.properties

# Java: JDK iz Android Studija ako JAVA_HOME nije zadat
if (-not $env:JAVA_HOME -or -not (Test-Path $env:JAVA_HOME)) {
    foreach ($j in @("$env:ProgramFiles\Android\Android Studio\jbr", "$env:LOCALAPPDATA\Programs\Android Studio\jbr")) {
        if (Test-Path (Join-Path $j 'bin\java.exe')) { $env:JAVA_HOME = $j; break }
    }
}
if (-not $env:JAVA_HOME) { Fail 'Nije pronadjena Java. Instaliraj Android Studio (ima svoj JDK) ili postavi JAVA_HOME.' }
$env:Path = "$env:JAVA_HOME\bin;$env:USERPROFILE\.cargo\bin;$env:Path"

# Rust ciljevi i cargo-ndk
if (-not (Get-Command rustup -ErrorAction SilentlyContinue)) {
    Fail 'Nema Rust-a. Instaliraj ga sa https://rustup.rs (izaberi da instalira i Visual Studio alate).'
}
Invoke-Native 'rustup target add nije uspeo.' {
    rustup target add aarch64-linux-android armv7-linux-androideabi
}
if (-not (Get-Command cargo-ndk -ErrorAction SilentlyContinue)) {
    Invoke-Native 'cargo install cargo-ndk nije uspeo.' {
        cargo install cargo-ndk
    }
}

# Rust biblioteka (interfejs + plejer) za 64-bit i 32-bit, pa APK; libmpv stize sa Maven Central-a
$gradleArgs = @('--no-daemon', 'assembleRelease') + $args
Invoke-Native 'Build nije uspeo (pogledaj greske iznad).' {
    & .\gradlew.bat @gradleArgs
}

Write-Host ''
Write-Host 'Gotovo:' -ForegroundColor Green
Get-ChildItem app\build\outputs\apk\release\*.apk | Format-Table Name, @{n='MB';e={[math]::Round($_.Length/1MB,1)}}
Write-Host 'arm64-v8a   = 64-bitni telefon / TV / projektor (Magcubic L018)'
Write-Host 'armeabi-v7a = 32-bitni TV / projektor / stariji Android uredjaji'
Write-Host 'universal   = univerzalni APK (oba procesora u jednom fajlu)'
