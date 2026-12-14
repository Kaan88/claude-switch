#Requires -Version 7
# Checks that Chat still reads the screens of the Claude Code installed on this machine: records
# them from the real CLI with one of the signed-in accounts and runs Chat's readers over the
# recordings. A run is a few Haiku requests. See tools/screen-recorder/README.md, "After a Claude
# Code update".
#
#   pwsh tools\cli-compat.ps1 -ConfigDir $env:USERPROFILE\.claude-accounts\<name>\cli
#
# First it checks, without an account, that the installed Claude Code still has every /config key
# and label Settings > Claude Code > Advanced writes (-KeysOnly: only that). Then it builds the
# recorder and starts `recorder compat`, which shows the run on a screen of
# its own (keys: Up/Down, Enter, r, q), removes its scratch folder and the scratch sessions it left
# in the account's folder, and prints where its report is.
[CmdletBinding()]
param(
    # The account to record with: its CLAUDE_CONFIG_DIR (%USERPROFILE%\.claude or
    # %USERPROFILE%\.claude-accounts\<name>\cli). Without it: the signed-in account whose
    # `projects` folder was written least recently.
    [string] $ConfigDir,
    [string] $Model = 'haiku',
    # Only these scripts (names from tools\screen-recorder\scripts, without .txt).
    [string[]] $Only,
    # Where the recordings and the report go; by default a new folder under
    # %LOCALAPPDATA%\claude-switch-cli-compat\runs (the newest five are kept).
    [string] $Out,
    # Do nothing when this Claude Code version was already checked in full.
    [switch] $OnlyIfNewVersion,
    # Plain lines instead of the screen.
    [switch] $Plain,
    # Only the check of /config's keys and labels (no account, no recording).
    [switch] $KeysOnly,
    # Which Claude Code to check: 'latest' (default) downloads the newest release into
    # %LOCALAPPDATA%\claude-switch-cli-compat\claude\<version> when it is not the installed one,
    # and puts it first on PATH for this run only; 'stable' the same for the stable channel;
    # 'installed' the claude on PATH; or a version such as 2.1.332.
    [ValidatePattern('^(latest|stable|installed|\d+\.\d+\.\d+(-[^\s]+)?)$')]
    [string] $Version = 'latest'
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$crate = Join-Path $repo 'tools\screen-recorder'

# Claude Code's own download address (the one https://claude.ai/install.ps1 uses). Only the
# version number, the manifest with each platform's SHA-256 and claude.exe are fetched; nothing is
# installed and the claude on PATH is left as it is, so its auto-update can stay off.
function Use-ClaudeVersion([string] $Want) {
    if ($Want -eq 'installed') { return }
    $base = 'https://downloads.claude.ai/claude-code-releases'
    $wanted = if ($Want -in 'latest', 'stable') { (Invoke-RestMethod -Uri "$base/$Want").ToString().Trim() } else { $Want }
    if ($wanted -notmatch '^\d+\.\d+\.\d+(-[^\s]+)?$') { throw "Claude Code's $Want version could not be read." }
    $installed = Get-Command claude -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($installed -and ((& $installed.Source --version) -join ' ') -match "^$([regex]::Escape($wanted))\b") {
        Write-Host "ok        Claude Code $wanted is the installed one"
        return
    }
    $platform = if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { 'win32-arm64' } else { 'win32-x64' }
    $root = Join-Path $env:LOCALAPPDATA 'claude-switch-cli-compat\claude'
    $folder = Join-Path $root $wanted
    $exe = Join-Path $folder 'claude.exe'
    if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) {
        $checksum = (Invoke-RestMethod -Uri "$base/$wanted/manifest.json").platforms.$platform.checksum
        if (-not $checksum) { throw "Claude Code $wanted has no $platform build." }
        New-Item -ItemType Directory -Force -Path $folder | Out-Null
        $part = "$exe.part"
        Write-Host "Downloading Claude Code $wanted ($platform)..."
        Invoke-WebRequest -Uri "$base/$wanted/$platform/claude.exe" -OutFile $part
        if ((Get-FileHash -LiteralPath $part -Algorithm SHA256).Hash.ToLower() -ne $checksum.ToLower()) {
            Remove-Item -LiteralPath $part -Force
            throw "Claude Code $wanted did not match its checksum; nothing was kept."
        }
        Move-Item -LiteralPath $part -Destination $exe
        # Keep the newest three downloads.
        Get-ChildItem -LiteralPath $root -Directory | Sort-Object LastWriteTime -Descending |
            Select-Object -Skip 3 | Remove-Item -Recurse -Force -ErrorAction SilentlyContinue
    }
    # For this run only: the recorder and every claude it starts find this one first.
    $env:PATH = "$folder;$env:PATH"
    $env:DISABLE_AUTOUPDATER = '1'
    Write-Host "ok        checking Claude Code $wanted from $folder (the installed one is not changed)"
}

Use-ClaudeVersion $Version

# Settings > Claude Code > Advanced writes the /config entries of crates\core\src\cc_config.rs
# into Claude Code's own files. A Claude Code update that renames one of their keys or labels
# would go unnoticed (the page would write a key nothing reads), so every key and label must
# still be in the installed Claude Code's code. Read only; needs no account. Returns the missing.
function Test-ConfigKeys {
    $table = Get-Content -Raw -LiteralPath (Join-Path $repo 'crates\core\src\cc_config.rs')
    $body = $table.Substring($table.IndexOf('pub const ENTRIES'))
    $patterns = @{}
    foreach ($m in [regex]::Matches($body, '(?:switch|entry)\(\s*"([^"]+)",\s*"([^"]+)"')) {
        # A nested key (worktree.baseRef) is checked by its last part.
        $patterns["key $($m.Groups[1].Value)"] = $m.Groups[1].Value.Split('.')[-1] + ':'
        $patterns["label $($m.Groups[2].Value)"] = '"' + $m.Groups[2].Value + '"'
    }
    foreach ($m in [regex]::Matches($body, 'also_remove: &\["([^"]+)"\]')) {
        $patterns["key $($m.Groups[1].Value)"] = $m.Groups[1].Value + ':'
    }
    if ($patterns.Count -lt 40) { throw "Read only $($patterns.Count) keys and labels from cc_config.rs." }
    $claude = Get-Command claude -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $claude -or (Get-Item -LiteralPath $claude.Source).Length -lt 1MB) {
        Write-Warning 'The /config keys were not checked: no native claude.exe on PATH.'
        return @()
    }
    $version = (& $claude.Source --version) -join ' '
    # Up to 2.1.337 the bundle held Claude Code's JavaScript as text, where a key is written
    # `name:` and a label `"Label"`. From 2.1.339 it is compiled, and only a table of its strings is
    # readable, the names run together with nothing between them: there only the bare name can be
    # looked for, a weaker check (a removed key whose name is part of a longer one still passes).
    # Which of the two the file is shows by `label:"`, which the text form has hundreds of times.
    $bare = @{}
    foreach ($name in $patterns.Keys) { $bare[$name] = $patterns[$name].Trim('"').TrimEnd(':') }
    $missing = [System.Collections.Generic.HashSet[string]]::new([string[]]@($patterns.Keys))
    $missingBare = [System.Collections.Generic.HashSet[string]]::new([string[]]@($patterns.Keys))
    $source = $false
    # Chunks with an overlap, as Latin-1 so that every byte is one character.
    $latin1 = [System.Text.Encoding]::Latin1
    $size = 64MB
    $overlap = 1024
    $buffer = [byte[]]::new($size + $overlap)
    $carry = 0
    $stream = [System.IO.File]::OpenRead($claude.Source)
    try {
        while (($missing.Count -gt 0 -or -not $source) -and ($read = $stream.Read($buffer, $carry, $size)) -gt 0) {
            $total = $carry + $read
            $text = $latin1.GetString($buffer, 0, $total)
            if ($text.Contains('label:"', [StringComparison]::Ordinal)) { $source = $true }
            foreach ($name in @($missing)) {
                if ($text.Contains($patterns[$name], [StringComparison]::Ordinal)) { [void]$missing.Remove($name) }
            }
            foreach ($name in @($missingBare)) {
                if ($text.Contains($bare[$name], [StringComparison]::Ordinal)) { [void]$missingBare.Remove($name) }
            }
            $carry = [Math]::Min($overlap, $total)
            [Array]::Copy($buffer, $total - $carry, $buffer, 0, $carry)
        }
    } finally {
        $stream.Dispose()
    }
    if (-not $source) {
        Write-Host "note      Claude Code $version is compiled: its /config keys and labels are looked for by their bare names"
        $missing = $missingBare
    }
    if ($missing.Count -eq 0) {
        Write-Host "ok        /config keys and labels: all $($patterns.Count) are in Claude Code $version"
    } else {
        foreach ($name in $missing) { Write-Host "MISSING   /config $name (Claude Code $version)" }
        Write-Host 'See docs/DESIGN.md, "Claude Code''s /config": the entry was renamed or removed.'
    }
    return @($missing)
}

$missingKeys = @(Test-ConfigKeys)
if ($KeysOnly) { exit ([int]($missingKeys.Count -gt 0)) }

& cargo build --locked --manifest-path (Join-Path $crate 'Cargo.toml')
if ($LASTEXITCODE -ne 0) { throw "The recorder did not build ($LASTEXITCODE)." }
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $crate 'target' }
$recorder = Join-Path $target 'debug\recorder.exe'
if (-not (Test-Path -LiteralPath $recorder -PathType Leaf)) { throw "No recorder at $recorder." }

$arguments = @('compat', '--repo', $repo, '--model', $Model)
if ($ConfigDir) { $arguments += @('--config-dir', (Resolve-Path -LiteralPath $ConfigDir).Path) }
if ($Only) { $arguments += @('--only', ($Only -join ',')) }
if ($Out) { $arguments += @('--out', $Out) }
if ($OnlyIfNewVersion) { $arguments += '--only-if-new-version' }
if ($Plain) { $arguments += '--plain' }

# 0: every state reads as expected; 1: some do not; 2: the check could not run. A missing
# /config key makes a run that read every state 1.
& $recorder @arguments
$code = $LASTEXITCODE
if ($code -eq 0 -and $missingKeys.Count -gt 0) { $code = 1 }
exit $code
