<#
.SYNOPSIS
  Writes claude-code-ok.txt: the Claude Code versions the compatibility check
  (.github/workflows/cli-compat.yml) passed whole. Claude Switch reads it at its start, from the
  base address set in Settings > Claude Code > Updates, and installs the newest version listed
  when it is newer than the installed one (docs/DESIGN.md, "Claude Code updates at the start").

.DESCRIPTION
  The file, UTF-8 without a byte-order mark, LF line endings:

      claude-code-ok: 1
      updated: 2026-12-02
      ok: 2.1.333
      ok: 2.1.335
      withdrawn: 2.1.334

  `claude-code-ok: 1` comes first; `ok:` lines name the passed versions, oldest first, at most
  -Keep of them (the newest kept); `withdrawn:` lines name versions taken back after they passed:
  every version of -WithdrawnFile (tools/claude-code-withdrawn.txt, the source of truth) and every
  `withdrawn:` of the merged lists. They are never listed as `ok:`, and Switch never installs or
  offers them. Switch takes the newest; it ignores keys it does not know,
  so later keys can be added without breaking older Switches. A separate file and not a key of
  claude-switch-update.txt: its reader refuses unknown keys, and it is fixed per release.

  -Existing names the files as published now, one or more (separated by ';', so that one argument
  of `pwsh -File` can carry several): the newest release's and the ones before it, merged, so that
  a list a new release has not received yet loses nothing. A missing or empty one is skipped; one
  that does not read as this grammar is skipped with a warning: a broken list must not stop a
  passed version from being published. Exits 1 with a message on stderr, writing nothing,
  when -Version or -Withdraw is not a version, or neither is given. Works in Windows PowerShell 5.1
  and PowerShell 7.

.EXAMPLE
  pwsh tools/write-claude-code-ok.ps1 -Version 2.1.335 -Existing old.txt -Out claude-code-ok.txt

.EXAMPLE
  Taking 2.1.335 back: adds it to tools/claude-code-withdrawn.txt (then commit and push it;
  docs/DESIGN.md, "Withdrawing a version"):
  pwsh tools/write-claude-code-ok.ps1 -Withdraw 2.1.335

.EXAMPLE
  The lists joined and the withdrawals applied, no version added (the release carry, a re-publish):
  pwsh tools/write-claude-code-ok.ps1 -Existing a.txt;b.txt -Out claude-code-ok.txt
#>
[CmdletBinding()]
param(
    [string]$Version = '',
    [string]$WorkerReader = '',
    [string[]]$Withdraw = @(),
    [string[]]$Existing = @(),
    [string]$Out = '',
    [ValidateRange(1, 200)][int]$Keep = 20,
    [string]$Date = '',
    [string]$WithdrawnFile = '',
    # The grammar's self-check against tools/claude-code-ok-grammar.txt (used by the tests).
    [string]$CheckGrammar = ''
)
$ErrorActionPreference = 'Stop'
# By default the repository's withdrawals file (Windows PowerShell 5.1 has no $PSScriptRoot in
# a parameter's default).
if ($WithdrawnFile -eq '') { $WithdrawnFile = Join-Path $PSScriptRoot 'claude-code-withdrawn.txt' }

function Fail([string]$m) { [Console]::Error.WriteLine("write-claude-code-ok: $m"); exit 1 }

# The grammar (tools/claude-code-ok-grammar.txt), as Switch reads it: a version as
# mdshared_app::update::Version reads one, case-sensitive keys, trimmed lines and values.
function Test-Version([string]$v) {
    $n = '(0|[1-9][0-9]{0,8})'
    if ($v -cnotmatch "\A$n\.$n\.$n(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?\z") { return $false }
    $dash = $v.IndexOf('-')
    if ($dash -lt 0) { return $true }
    $pre = $v.Substring($dash + 1)
    if ($pre.Length -gt 32) { return $false }
    foreach ($id in $pre.Split('.')) {
        if ($id -cmatch '\A[0-9]+\z' -and $id -cnotmatch "\A$n\z") { return $false }
    }
    return $true
}

# What the grammar trims: spaces and tabs only (.NET's Trim() would also take a no-break space
# or a vertical tab, which Switch and the mirror keep).
$Blank = [char[]]@(' ', "`t")

# One line: 'skip', or 'ok'/'withdrawn' and the version, or 'bad'.
function Read-Line([string]$line) {
    $t = $line.Trim($Blank)
    if ($t -eq '' -or $t.StartsWith('#', [StringComparison]::Ordinal)) { return , @('skip') }
    foreach ($key in 'ok', 'withdrawn') {
        if ($t.StartsWith("${key}:", [StringComparison]::Ordinal)) {
            $value = $t.Substring($key.Length + 1).Trim($Blank)
            if (Test-Version $value) { return , @($key, $value) }
            return , @('bad')
        }
    }
    return , @('skip')
}

if ($CheckGrammar -ne '') {
    $wrong = @()
    $count = 0
    foreach ($vector in [IO.File]::ReadAllLines([IO.Path]::GetFullPath($CheckGrammar))) {
        if ($vector.Trim() -eq '' -or $vector.StartsWith('#')) { continue }
        $count++
        if ($vector.StartsWith('version ')) {
            $rest = $vector.Substring(8)
            $expect = $rest.Substring(0, $rest.IndexOf(' '))
            $value = $rest.Substring($rest.IndexOf(' ') + 1)
            if ((Test-Version $value) -ne ($expect -eq 'ok')) { $wrong += $vector }
        } elseif ($vector.StartsWith('line ')) {
            $bar = $vector.IndexOf('|')
            $expect = $vector.Substring(5, $bar - 5).Trim()
            $written = $vector.Substring($bar + 1)
            if ($written.StartsWith(' ')) { $written = $written.Substring(1) }
            $got = Read-Line $written
            $said = if ($got.Count -eq 2) { "$($got[0])=$($got[1])" } else { $got[0] }
            if ($said -cne $expect) { $wrong += "$vector (read: $said)" }
        } else {
            $wrong += "not a vector: $vector"
        }
    }
    if ($wrong.Count -gt 0) { $wrong | ForEach-Object { [Console]::Error.WriteLine("grammar: $_") }; exit 1 }
    "grammar: $count vectors read as they should"
    exit 0
}

$Withdraw = @($Withdraw | ForEach-Object { $_ -split '[;,]' } | ForEach-Object { $_.Trim() } | Where-Object { $_ -ne '' })
if ($Version -ne '' -and -not (Test-Version $Version)) { Fail "version '$Version' is not a version" }
foreach ($w in $Withdraw) { if (-not (Test-Version $w)) { Fail "withdrawn version '$w' is not a version" } }

# The withdrawals file: one version per line, `#` comments. A line that is not a version stops
# the run (a withdrawal must never be lost to a typing slip).
$fromFile = New-Object System.Collections.Generic.List[string]
if (Test-Path -LiteralPath $WithdrawnFile -PathType Leaf) {
    foreach ($raw in [IO.File]::ReadAllLines([IO.Path]::GetFullPath($WithdrawnFile))) {
        $t = $raw.Trim()
        if ($t -eq '' -or $t.StartsWith('#', [StringComparison]::Ordinal)) { continue }
        if (-not (Test-Version $t)) { Fail "'$t' in $WithdrawnFile is not a version" }
        if (-not $fromFile.Contains($t)) { $fromFile.Add($t) }
    }
}

# -Withdraw: the versions added to the withdrawals file (the helper for withdrawing).
if ($Withdraw.Count -gt 0) {
    $add = @($Withdraw | Where-Object { -not $fromFile.Contains($_) })
    if ($add.Count -gt 0) {
        $text = if (Test-Path -LiteralPath $WithdrawnFile -PathType Leaf) { [IO.File]::ReadAllText([IO.Path]::GetFullPath($WithdrawnFile)) } else { '' }
        if ($text -ne '' -and -not $text.EndsWith("`n")) { $text += "`n" }
        foreach ($w in $add) { $text += "$w`n"; $fromFile.Add($w) }
        [IO.File]::WriteAllText([IO.Path]::GetFullPath($WithdrawnFile), $text, (New-Object System.Text.UTF8Encoding($false)))
    }
    Write-Host "write-claude-code-ok: $WithdrawnFile withdraws $($Withdraw -join ', '); commit and push it to publish."
    if ($Out -eq '') { exit 0 }
}
if ($Out -eq '') { Fail 'give -Out' }
if ($Date -eq '') { $Date = [DateTime]::UtcNow.ToString('yyyy-MM-dd') }
if ($Date -notmatch '^\d{4}-(0[1-9]|1[0-2])-(0[1-9]|[12]\d|3[01])$') { Fail "date '$Date' is not YYYY-MM-DD" }

# SemVer precedence, as Switch orders them (mdshared_app::update::Version): the numbers, then a
# release above its pre-releases, then the pre-release identifiers one by one.
function Compare-Version([string]$a, [string]$b) {
    $pa = $a.Split('-', 2); $pb = $b.Split('-', 2)
    $na = $pa[0].Split('.'); $nb = $pb[0].Split('.')
    for ($i = 0; $i -lt 3; $i++) {
        $x = [decimal]$na[$i]; $y = [decimal]$nb[$i]
        if ($x -ne $y) { if ($x -lt $y) { return -1 } else { return 1 } }
    }
    $ra = $pa.Count -gt 1; $rb = $pb.Count -gt 1
    if (-not $ra -and -not $rb) { return 0 }
    if (-not $ra) { return 1 }
    if (-not $rb) { return -1 }
    $ia = $pa[1].Split('.'); $ib = $pb[1].Split('.')
    for ($i = 0; $i -lt [Math]::Min($ia.Count, $ib.Count); $i++) {
        $da = $ia[$i] -match '^[0-9]+$'; $db = $ib[$i] -match '^[0-9]+$'
        if ($da -and $db) {
            $x = [decimal]$ia[$i]; $y = [decimal]$ib[$i]
            if ($x -ne $y) { if ($x -lt $y) { return -1 } else { return 1 } }
        } elseif ($da) { return -1 } elseif ($db) { return 1 } else {
            $c = [string]::CompareOrdinal($ia[$i], $ib[$i])
            if ($c -ne 0) { if ($c -lt 0) { return -1 } else { return 1 } }
        }
    }
    if ($ia.Count -eq $ib.Count) { return 0 }
    if ($ia.Count -lt $ib.Count) { return -1 } else { return 1 }
}

$versions = New-Object System.Collections.Generic.List[string]
$readers = [Collections.Generic.Dictionary[string,string]]::new([StringComparer]::Ordinal)
if ($WorkerReader) {
    if (!$Version -or $WorkerReader -cnotmatch '\A[0-9a-f]{64}\z') { Fail 'a worker pass requires a version and a reader SHA-256' }
    $readers.Add($Version, $WorkerReader)
}
$withdrawn = New-Object System.Collections.Generic.List[string]
foreach ($w in $fromFile) { if (-not $withdrawn.Contains($w)) { $withdrawn.Add($w) } }
$paths = @($Existing | ForEach-Object { $_ -split ';' } | ForEach-Object { $_.Trim() } | Where-Object { $_ -ne '' })
foreach ($path in $paths) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { continue }
    $text = [IO.File]::ReadAllText([IO.Path]::GetFullPath($path))
    $lines = @($text -split "`n" | ForEach-Object { $(if ($_.EndsWith("`r")) { $_.Substring(0, $_.Length - 1) } else { $_ }).Trim($Blank) } | Where-Object { $_ -ne '' -and -not $_.StartsWith('#') })
    $found = New-Object System.Collections.Generic.List[string]
    $taken = New-Object System.Collections.Generic.List[string]
    $good = $lines.Count -gt 0 -and $lines[0] -ceq 'claude-code-ok: 1'
    if ($good) {
        foreach ($line in ($lines | Select-Object -Skip 1)) {
            $read = Read-Line $line
            switch -CaseSensitive ($read[0]) {
                'ok' { $found.Add($read[1]) }
                'withdrawn' { $taken.Add($read[1]) }
                'bad' { $good = $false }
            }
        }
    }
    if ($good) {
        foreach ($v in $found) { if (-not $versions.Contains($v)) { $versions.Add($v) } }
        # Current publication first, then newest release first. A reader is
        # evidence only for a version passed in the very same file.
        foreach ($line in $lines) {
            if ($line -cmatch '^workers: (\S+) ([0-9a-f]{64})$' -and $found.Contains($Matches[1]) -and !$readers.ContainsKey($Matches[1])) {
                $readers.Add($Matches[1], $Matches[2])
            }
        }
        foreach ($v in $taken) { if (-not $withdrawn.Contains($v)) { $withdrawn.Add($v) } }
    } elseif ($text.Trim() -ne '') {
        Write-Host "::warning::A published claude-code-ok.txt ($([IO.Path]::GetFileName($path))) did not read as its grammar; it was left out."
    }
}
if ($Version -ne '' -and -not $versions.Contains($Version)) { $versions.Add($Version) }
if ($Version -ne '' -and $withdrawn.Contains($Version)) {
    Write-Host "::warning::Claude Code $Version passed, but it was withdrawn: it stays withdrawn."
}
# A withdrawn version never comes back, from any list merged here.
$versions = @($versions | Where-Object { -not $withdrawn.Contains($_) })

# Oldest first, each once, the newest $Keep kept.
$sorted = New-Object System.Collections.Generic.List[string]
foreach ($v in ($versions | Select-Object -Unique)) {
    $at = 0
    while ($at -lt $sorted.Count -and (Compare-Version $sorted[$at] $v) -lt 0) { $at++ }
    $sorted.Insert($at, $v)
}
if ($sorted.Count -gt $Keep) { $sorted.RemoveRange(0, $sorted.Count - $Keep) }

$sb = New-Object System.Text.StringBuilder
$null = $sb.Append("claude-code-ok: 1`n")
$null = $sb.Append("updated: $Date`n")
foreach ($v in $sorted) { $null = $sb.Append("ok: $v`n") }
foreach ($v in $sorted) {
    if ($readers.ContainsKey($v)) { $null = $sb.Append("workers: $v $($readers[$v])`n") }
}
$taken = New-Object System.Collections.Generic.List[string]
foreach ($v in $withdrawn) {
    $at = 0
    while ($at -lt $taken.Count -and (Compare-Version $taken[$at] $v) -lt 0) { $at++ }
    $taken.Insert($at, $v)
}
foreach ($v in $taken) { $null = $sb.Append("withdrawn: $v`n") }

$outFull = [IO.Path]::GetFullPath($Out)
$dir = Split-Path -Parent $outFull
if ($dir -and -not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Path $dir | Out-Null }
[IO.File]::WriteAllText($outFull, $sb.ToString(), (New-Object System.Text.UTF8Encoding($false)))
$newest = if ($sorted.Count -gt 0) { $sorted[$sorted.Count - 1] } else { 'none' }
Write-Host "write-claude-code-ok: wrote $Out ($($sorted.Count) versions, newest $newest; $($taken.Count) withdrawn)"
exit 0
