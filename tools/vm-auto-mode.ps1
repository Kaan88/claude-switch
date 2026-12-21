<#
.SYNOPSIS
Runs the Windows auto-mode MXC test groups inside a disposable VMware clone and
prints one plain result table.

.DESCRIPTION
Safety rules:
- Unconditionally refuses any VM path under E:\VMware (the owner's original VMs),
  even via symlinks, junctions, forward slashes or extended-length paths.
- Verifies the guest sentinel file C:\claude-switch-sandbox-test-machine.txt before
  copying or running anything.
- Never runs any sandboxed command on the host PC.

.EXAMPLE
.\tools\vm-auto-mode.ps1 `
    -VmPath "D:\vm-clones\win11-sandbox-clone\win11.vmx" `
    -TestBinary "path\to\claude_switch_agent-xxxx.exe" `
    -GuestPassword $env:CS_VM_PASSWORD
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string] $VmPath,

    [Parameter(Mandatory)]
    [string] $TestBinary,

    [string] $GuestUser = 'csTestAdmin',

    [string] $GuestPassword = $env:CS_VM_PASSWORD,

    [string] $VmIp = '',

    [ValidateRange(1, 99)]
    [int] $RunNumber = 1,

    [string[]] $Groups = @(
        'smoke',
        'files',
        'protected_files',
        'file_aliases',
        'escape_vectors',
        'limits_and_stop',
        'inbound',
        'observe_crash'
    ),

    [string] $VmrunPath = '',

    [string] $OutDir = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$OriginalVmRoots = @('E:\VMware')
$ExpectedSentinel = 'Claude Switch may set up and break its sandbox on this virtual machine.'

function Normalize-WindowsPath([string]$RawPath) {
    $trimmed = $RawPath.Trim()
    if ($trimmed.StartsWith('\\?\')) {
        $trimmed = $trimmed.Substring(4)
    }
    $full = [IO.Path]::GetFullPath($trimmed)
    if (Test-Path -LiteralPath $full) {
        try {
            $item = Get-Item -LiteralPath $full -Force
            if ($item.LinkTarget) {
                $target = [IO.Path]::GetFullPath($item.LinkTarget)
                return $target.TrimEnd('\')
            }
            $resolved = (Resolve-Path -LiteralPath $full).Path
            if ($resolved.StartsWith('\\?\')) {
                $resolved = $resolved.Substring(4)
            }
            return $resolved.TrimEnd('\')
        } catch {
            return $full.TrimEnd('\')
        }
    }
    return $full.TrimEnd('\')
}

function Assert-SafeClonePath([string]$CandidateVmx) {
    $norm = Normalize-WindowsPath $CandidateVmx
    if (-not (Test-Path -LiteralPath $norm -PathType Leaf)) {
        throw "VM path does not exist as a file: $norm"
    }
    if (-not $norm.EndsWith('.vmx', [StringComparison]::OrdinalIgnoreCase)) {
        throw "VmPath must point to a .vmx file: $norm"
    }
    foreach ($root in $OriginalVmRoots) {
        $refused = (Normalize-WindowsPath $root).TrimEnd('\')
        if ($norm.Equals($refused, [StringComparison]::OrdinalIgnoreCase) -or
            $norm.StartsWith($refused + '\', [StringComparison]::OrdinalIgnoreCase)) {
            throw "REFUSED: $norm is inside the protected original VMs folder ($refused). Use a disposable clone outside $refused."
        }
    }
    # Also walk ancestor directories to catch junctions pointing into E:\VMware.
    $dir = Split-Path -Parent $norm
    while ($dir -and $dir.Length -gt 3) {
        $resolvedDir = Normalize-WindowsPath $dir
        foreach ($root in $OriginalVmRoots) {
            $refused = (Normalize-WindowsPath $root).TrimEnd('\')
            if ($resolvedDir.Equals($refused, [StringComparison]::OrdinalIgnoreCase) -or
                $resolvedDir.StartsWith($refused + '\', [StringComparison]::OrdinalIgnoreCase)) {
                throw "REFUSED: ancestor $dir resolves into protected original VMs folder ($refused)."
            }
        }
        $parent = Split-Path -Parent $dir
        if ($parent -eq $dir) { break }
        $dir = $parent
    }
    return $norm
}

function Find-Vmrun([string]$Explicit) {
    if ($Explicit) {
        if (-not (Test-Path -LiteralPath $Explicit -PathType Leaf)) {
            throw "Specified vmrun.exe not found: $Explicit"
        }
        return $Explicit
    }
    $cmd = Get-Command vmrun.exe -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    foreach ($candidate in @(
        'C:\Program Files (x86)\VMware\VMware Workstation\vmrun.exe',
        'C:\Program Files\VMware\VMware Workstation\vmrun.exe'
    )) {
        if (Test-Path -LiteralPath $candidate -PathType Leaf) { return $candidate }
    }
    throw 'Cannot locate vmrun.exe. Pass -VmrunPath explicitly.'
}

function Invoke-Vmrun([string]$Vmrun, [string[]]$VmArgs) {
    $out = & $Vmrun @VmArgs 2>&1
    if ($LASTEXITCODE -ne 0) {
        throw "vmrun failed (exit $LASTEXITCODE): $($out -join "`n")"
    }
    return $out
}

$SafeVmx = Assert-SafeClonePath $VmPath
if (-not (Test-Path -LiteralPath $TestBinary -PathType Leaf)) {
    throw "TestBinary not found: $TestBinary"
}
$SafeBinary = (Resolve-Path -LiteralPath $TestBinary).Path
if ([string]::IsNullOrEmpty($GuestPassword)) {
    throw 'Pass -GuestPassword or set CS_VM_PASSWORD.'
}
$Vmrun = Find-Vmrun $VmrunPath

if ([string]::IsNullOrEmpty($OutDir)) {
    $OutDir = Join-Path $env:TEMP ('cs-vm-auto-mode-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
}
New-Item -ItemType Directory -Path $OutDir -Force | Out-Null

# Verify the guest carries the disposable test-machine sentinel before touching anything.
$SentinelLocal = Join-Path $OutDir 'sentinel.txt'
Invoke-Vmrun $Vmrun @(
    '-T', 'ws', '-gu', $GuestUser, '-gp', $GuestPassword,
    'CopyFileFromGuestToHost', $SafeVmx,
    'C:\claude-switch-sandbox-test-machine.txt', $SentinelLocal
) | Out-Null
$SentinelText = (Get-Content -LiteralPath $SentinelLocal -Raw).Trim()
if ($SentinelText -ne $ExpectedSentinel) {
    throw "REFUSED: guest sentinel text did not match expected disposable test-machine marker."
}

# Prepare guest folder and copy test build in.
Invoke-Vmrun $Vmrun @(
    '-T', 'ws', '-gu', $GuestUser, '-gp', $GuestPassword,
    'runProgramInGuest', $SafeVmx,
    'C:\Windows\System32\cmd.exe', '/d', '/c', 'if not exist C:\cs-check mkdir C:\cs-check'
) | Out-Null

Invoke-Vmrun $Vmrun @(
    '-T', 'ws', '-gu', $GuestUser, '-gp', $GuestPassword,
    'CopyFileFromHostToGuest', $SafeVmx,
    $SafeBinary, 'C:\cs-check\mxc-tests.exe'
) | Out-Null

$GroupMap = @{
    'smoke'           = @{ Filter = 'sandbox::windows::tests::smoke'; ExtraEnv = '' }
    'files'           = @{ Filter = 'sandbox::windows::tests::vm::files'; ExtraEnv = '' }
    'protected_files' = @{ Filter = 'sandbox::windows::tests::vm::protected_files'; ExtraEnv = '' }
    'file_aliases'    = @{ Filter = 'sandbox::windows::tests::vm::aliases::file_aliases'; ExtraEnv = '' }
    'escape_vectors'  = @{ Filter = 'sandbox::windows::tests::vm::escape::escape_vectors'; ExtraEnv = '' }
    'limits_and_stop' = @{ Filter = 'sandbox::windows::tests::vm::limits_and_stop'; ExtraEnv = '' }
    'inbound'         = @{ Filter = 'sandbox::windows::tests::vm::inbound'; ExtraEnv = '' }
    'network'         = @{ Filter = 'sandbox::windows::tests::vm::network'; ExtraEnv = "`$env:CS_VM_IP='$VmIp';" }
    'observe_crash'   = @{ Filter = 'sandbox::windows::tests::vm::observe'; ExtraEnv = "`$env:PHASE='crash';`$env:CS_VM_RUN='$RunNumber';" }
    'observe_after'   = @{ Filter = 'sandbox::windows::tests::vm::observe'; ExtraEnv = "`$env:PHASE='after';`$env:CS_VM_RUN='$RunNumber';" }
}

$EffectiveGroups = [System.Collections.Generic.List[string]]::new()
foreach ($g in $Groups) { $EffectiveGroups.Add($g) }
if ($VmIp -and -not $EffectiveGroups.Contains('network')) {
    $EffectiveGroups.Add('network')
}

$Rows = [System.Collections.Generic.List[pscustomobject]]::new()
$AnyFailure = $false

foreach ($group in $EffectiveGroups) {
    if (-not $GroupMap.ContainsKey($group)) {
        throw "Unknown test group: $group. Valid groups: $($GroupMap.Keys -join ', ')"
    }
    if ($group -eq 'network' -and [string]::IsNullOrWhiteSpace($VmIp)) {
        throw 'The network group requires -VmIp <guest-private-ipv4>.'
    }
    $spec = $GroupMap[$group]
    $guestLog = "C:\cs-check\out-$group.log"
    $guestExit = "C:\cs-check\out-$group.exit"
    $psCmd = "$($spec.ExtraEnv) & C:\cs-check\mxc-tests.exe --ignored --exact $($spec.Filter) --nocapture *> '$guestLog'; `$LASTEXITCODE | Set-Content -Encoding ascii -LiteralPath '$guestExit'"

    & $Vmrun -T ws -gu $GuestUser -gp $GuestPassword runProgramInGuest $SafeVmx `
        'C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe' `
        '-NoProfile' '-NonInteractive' '-Command' $psCmd | Out-Null

    $localLog = Join-Path $OutDir "$group.log"
    $localExit = Join-Path $OutDir "$group.exit"
    Invoke-Vmrun $Vmrun @(
        '-T', 'ws', '-gu', $GuestUser, '-gp', $GuestPassword,
        'CopyFileFromGuestToHost', $SafeVmx, $guestLog, $localLog
    ) | Out-Null
    Invoke-Vmrun $Vmrun @(
        '-T', 'ws', '-gu', $GuestUser, '-gp', $GuestPassword,
        'CopyFileFromGuestToHost', $SafeVmx, $guestExit, $localExit
    ) | Out-Null

    $code = [int]((Get-Content -LiteralPath $localExit -Raw).Trim())
    $lines = @(Get-Content -LiteralPath $localLog)
    $parsedCount = 0
    foreach ($line in $lines) {
        if ($line.StartsWith('VM_ROW|')) {
            $parts = $line.Split('|', 8)
            if ($parts.Length -ge 8) {
                $status = $parts[6]
                if ($status -eq 'FAIL') { $AnyFailure = $true }
                $Rows.Add([pscustomobject]@{
                    Group   = $parts[1]
                    Check   = $parts[2]
                    Control = $parts[3]
                    Offline = $parts[4]
                    Online  = $parts[5]
                    Status  = $status
                    Note    = $parts[7]
                })
                $parsedCount++
            }
        }
    }
    if ($parsedCount -eq 0 -or $code -ne 0) {
        if ($code -ne 0) { $AnyFailure = $true }
        if ($parsedCount -eq 0) {
            $Rows.Add([pscustomobject]@{
                Group   = $group
                Check   = 'group_result'
                Control = 'n/a'
                Offline = "exit=$code"
                Online  = 'n/a'
                Status  = if ($code -eq 0) { 'PASS' } else { 'FAIL' }
                Note    = "See $localLog"
            })
        }
    }
}

Write-Output ''
Write-Output 'Windows auto mode VM results'
Write-Output '============================'
Write-Output ('Clone: ' + $SafeVmx)
Write-Output ('Logs:  ' + $OutDir)
Write-Output ''
Write-Output '| Group | Check | Control | Offline | Online | Status | Note |'
Write-Output '|---|---|---|---|---|---|---|'
foreach ($r in $Rows) {
    Write-Output "| $($r.Group) | $($r.Check) | $($r.Control) | $($r.Offline) | $($r.Online) | $($r.Status) | $($r.Note) |"
}
$passed = @($Rows | Where-Object { $_.Status -eq 'PASS' }).Count
$failed = @($Rows | Where-Object { $_.Status -eq 'FAIL' }).Count
$info = @($Rows | Where-Object { $_.Status -notin 'PASS', 'FAIL' }).Count
Write-Output ''
Write-Output "Summary: $passed PASS, $failed FAIL, $info INFO (total $($Rows.Count) rows)"

if ($AnyFailure) {
    exit 1
}
exit 0
