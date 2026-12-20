# The memory harness of a native tab (docs/OPENCODE-BORROW.md, "Measuring Switch"), in the release
# profile and with disposable profile paths, as tools/test-release-workspace.ps1 has them: no test
# can reach a real profile, a real session or a real sign-in. Prints the commit, then the table.
#
#   tools/mem-harness.ps1             through the installed Cargo launcher
#   tools/mem-harness.ps1 -Offline    without the network
#
# Through the build queue: windows-ci --wait exec powershell.exe -NoProfile -ExecutionPolicy Bypass -File tools/mem-harness.ps1
[CmdletBinding()]
param([switch] $Offline)

$ErrorActionPreference = 'Stop'
$profileRoot = Join-Path ([IO.Path]::GetTempPath()) ('cs-mem-harness-' + [guid]::NewGuid())
$paths = @{
    USERPROFILE = 'home'; HOME = 'home'; APPDATA = 'appdata'; LOCALAPPDATA = 'localappdata'
    TEMP = 'temp'; TMP = 'temp'; CLAUDE_CONFIG_DIR = 'claude-config'
}
$saved = @{}
$fixed = @{}
if (-not $env:CARGO_HOME) { $fixed.CARGO_HOME = Join-Path $env:USERPROFILE '.cargo' }
if (-not $env:RUSTUP_HOME) { $fixed.RUSTUP_HOME = Join-Path $env:USERPROFILE '.rustup' }
foreach ($key in $paths.Keys) {
    $fixed[$key] = [IO.Directory]::CreateDirectory((Join-Path $profileRoot $paths[$key])).FullName
}

Push-Location -LiteralPath (Split-Path -Parent $PSScriptRoot)
try {
    foreach ($key in $fixed.Keys) {
        $saved[$key] = [Environment]::GetEnvironmentVariable($key)
        [Environment]::SetEnvironmentVariable($key, $fixed[$key])
    }
    $commit = git rev-parse --short HEAD
    $changes = git status --porcelain
    Write-Host "commit $commit$(if ($changes) { ' with uncommitted changes' })"
    $flags = @('test', '--release', '--locked')
    if ($Offline) { $flags += '--offline' }
    $flags += @('-p', 'claude-switch', '--bin', 'claude-switch', '--', '--ignored', '--nocapture', 'memory_harness')
    & cargo @flags
    if ($LASTEXITCODE -ne 0) { throw "the harness failed ($LASTEXITCODE)." }
} finally {
    foreach ($key in $saved.Keys) { [Environment]::SetEnvironmentVariable($key, $saved[$key]) }
    Pop-Location
}
