<#
.SYNOPSIS
  Publishes claude-code-ok.txt on a release: the lists of that release and of the five releases
  before it joined, the passed -Version added, and every version of the tracked withdrawals file
  (tools/claude-code-withdrawn.txt, read from the checkout) written as `withdrawn:` and dropped
  from `ok:`. Used by the compatibility check (a version passed), the release workflow (the list
  carried on to a new release) and claude-code-withdrawn.yml (a withdrawal pushed).

.DESCRIPTION
  -Tag is the release to publish on; by default the newest one (where releases/latest/download
  points). Each release's assets are listed first: a release without the file has no list, and a
  listed file that cannot be downloaded fails the run, nothing uploaded, so a list is never taken
  for missing. Needs `gh` signed in (GH_TOKEN, GH_REPO) with write access to the releases. Exits
  1 with a message on any failure. Works in Windows PowerShell 5.1 and PowerShell 7.

.EXAMPLE
  pwsh tools/publish-claude-code-ok.ps1 -Version 2.1.335
  pwsh tools/publish-claude-code-ok.ps1 -Tag v0.1.12
  pwsh tools/publish-claude-code-ok.ps1
#>
[CmdletBinding()]
param(
    [string]$Version = '',
    [string]$Tag = '',
    [string]$WithdrawnFile = '',
    [ValidateRange(0, 20)][int]$Before = 5
)
$ErrorActionPreference = 'Stop'
# By default the repository's withdrawals file (Windows PowerShell 5.1 has no $PSScriptRoot in
# a parameter's default).
if ($WithdrawnFile -eq '') { $WithdrawnFile = Join-Path $PSScriptRoot 'claude-code-withdrawn.txt' }

function Fail([string]$m) { [Console]::Error.WriteLine("publish-claude-code-ok: $m"); exit 1 }

$file = 'claude-code-ok.txt'
$dir = Join-Path ([IO.Path]::GetTempPath()) ("claude-code-ok-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force $dir | Out-Null

if ($Tag -eq '') {
    $Tag = "$(gh release view --json tagName --jq .tagName)".Trim()
    if ($LASTEXITCODE -ne 0 -or $Tag -eq '') { Fail 'the newest release could not be found; nothing was published' }
}
$listed = @(gh release list --exclude-drafts --exclude-pre-releases --limit ($Before + 5) --json tagName --jq '.[].tagName')
if ($LASTEXITCODE -ne 0) { Fail 'the releases could not be listed; nothing was published' }
$tags = @($Tag) + @($listed | Where-Object { $_ -and $_ -ne $Tag } | Select-Object -First $Before)

$existing = @()
$n = 0
foreach ($from in $tags) {
    $assets = @(gh release view $from --json assets --jq '.assets[].name')
    if ($LASTEXITCODE -ne 0) { Fail "the assets of $from could not be listed; nothing was published" }
    if ($assets -notcontains $file) { continue }
    $path = Join-Path $dir "published-$n.txt"
    $n++
    gh release download $from --pattern $file --output $path --clobber
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $path -PathType Leaf)) {
        Fail "$from lists $file but it could not be downloaded; nothing was published"
    }
    $existing += $path
}

$new = Join-Path $dir $file
$writer = Join-Path $PSScriptRoot 'write-claude-code-ok.ps1'
# No empty argument: Windows PowerShell 5.1 would drop it and shift the ones after it.
$arguments = @('-NoProfile', '-File', $writer, '-WithdrawnFile', $WithdrawnFile, '-Out', $new)
if ($existing.Count -gt 0) { $arguments += @('-Existing', ($existing -join ';')) }
if ($Version -ne '') { $arguments += @('-Version', $Version) }
# Its own process: the exit code checked is its own.
& (Get-Process -Id $PID).Path @arguments
if ($LASTEXITCODE -ne 0) { Fail "$file could not be written; nothing was published" }
Get-Content -LiteralPath $new
if (-not (Select-String -LiteralPath $new -CaseSensitive -Pattern '^(ok|withdrawn):' -Quiet)) {
    "Nothing to publish on ${Tag}: no list, no passed version and no withdrawal."
    exit 0
}
gh release upload $Tag $new --clobber
if ($LASTEXITCODE -ne 0) { Fail "$file could not be uploaded to $Tag" }
"Published $file on $Tag."
exit 0
