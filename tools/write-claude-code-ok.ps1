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
  -Keep of them (the newest kept); `withdrawn:` lines name versions taken back after they passed
  (-Withdraw): they are never listed as `ok:` again, by this run or any later one that merges this
  file, and Switch never installs or offers them. Switch takes the newest; it ignores keys it does not know,
  so later keys can be added without breaking older Switches. A separate file and not a key of
  hub.txt: Hub's parser refuses unknown keys, and hub.txt is fixed per release.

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
  Taking 2.1.335 back (docs/DESIGN.md, "Withdrawing a version"):
  pwsh tools/write-claude-code-ok.ps1 -Withdraw 2.1.335 -Existing old.txt -Out claude-code-ok.txt
#>
[CmdletBinding()]
param(
    [string]$Version = '',
    [string[]]$Withdraw = @(),
    [string[]]$Existing = @(),
    [string]$Out = '',
    [ValidateRange(1, 200)][int]$Keep = 20,
    [string]$Date = '',
    # The grammar's self-check against tools/claude-code-ok-grammar.txt (used by the tests).
    [string]$CheckGrammar = ''
)
$ErrorActionPreference = 'Stop'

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

# One line: 'skip', or 'ok'/'withdrawn' and the version, or 'bad'.
function Read-Line([string]$line) {
    $t = $line.Trim()
    if ($t -eq '' -or $t.StartsWith('#', [StringComparison]::Ordinal)) { return , @('skip') }
    foreach ($key in 'ok', 'withdrawn') {
        if ($t.StartsWith("${key}:", [StringComparison]::Ordinal)) {
            $value = $t.Substring($key.Length + 1).Trim()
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

if ($Out -eq '') { Fail 'give -Out' }
$Withdraw = @($Withdraw | ForEach-Object { $_ -split '[;,]' } | ForEach-Object { $_.Trim() } | Where-Object { $_ -ne '' })
if ($Version -eq '' -and $Withdraw.Count -eq 0) { Fail 'give -Version, -Withdraw or both' }
if ($Version -ne '' -and -not (Test-Version $Version)) { Fail "version '$Version' is not a version" }
foreach ($w in $Withdraw) { if (-not (Test-Version $w)) { Fail "withdrawn version '$w' is not a version" } }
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
$withdrawn = New-Object System.Collections.Generic.List[string]
foreach ($w in $Withdraw) { if (-not $withdrawn.Contains($w)) { $withdrawn.Add($w) } }
$paths = @($Existing | ForEach-Object { $_ -split ';' } | ForEach-Object { $_.Trim() } | Where-Object { $_ -ne '' })
foreach ($path in $paths) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { continue }
    $text = [IO.File]::ReadAllText([IO.Path]::GetFullPath($path))
    $lines = @($text -split "`n" | ForEach-Object { $_.TrimEnd("`r").Trim() } | Where-Object { $_ -ne '' -and -not $_.StartsWith('#') })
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
