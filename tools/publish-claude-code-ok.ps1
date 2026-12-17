<#
.SYNOPSIS
  Merge the checked Claude Code lists onto a release, applying withdrawals from main.
  -Version adds a whole compatibility check's pass; without -Tag, publish on latest.
  Needs gh with contents:write and actions:read. See docs/DESIGN.md, "Withdrawing a version".
#>
[CmdletBinding()]
param(
    [string]$Version = '',
    [string]$WorkerReader = '',
    [string]$Tag = '',
    [switch]$IncludeCheckoutWithdrawals,
    [ValidateRange(0, 20)][int]$Before = 5
)
$ErrorActionPreference = 'Stop'
$file = 'claude-code-ok.txt'
$pending = 'claude-code-ok.pending.txt'
$recoveryName = '^claude-code-ok\.recover-[0-9]+\.txt$'
$api = 'repos/{owner}/{repo}'
$nonce = [Guid]::NewGuid().ToString('N')
$owner = "local-$nonce"
if ($env:GITHUB_RUN_ID -and $env:GITHUB_RUN_ATTEMPT) {
    $owner = "actions/$env:GITHUB_RUN_ID/$env:GITHUB_RUN_ATTEMPT/$nonce"
}
$dir = Join-Path ([IO.Path]::GetTempPath()) "claude-code-ok-$nonce"
$null = New-Item -ItemType Directory -Path $dir

function Get-Latest {
    $latest = gh release view --json tagName --jq .tagName
    if ($LASTEXITCODE -ne 0 -or !$latest) { throw 'The newest release could not be found.' }
    return $latest
}

function Get-Assets($tagName) {
    $escaped = [Uri]::EscapeDataString($tagName)
    $json = gh api "$api/releases/tags/$escaped" --jq '.assets'
    if ($LASTEXITCODE -ne 0 -or !$json) { throw "The assets of $tagName could not be listed." }
    $decoded = $json -join "`n" | ConvertFrom-Json
    foreach ($asset in $decoded) { $asset }
}

# A cancelled clobber can leave only the pending copy. Reclaim it by id, keeping the
# merged bytes for the next attempt. Never take the reservation from a live workflow.
function Save-Recovery($asset) {
    $null = gh api --method PATCH "$api/releases/assets/$($asset.id)" -f "name=claude-code-ok.recover-$($asset.id).txt"
    if ($LASTEXITCODE -ne 0) { throw "Could not preserve pending asset $($asset.id) for recovery." }
}

function Remove-Asset($asset) {
    $null = gh api --method DELETE "$api/releases/assets/$($asset.id)"
    if ($LASTEXITCODE -ne 0) { throw "Could not remove temporary asset $($asset.id)." }
}

# GitHub's own clock, from the Date header of a cheap API call, so a reservation's age does not
# depend on this machine's clock. $null when it cannot be read: the reservation is then kept.
function Get-ServerNow {
    $head = @(gh api -i rate_limit 2>$null)
    if ($LASTEXITCODE -ne 0) { return $null }
    foreach ($line in $head) {
        if ($line -match '^\s*$') { break }
        if ($line -match '^Date:\s*(.+?)\s*$') {
            $parsed = [DateTimeOffset]::MinValue
            $style = [Globalization.DateTimeStyles]::AssumeUniversal
            if ([DateTimeOffset]::TryParse($Matches[1], [Globalization.CultureInfo]::InvariantCulture, $style, [ref]$parsed)) {
                return $parsed
            }
        }
    }
    return $null
}

function Test-CanReclaim($asset) {
    if ($asset.label -match '^actions/([0-9]+)/([0-9]+)/[0-9a-f]+$') {
        $status = gh api "$api/actions/runs/$($Matches[1])/attempts/$($Matches[2])" --jq .status
        if ($LASTEXITCODE -ne 0) { throw "Could not check the owner of asset $($asset.id)." }
        return $status -eq 'completed'
    }
    # A local upload also says "starter" while gh is still sending it. Without a run
    # to check, keep the reservation unless its creation time shows it is abandoned.
    if ($asset.name -ceq $pending) {
        $created = $asset.created_at -as [DateTimeOffset]
        if ($asset.state -ne 'starter' -or $null -eq $created) { return $false }
        $now = Get-ServerNow
        return $null -ne $now -and $created -lt $now.AddMinutes(-10)
    }
    return $asset.state -ne 'uploaded'
}

function Get-Inputs($assets, [switch]$IncludePending) {
    $assets | Where-Object {
        $_.state -eq 'uploaded' -and
        ($_.name -ceq $file -or $_.name -cmatch $recoveryName -or ($IncludePending -and $_.name -ceq $pending))
    } |
        Sort-Object id
}

function Get-Stamp($inputs) {
    ($inputs | ForEach-Object { "$($_.name):$($_.id):$($_.updated_at)" }) -join ','
}

# A list's lines without its date: two lists that say the same thing.
function Get-Said([string]$path) {
    $lines = [IO.File]::ReadAllText($path) -split "`n" | ForEach-Object { $_.TrimEnd("`r") }
    ($lines | Where-Object { -not $_.StartsWith('updated:', [StringComparison]::Ordinal) }) -join "`n"
}

try {
    :publishAttempt for ($attempt = 1; $attempt -le 5; $attempt++) {
        if ($attempt -gt 1) {
            Write-Warning "The release changed or is busy; reading it again (attempt $attempt of 5)."
            Start-Sleep -Milliseconds (Get-Random -Minimum 500 -Maximum 1500)
        }
        $target = if ($Tag) { $Tag } else { Get-Latest }
        $assets = @(Get-Assets $target)
        foreach ($asset in $assets) {
            if ($asset.name -ceq $pending -or ($asset.name -cmatch $recoveryName -and $asset.state -ne 'uploaded')) {
                if (Test-CanReclaim $asset) {
                    if ($asset.state -eq 'uploaded') { Save-Recovery $asset } else { Remove-Asset $asset }
                }
            }
        }
        if ($assets.name -ccontains $pending) { continue }
        $inputs = @(Get-Inputs $assets)
        $stamp = Get-Stamp $inputs
        $listed = @(gh release list --exclude-drafts --exclude-pre-releases --limit ($Before + 5) --json tagName --jq '.[].tagName')
        if ($LASTEXITCODE -ne 0) { throw 'The releases could not be listed.' }
        $tags = @($target) + @($listed | Where-Object { $_ -and $_ -ne $target } | Select-Object -First $Before)
        $existing = @()
        foreach ($from in $tags) {
            $sources = $inputs
            $older = $from -ne $target
            if ($older) {
                # During clobber the pending copy contains the list about to replace the old one.
                $sources = @(Get-Inputs @(Get-Assets $from) -IncludePending)
            }
            foreach ($asset in $sources) {
                $path = Join-Path $dir "published-$($asset.id).txt"
                gh release download $from --pattern $asset.name --output $path --clobber
                if ($LASTEXITCODE -ne 0 -or !(Test-Path -LiteralPath $path -PathType Leaf)) {
                    $fresh = @(Get-Inputs @(Get-Assets $from) -IncludePending:$older)
                    if ((Get-Stamp $fresh) -ne (Get-Stamp $sources)) { continue publishAttempt }
                    throw "$from lists $($asset.name) but it could not be downloaded."
                }
                $existing += $path
            }
        }

        $withdrawn = Join-Path $dir 'withdrawn.txt'
        $lines = @(gh api -H 'Accept: application/vnd.github.raw+json' "$api/contents/tools/claude-code-withdrawn.txt?ref=main")
        if ($LASTEXITCODE -ne 0) { throw 'The withdrawals file could not be read from main; nothing was published.' }
        if ($IncludeCheckoutWithdrawals) {
            $lines += [IO.File]::ReadAllLines((Join-Path $PSScriptRoot 'claude-code-withdrawn.txt'))
        }
        [IO.File]::WriteAllLines($withdrawn, [string[]]$lines, (New-Object System.Text.UTF8Encoding($false)))
        $new = Join-Path $dir $file
        $arguments = @('-NoProfile', '-File', (Join-Path $PSScriptRoot 'write-claude-code-ok.ps1'), '-WithdrawnFile', $withdrawn, '-Out', $new)
        if ($existing.Count) { $arguments += @('-Existing', ($existing -join ';')) }
        if ($Version) { $arguments += @('-Version', $Version) }
        if ($WorkerReader) { $arguments += @('-WorkerReader', $WorkerReader) }
        & (Get-Process -Id $PID).Path @arguments
        if ($LASTEXITCODE -ne 0) { throw "$file could not be written." }
        if (!(Select-String -LiteralPath $new -CaseSensitive -Pattern '^(ok|withdrawn):' -Quiet)) {
            Write-Host "Nothing to publish on ${target}: no list, no passed version and no withdrawal."
            return
        }

        # The release has this list already (its date aside): nothing is uploaded. An upload
        # with --clobber deletes the file before it uploads it again, and for that moment
        # releases/latest/download/ has none (the carry runs again right after a release became
        # the newest, usually with nothing new).
        $own = @($inputs | Where-Object { $_.name -ceq $file })
        if ($inputs.Count -eq 1 -and $own.Count -eq 1) {
            $have = Join-Path $dir "published-$($own[0].id).txt"
            if ((Test-Path -LiteralPath $have -PathType Leaf) -and (Get-Said $have) -ceq (Get-Said $new)) {
                if (!$Tag -and (Get-Latest) -ne $target) { continue }
                Write-Host "$file on $target says this already: nothing was uploaded."
                return
            }
        }

        # GitHub enforces unique asset names. Without --clobber only one contender gets
        # this slot. It holds the merged bytes as well, since clobber deletes before upload.
        $slot = Join-Path $dir $pending
        Copy-Item -LiteralPath $new -Destination $slot -Force
        gh release upload $target "$slot#$owner"
        $reserved = $LASTEXITCODE -eq 0
        $current = @(Get-Assets $target)
        $ours = $current | Where-Object { $_.name -ceq $pending -and $_.label -ceq $owner }
        if (!$reserved) {
            # Our own reservation, in whatever state the failed upload left it.
            foreach ($mine in @($ours)) { Remove-Asset $mine }
            continue
        }
        if ($ours.state -ne 'uploaded') { throw "The reservation on $target could not be verified." }
        $clobbering = $false
        try {
            if ((Get-Stamp @(Get-Inputs $current)) -ne $stamp) { continue }
            $clobbering = $true
            # A starter can reserve the public name without appearing among gh's downloadable assets.
            foreach ($starter in $current | Where-Object { $_.name -ceq $file -and $_.state -eq 'starter' }) {
                Remove-Asset $starter
            }
            gh release upload $target $new --clobber
            if ($LASTEXITCODE -ne 0) { throw "$file could not be uploaded to $target." }
            $clobbering = $false
            foreach ($old in $inputs | Where-Object name -CNE $file) { Remove-Asset $old }
        } finally {
            if ($clobbering) { Save-Recovery $ours } else { Remove-Asset $ours }
        }
        if (!$Tag -and (Get-Latest) -ne $target) { continue }
        Write-Host "Published $file on $target."
        return
    }
    throw "Could not publish $file after five attempts; inspect the conflicting release assets and retry."
} finally {
    Remove-Item -LiteralPath $dir -Recurse -Force
}
