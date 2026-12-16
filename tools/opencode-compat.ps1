#Requires -Version 7
# Keep release checks separate from Claude Code's signed-in screen recorder.
param(
    [string] $Version = 'latest',
    [string] $Only = '',
    [string] $Out = ''
)
$ErrorActionPreference = 'Stop'
$python = if ($IsWindows) { 'python' } else { 'python3' }
& $python -B -u "$PSScriptRoot/opencode-record/compat.py" "--version=$Version" "--only=$Only" "--out=$Out"
exit $LASTEXITCODE
