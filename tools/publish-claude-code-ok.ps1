<#
.SYNOPSIS
  Merge the checked Claude Code lists onto a release, applying withdrawals from main.
  -Version adds a whole compatibility check's pass; without -Tag, publish on latest.
  Needs gh with contents:write and actions:read. See docs/DESIGN.md, "Withdrawing a version".
#>
[CmdletBinding()]
param(
    [string]$Version = '',
    [string]$Tag = '',
    [ValidateRange(0, 20)][int]$Before = 5
)
$ErrorActionPreference = 'Stop'
$file = 'claude-code-ok.txt'
$pending = 'claude-code-ok.pending.txt'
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

function Get-Inputs($assets) {
    $assets | Where-Object { $_.name -ceq $file -or $_.name -cmatch '^claude-code-ok\.recover-[0-9]+\.txt$' } |
        Sort-Object id
}

function Get-Stamp($inputs) {
    ($inputs | ForEach-Object { "$($_.id):$($_.updated_at)" }) -join ','
}

try {
    :publishAttempt for ($attempt = 1; $attempt -le 5; $attempt++) {
        if ($attempt -gt 1) {
            Write-Warning "The release changed or is busy; reading it again (attempt $attempt of 5)."
            Start-Sleep -Milliseconds (Get-Random -Minimum 500 -Maximum 1500)
        }
        $target = if ($Tag) { $Tag } else { Get-Latest }
        $assets = @(Get-Assets $target)
        $held = $assets | Where-Object name -CEQ $pending
        if ($held) {
            if ($held.label -match '^actions/([0-9]+)/([0-9]+)/[0-9a-f]+$') {
                $status = gh api "$api/actions/runs/$($Matches[1])/attempts/$($Matches[2])" --jq .status
                if ($LASTEXITCODE -ne 0) { throw "Could not check the owner of pending asset $($held.id)." }
                if ($status -eq 'completed') { Save-Recovery $held }
            }
            continue
        }
        $inputs = @(Get-Inputs $assets)
        $stamp = Get-Stamp $inputs
        $listed = @(gh release list --exclude-drafts --exclude-pre-releases --limit ($Before + 5) --json tagName --jq '.[].tagName')
        if ($LASTEXITCODE -ne 0) { throw 'The releases could not be listed.' }
        $tags = @($target) + @($listed | Where-Object { $_ -and $_ -ne $target } | Select-Object -First $Before)
        $existing = @()
        foreach ($from in $tags) {
            $sources = $inputs
            if ($from -ne $target) {
                $other = @(Get-Assets $from)
                $sources = @(Get-Inputs $other)
                # During clobber the pending copy contains the list about to replace the old one.
                $sources += @($other | Where-Object { $_.name -ceq $pending -and $_.state -eq 'uploaded' })
            }
            foreach ($asset in $sources) {
                $path = Join-Path $dir "published-$($asset.id).txt"
                gh release download $from --pattern $asset.name --output $path --clobber
                if ($LASTEXITCODE -ne 0 -or !(Test-Path -LiteralPath $path -PathType Leaf)) {
                    if ((Get-Stamp @(Get-Inputs @(Get-Assets $target))) -ne $stamp) { continue publishAttempt }
                    throw "$from lists $($asset.name) but it could not be downloaded."
                }
                $existing += $path
            }
        }

        $withdrawn = Join-Path $dir 'withdrawn.txt'
        $lines = @(gh api -H 'Accept: application/vnd.github.raw+json' "$api/contents/tools/claude-code-withdrawn.txt?ref=main")
        if ($LASTEXITCODE -ne 0) { throw 'The withdrawals file could not be read from main; nothing was published.' }
        [IO.File]::WriteAllLines($withdrawn, [string[]]$lines, (New-Object System.Text.UTF8Encoding($false)))
        $new = Join-Path $dir $file
        $arguments = @('-NoProfile', '-File', (Join-Path $PSScriptRoot 'write-claude-code-ok.ps1'), '-WithdrawnFile', $withdrawn, '-Out', $new)
        if ($existing.Count) { $arguments += @('-Existing', ($existing -join ';')) }
        if ($Version) { $arguments += @('-Version', $Version) }
        & (Get-Process -Id $PID).Path @arguments
        if ($LASTEXITCODE -ne 0) { throw "$file could not be written." }
        if (!(Select-String -LiteralPath $new -CaseSensitive -Pattern '^(ok|withdrawn):' -Quiet)) {
            Write-Host "Nothing to publish on ${target}: no list, no passed version and no withdrawal."
            return
        }

        # GitHub enforces unique asset names. Without --clobber only one contender gets
        # this slot. It holds the merged bytes as well, since clobber deletes before upload.
        $slot = Join-Path $dir $pending
        Copy-Item -LiteralPath $new -Destination $slot -Force
        gh release upload $target "$slot#$owner"
        if ($LASTEXITCODE -ne 0) { continue }
        $current = @(Get-Assets $target)
        $ours = $current | Where-Object { $_.name -ceq $pending -and $_.label -ceq $owner }
        if (!$ours) { throw "The reservation on $target could not be verified." }
        $clobbering = $false
        try {
            if ((Get-Stamp @(Get-Inputs $current)) -ne $stamp) { continue }
            $clobbering = $true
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
