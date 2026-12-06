<#
.SYNOPSIS
    Download prebuilt libmpv binaries with optional SHA256 verification
.EXAMPLE
    .\scripts\fetch-deps.ps1
    .\scripts\fetch-deps.ps1 -Platform windows -Version latest
    .\scripts\fetch-deps.ps1 -Platform all -Version v0.1.0
#>
param(
    [ValidateSet("auto", "windows", "android", "linux", "macos", "ios", "all")]
    [string]$Platform = "auto",

    [string]$Version = "latest",

    [string]$Repo = "HemantKArya/libmpv-bins"
)

$ErrorActionPreference = "Stop"

$BaseUrl = if ($Version -eq "latest") {
    "https://github.com/$Repo/releases/latest/download"
} else {
    "https://github.com/$Repo/releases/download/$Version"
}

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$OutDir = Join-Path $ScriptDir "..\third_party\mpv"

function Write-Step { param([string]$Msg) Write-Host "  [->] $Msg" -ForegroundColor Cyan }
function Write-Ok   { param([string]$Msg) Write-Host "  [OK] $Msg" -ForegroundColor Green }
function Write-Err  { param([string]$Msg) Write-Host "  [XX] $Msg" -ForegroundColor Red; exit 1 }

$ExpectedHashes = @{}
try {
    $SumContent = Invoke-RestMethod -Uri "$BaseUrl/SHA256SUMS.txt" -UseBasicParsing
    foreach ($Line in ($SumContent -split "`n")) {
        if ($Line -match '^([0-9a-fA-F]{64})\s+(.+)$') {
            $ExpectedHashes[$Matches[2].Trim()] = $Matches[1].ToLowerInvariant()
        }
    }
} catch { }

function Fetch-Archive {
    param([string]$Name, [string]$DestDir)

    $Archive = "$Name.tar.gz"
    $Url = "$BaseUrl/$Archive"
    $TmpFile = Join-Path $env:TEMP $Archive

    Write-Step "Downloading $Archive..."
    $ProgressPreference = 'SilentlyContinue'
    Invoke-WebRequest -Uri $Url -OutFile $TmpFile -UseBasicParsing

    if ($ExpectedHashes.ContainsKey($Archive)) {
        $Actual = (Get-FileHash -Path $TmpFile -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($Actual -ne $ExpectedHashes[$Archive]) {
            Write-Err "SHA256 mismatch for $Archive"
        }
        Write-Ok "SHA256 verified for $Archive"
    }

    Write-Step "Extracting to $DestDir..."
    if (Test-Path $DestDir) { Remove-Item $DestDir -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $DestDir | Out-Null
    tar -xzf $TmpFile -C $DestDir
    if ($LASTEXITCODE -ne 0) { Write-Err "Failed to extract $TmpFile" }
    Remove-Item $TmpFile -Force -ErrorAction SilentlyContinue
    Set-Content -Path (Join-Path $DestDir ".version") -Value $Version -NoNewline
    Write-Ok "$Name -> $DestDir"
}

if ($Platform -eq "auto") { $Platform = "windows" }

switch ($Platform) {
    "windows" {
        Fetch-Archive "libmpv-windows-x86_64"  (Join-Path $OutDir "windows\x86_64")
        Fetch-Archive "libmpv-windows-aarch64" (Join-Path $OutDir "windows\aarch64")
    }
    "android" {
        foreach ($abi in @("arm64-v8a", "armeabi-v7a", "x86_64", "x86")) {
            Fetch-Archive "libmpv-android-$abi" (Join-Path $OutDir "android\$abi")
        }
    }
    "linux" {
        foreach ($arch in @("x86_64", "aarch64")) {
            Fetch-Archive "libmpv-linux-$arch" (Join-Path $OutDir "linux\$arch")
        }
    }
    "macos" {
        foreach ($arch in @("arm64", "x86_64")) {
            Fetch-Archive "libmpv-macos-$arch" (Join-Path $OutDir "macos\$arch")
        }
    }
    "ios" {
        Fetch-Archive "libmpv-ios-arm64"           (Join-Path $OutDir "ios\arm64")
        Fetch-Archive "libmpv-iossimulator-arm64"  (Join-Path $OutDir "iossimulator\arm64")
        Fetch-Archive "libmpv-iossimulator-x86_64" (Join-Path $OutDir "iossimulator\x86_64")
    }
    "all" {
        & $MyInvocation.MyCommand.Path -Platform android -Version $Version -Repo $Repo
        & $MyInvocation.MyCommand.Path -Platform linux   -Version $Version -Repo $Repo
        & $MyInvocation.MyCommand.Path -Platform windows -Version $Version -Repo $Repo
        & $MyInvocation.MyCommand.Path -Platform macos   -Version $Version -Repo $Repo
        & $MyInvocation.MyCommand.Path -Platform ios     -Version $Version -Repo $Repo
    }
}
