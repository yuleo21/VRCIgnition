# Releases VRC Ignition. Run from the repository root of a clean clone on main:
#   .\release.ps1 1.0.0        release exactly this version
#   .\release.ps1 1.0.0-beta.2 release a prerelease
#   .\release.ps1 patch        bump the patch number (a prerelease graduates)
#   .\release.ps1 minor|major  bump that number, lower numbers reset to 0
# Add -Yes to skip the confirmation. The script sets the Cargo package
# version, commits, tags v<version> and pushes; the tag push runs the
# release workflow, which builds and publishes the Release.
param(
    [Parameter(Mandatory = $true, Position = 0)]
    [string]$Version,
    [switch]$Yes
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
$current = $versionMatch.Groups[1].Value
if ($current -notmatch '^(\d+)\.(\d+)\.(\d+)(-.+)?$') { throw "The current Cargo version '$current' is not a semantic version." }
$major = [int]$Matches[1]; $minor = [int]$Matches[2]; $patch = [int]$Matches[3]
$hasSuffix = $null -ne $Matches[4]

$semver = '^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$'
switch ($Version) {
    'major' { $target = '{0}.0.0' -f ($major + 1) }
    'minor' { $target = '{0}.{1}.0' -f $major, ($minor + 1) }
    'patch' {
        if ($hasSuffix) { $target = '{0}.{1}.{2}' -f $major, $minor, $patch }
        else { $target = '{0}.{1}.{2}' -f $major, $minor, ($patch + 1) }
    }
    default {
        if ($Version -notmatch $semver) { throw "'$Version' is not a semantic version or one of patch, minor, major." }
        $target = $Version
    }
}
if ($target -eq $current) { throw "Target version $target is the current version; nothing to release." }
$tag = "v$target"

$branch = (& git rev-parse --abbrev-ref HEAD).Trim()
if ($LASTEXITCODE -ne 0) { throw 'git rev-parse failed.' }
if ($branch -ne 'main') { throw "Releases run from main; the current branch is '$branch'." }
if (& git status --porcelain) { throw 'The working tree has uncommitted changes; commit or stash them first.' }
if (& git tag --list $tag) { throw "Tag $tag already exists locally." }
if (& git ls-remote --tags origin "refs/tags/$tag") { throw "Tag $tag already exists on origin." }

Write-Host "Current version: $current"
Write-Host "Target version:  $target (tag $tag)"
Write-Host 'The script will set the Cargo package version, refresh Cargo.lock,'
Write-Host "commit as 'chore: release $tag', create the tag and push both."
Write-Host 'The tag push runs the release workflow, which publishes the Release.'
if (-not $Yes) {
    $answer = Read-Host 'Continue? (y/N)'
    if ($answer -notin @('y', 'Y', 'yes', 'Yes')) { Write-Host 'Cancelled.'; exit 1 }
}

$at = $packageAt + $versionMatch.Groups[1].Index
$text = $text.Substring(0, $at) + $target + $text.Substring($at + $versionMatch.Groups[1].Length)
[System.IO.File]::WriteAllText($cargoToml, $text, (New-Object System.Text.UTF8Encoding($false)))

Invoke-Native 'cargo update' @('cargo', 'update', '-w')
Invoke-Native 'git add' @('git', 'add', '--', 'Cargo.toml', 'Cargo.lock')
Invoke-Native 'git commit' @('git', 'commit', '-m', "chore: release $tag")
Invoke-Native 'git tag' @('git', 'tag', '-a', $tag, '-m', $tag)
Invoke-Native 'git push (branch)' @('git', 'push', 'origin', 'main')
Invoke-Native 'git push (tag)' @('git', 'push', 'origin', $tag)

Write-Host "Pushed $tag."
Write-Host 'Actions: https://github.com/yuleo21/VRCIgnition/actions'
Write-Host "Release: https://github.com/yuleo21/VRCIgnition/releases/tag/$tag"
