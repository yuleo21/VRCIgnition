# Installs VRC Ignition for the current user into %LOCALAPPDATA%\Programs\VRC Ignition.
# Run from the folder that contains VRCIgnition.exe (a release download) or from the
# repository root after building (the exe is then read from the build output folder).
$ErrorActionPreference = 'Stop'

$appName = 'VRC Ignition'
$exeName = 'VRCIgnition.exe'
$installDir = Join-Path $env:LOCALAPPDATA 'Programs\VRC Ignition'
$destExe = Join-Path $installDir $exeName

$source = Join-Path $PSScriptRoot $exeName
if (-not (Test-Path $source)) {
    $candidates = @(
        (Join-Path $PSScriptRoot 'target\x86_64-pc-windows-msvc\release\VRCIgnition.exe'),
        (Join-Path $PSScriptRoot 'target\release\VRCIgnition.exe')
    )
    foreach ($candidate in $candidates) {
        if (Test-Path $candidate) { $source = $candidate; break }
    }
}
if (-not (Test-Path $source)) {
    throw 'VRCIgnition.exe was not found next to this script or in the build output folders.'
}

if (Get-Process -Name 'VRCIgnition' -ErrorAction SilentlyContinue) {
    throw 'VRC Ignition is running. Exit it first, then run this script again.'
}

New-Item -ItemType Directory -Force -Path $installDir | Out-Null
Copy-Item $source $destExe -Force

$uninstallScript = Join-Path $PSScriptRoot 'Uninstall-VRCIgnition.ps1'
if (-not (Test-Path $uninstallScript)) {
    throw 'Uninstall-VRCIgnition.ps1 was not found next to this script. The release files (VRCIgnition.exe and both scripts) belong in the same folder.'
}
Copy-Item $uninstallScript (Join-Path $installDir 'Uninstall-VRCIgnition.ps1') -Force

$startMenu = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs'
$shell = New-Object -ComObject WScript.Shell
$shortcut = $shell.CreateShortcut((Join-Path $startMenu 'VRC Ignition.lnk'))
$shortcut.TargetPath = $destExe
$shortcut.WorkingDirectory = $installDir
$shortcut.Save()

$version = (Get-Item $destExe).VersionInfo.FileVersion
if (-not $version) { $version = '0.1.0' }
$regPath = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\VRCIgnition'
New-Item -Path $regPath -Force | Out-Null
Set-ItemProperty -Path $regPath -Name 'DisplayName' -Value $appName
Set-ItemProperty -Path $regPath -Name 'DisplayVersion' -Value $version
Set-ItemProperty -Path $regPath -Name 'Publisher' -Value 'yuleo21'
Set-ItemProperty -Path $regPath -Name 'InstallLocation' -Value $installDir
Set-ItemProperty -Path $regPath -Name 'DisplayIcon' -Value $destExe
Set-ItemProperty -Path $regPath -Name 'UninstallString' -Value "powershell -ExecutionPolicy Bypass -File `"$installDir\Uninstall-VRCIgnition.ps1`""
Set-ItemProperty -Path $regPath -Name 'NoModify' -Value 1 -Type DWord
Set-ItemProperty -Path $regPath -Name 'NoRepair' -Value 1 -Type DWord

Write-Host "Installed $appName to $installDir"
Write-Host 'A Start Menu shortcut was created. config.json stays in the install folder and is kept on reinstall.'
