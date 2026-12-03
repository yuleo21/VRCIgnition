# Builds the Setup installer locally. Run from anywhere:
#   .\build-setup.ps1            build the app, then the installer
#   .\build-setup.ps1 -SkipBuild installer only (the exe is already built)
# The version comes from Cargo.toml; the result is
# VRCIgnition-Setup-<version>.exe in the repository root.
param(
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
Set-Location $root

function Invoke-Native([string]$What, [string[]]$Cmd) {
    & $Cmd[0] $Cmd[1..($Cmd.Count - 1)]
    if ($LASTEXITCODE -ne 0) { throw "$What failed (exit code $LASTEXITCODE)." }
}

$cargoToml = Join-Path $root 'Cargo.toml'
$text = [System.IO.File]::ReadAllText($cargoToml)
$packageAt = $text.IndexOf('[package]')
if ($packageAt -lt 0) { throw 'No [package] section found in Cargo.toml.' }
$versionMatch = [regex]::Match($text.Substring($packageAt), 'version\s*=\s*"([^"]*)"')
if (-not $versionMatch.Success) { throw 'No version line found in the [package] section of Cargo.toml.' }
$version = $versionMatch.Groups[1].Value

if (-not $SkipBuild) {
    Invoke-Native 'cargo build' @('cargo', 'build', '--release')
}

$makensis = (Get-Command makensis -ErrorAction SilentlyContinue).Source
if (-not $makensis) {
    $candidates = @(
        (Join-Path ${env:ProgramFiles(x86)} 'NSIS\makensis.exe'),
        (Join-Path $env:ProgramFiles 'NSIS\makensis.exe')
    )
    foreach ($candidate in $candidates) {
        if (Test-Path $candidate) { $makensis = $candidate; break }
    }
}
if (-not $makensis) { throw 'makensis was not found. Install NSIS first: winget install NSIS.NSIS' }

$inputExe = Join-Path $root 'target\release\VRCIgnition.exe'
if (-not (Test-Path $inputExe)) { throw "The built exe was not found: $inputExe" }
$outFile = Join-Path $root "VRCIgnition-Setup-$version.exe"
$nsi = Join-Path $root 'installer\VRCIgnition.nsi'

& $makensis "/DPRODUCT_VERSION=$version" "/DINPUT_EXE=$inputExe" "/DOUTFILE=$outFile" $nsi
if ($LASTEXITCODE -ne 0) { throw "makensis failed (exit code $LASTEXITCODE)." }

$built = Get-Item $outFile
Write-Host "Created: $($built.FullName) ($($built.Length) bytes)"
