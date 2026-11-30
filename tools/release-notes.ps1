<#
.SYNOPSIS
  Writes the release notes of one version from CHANGELOG.md: the whole section as Markdown (the
  GitHub release text and Hub's notes.file), and prints Hub's one-line summary, which is the first
  bullet in full (its wrapped lines joined, Markdown marks removed).

.EXAMPLE
  $summary = .\tools\release-notes.ps1 -Version 0.1.10 -Out dist/notes.md
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Version,
    [Parameter(Mandatory)][string]$Out,
    [string]$Changelog = 'CHANGELOG.md'
)
$ErrorActionPreference = 'Stop'

$heading = '^##\s+(?:' + [regex]::Escape($Version) + '|\[' + [regex]::Escape($Version) + '\])(?:\s|$)'
$section = New-Object System.Collections.Generic.List[string]
$inSection = $false
foreach ($text in [IO.File]::ReadAllLines((Resolve-Path -LiteralPath $Changelog))) {
    if ($inSection) {
        if ($text -match '^#{1,2}\s') { break }
        $section.Add($text)
    } elseif ($text -cmatch $heading) {
        $inSection = $true
    }
}
if (-not $inSection) { throw "CHANGELOG.md has no section for $Version." }
while ($section.Count -gt 0 -and $section[0].Trim() -eq '') { $section.RemoveAt(0) }
while ($section.Count -gt 0 -and $section[$section.Count - 1].Trim() -eq '') { $section.RemoveAt($section.Count - 1) }
if ($section.Count -eq 0) { throw "CHANGELOG.md has an empty section for $Version." }

# The first top-level bullet and its continuation lines (indented, not a nested bullet).
$first = $null
foreach ($text in $section) {
    if ($null -eq $first) {
        if ($text -match '^-\s+(\S.*)$') { $first = $Matches[1] }
    } elseif ($text -match '^\s+-\s' -or $text -match '^\S' -or $text.Trim() -eq '') {
        break
    } else {
        $first += ' ' + $text.Trim()
    }
}
if (-not $first) { throw "CHANGELOG.md has no notes bullet for $Version." }
$summary = ($first -replace '\*\*|__|`', '' -replace '\[([^\]]*)\]\([^)]*\)', '$1' -replace '\s+', ' ').Trim()

$dir = Split-Path -Parent $Out
if ($dir) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
[IO.File]::WriteAllText($Out, (($section -join "`n") + "`n"), (New-Object Text.UTF8Encoding $false))
$summary
