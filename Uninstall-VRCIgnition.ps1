# Removes the per-user VRC Ignition install from %LOCALAPPDATA%\Programs\VRC Ignition.
# Asks before deleting the folder, because config.json (your settings) is inside it.
# Run with -Force to skip the prompt.
param([switch]$Force)

$ErrorActionPreference = 'Stop'
$installDir = Join-Path $env:LOCALAPPDATA 'Programs\VRC Ignition'

if (Get-Process -Name 'VRCIgnition' -ErrorAction SilentlyContinue) {
    throw 'VRC Ignition is running. Exit it first, then run this script again.'
}

if (-not $Force) {
    $answer = Read-Host "Delete $installDir including config.json (your settings)? [y/N]"
    if ($answer -ne 'y' -and $answer -ne 'Y') {
        Write-Host 'Cancelled. Nothing was removed.'
        return
    }
}

$shortcut = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\VRC Ignition.lnk'
if (Test-Path $shortcut) { Remove-Item $shortcut -Force }

# The NSIS installer puts its shortcuts in a folder of the same
# name instead of directly in Programs. Remove that layout too, so
# switching install routes leaves no shortcut behind. The folder
# itself goes only when nothing else is in it, like the NSIS
# uninstaller's RMDir.
$shortcutFolder = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\VRC Ignition'
foreach ($name in 'VRC Ignition.lnk', 'Uninstall.lnk') {
    $link = Join-Path $shortcutFolder $name
    if (Test-Path $link) { Remove-Item $link -Force }
}
if ((Test-Path $shortcutFolder) -and -not (Get-ChildItem $shortcutFolder -Force)) {
    Remove-Item $shortcutFolder -Force
}

$regPath = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\VRCIgnition'
if (Test-Path $regPath) { Remove-Item $regPath -Recurse -Force }

# The login start is a per-user scheduled task of the same name
# (the Run value below is what older versions wrote instead).
# Delete the task only when its action runs this install's exe,
# under the same condition as the Run value: a portable copy
# elsewhere registers the same task name for its own path, and
# its login start must survive this uninstall.
$loginTask = Get-ScheduledTask -TaskName 'VRC Ignition' -ErrorAction SilentlyContinue
if ($loginTask -and $loginTask.Actions.Execute -like "*$installDir*") {
    Unregister-ScheduledTask -TaskName 'VRC Ignition' -Confirm:$false
}

$runPath = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$runValue = Get-ItemProperty -Path $runPath -Name 'VRC Ignition' -ErrorAction SilentlyContinue
if ($runValue -and $runValue.'VRC Ignition' -like "*$installDir*") {
    Remove-ItemProperty -Path $runPath -Name 'VRC Ignition'
}

if (Test-Path $installDir) { Remove-Item $installDir -Recurse -Force }
Write-Host 'VRC Ignition was uninstalled.'
