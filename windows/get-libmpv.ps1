# Lumo — preuzima libmpv-2.dll (mpv za Windows, shinchiro/mpv-winbuild-cmake) pored lumo.exe.
# Pokreće ga instalacija; može i ručno (Start meni -> Lumo -> Preuzmi libmpv).
#   get-libmpv.ps1            preuzima samo ako libmpv-2.dll ne postoji
#   get-libmpv.ps1 -Force     preuzima najnoviju verziju i zamenjuje postojeću
param(
    [switch]$Force,
    [string]$Dir = ''
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'   # Invoke-WebRequest je mnogo brži bez trake napretka
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

function Info([string]$m) { Write-Host "==> $m" -ForegroundColor Cyan }
function Warn([string]$m) { Write-Host "!!  $m" -ForegroundColor Yellow }
function Fail([string]$m) {
    Write-Host "GREŠKA: $m" -ForegroundColor Red
    exit 1
}

if (-not $Dir) { $Dir = Split-Path -Parent $MyInvocation.MyCommand.Path }
$dll = Join-Path $Dir 'libmpv-2.dll'
if ((Test-Path $dll) -and -not $Force) {
    Info "libmpv-2.dll već postoji ($dll)"
    exit 0
}

Info 'Preuzimam libmpv (mpv za Windows, shinchiro/mpv-winbuild-cmake)'
try {
    $rel = Invoke-RestMethod -Uri 'https://api.github.com/repos/shinchiro/mpv-winbuild-cmake/releases/latest' -Headers @{ 'User-Agent' = 'Lumo-setup' }
} catch {
    Fail "GitHub nije dostupan ($_). Proveri internet pa pokreni ponovo: Start meni -> Lumo -> Preuzmi libmpv."
}
# x86_64 bez "-v3" (radi i na procesorima bez AVX2)
$asset = $rel.assets | Where-Object { $_.name -match '^mpv-dev-x86_64-\d{8}-git-[0-9a-f]+\.7z$' } | Select-Object -First 1
if (-not $asset) { $asset = $rel.assets | Where-Object { $_.name -like 'mpv-dev-x86_64-*.7z' -and $_.name -notlike '*-v3-*' } | Select-Object -First 1 }
if (-not $asset) { Fail 'u poslednjem izdanju nema mpv-dev-x86_64 arhive.' }

$tmp = Join-Path $env:TEMP ('lumo-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $tmp | Out-Null
try {
    $archive = Join-Path $tmp $asset.name
    Info ("Preuzimam {0} ({1:N0} MB)" -f $asset.name, ($asset.size / 1MB))
    Invoke-WebRequest -Uri $asset.browser_download_url -OutFile $archive -UseBasicParsing
    $out = Join-Path $tmp 'out'
    New-Item -ItemType Directory -Force -Path $out | Out-Null
    # tar.exe iz Windowsa (libarchive) raspakuje .7z; rezerva: zvanični 7zr.exe sa 7-zip.org
    $eap = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try { & tar.exe -xf $archive -C $out 'libmpv-2.dll' 2>&1 | Out-Null } catch { Warn "tar: $_" }
    $ErrorActionPreference = $eap
    if (-not (Get-ChildItem -Path $out -Filter 'libmpv-2.dll' -Recurse -ErrorAction SilentlyContinue)) {
        $sevenZip = Join-Path $tmp '7zr.exe'
        try {
            Invoke-WebRequest -Uri 'https://www.7-zip.org/a/7zr.exe' -OutFile $sevenZip -UseBasicParsing
            & $sevenZip e $archive "-o$out" -y -r 'libmpv-2.dll' | Out-Null
        } catch { Warn "7zr: $_" }
    }
    $found = Get-ChildItem -Path $out -Filter 'libmpv-2.dll' -Recurse -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $found) { Fail 'libmpv-2.dll nije pronađen u arhivi.' }
    New-Item -ItemType Directory -Force -Path $Dir | Out-Null
    Copy-Item -Force $found.FullName $dll
    Info "Gotovo: $dll"
} finally {
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $tmp
}
exit 0
