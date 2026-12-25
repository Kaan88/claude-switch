<#
.SYNOPSIS
Runs the Windows auto-mode MXC test groups inside a disposable VMware clone and
prints one plain result table with zero false passes.

.DESCRIPTION
Safety rules:
- Resolves the canonical final filesystem path of the VMX and every ancestor via
  Win32 GetFinalPathNameByHandleW; refuses any ambiguous resolution or any path
  under E:\VMware (the owner's original VMs).
- Requires positive disposable-clone identification (host clone marker file beside
  the VMX, non-original displayName, and guest sentinel + VMware BIOS + csTestAdmin).
- Enforces strict per-process timeouts on every vmrun, vmcli, and guest command.
- Requires fresh run IDs, exactly one executed Rust test per group, completion
  markers, and the full expected check inventory (missing or NOT_PROVEN rows
  fail the run).
- Supports the complete crash and real hard-power-off recovery lifecycle.
- Never runs any sandboxed command on the host PC.

.EXAMPLE
.\tools\vm-auto-mode.ps1 `
    -VmPath "C:\path\to\vm-clone\Switch-AutoMode.vmx" `
    -TestBinary "path\to\claude_switch_agent-xxxx.exe" `
    -GuestPasswordDpapiFile "C:\path\to\vm-clone\csTestAdmin.dpapi"
#>
[CmdletBinding()]
param(
    [string] $VmPath = '',

    [string] $TestBinary = '',

    [string] $GuestUser = 'csTestAdmin',

    [string] $GuestPassword = $env:CS_VM_PASSWORD,

    [string] $GuestPasswordDpapiFile = '',

    [string] $VmIp = '',

    [ValidateRange(1, 99)]
    [int] $RunNumber = 1,

    [string[]] $Groups = @(
        'smoke',
        'files',
        'protected_files',
        'file_aliases',
        'escape_vectors',
        'window_messages',
        'limits_and_stop',
        'inbound',
        'builds',
        'git_main',
        'git_worktree',
        'git_extra',
        'rules_scope',
        'secret_leak',
        'session_stop',
        'observe_crash',
        'observe_power'
    ),

    [switch] $Partial,

    [switch] $SelfTest,

    [int] $GroupTimeoutSeconds = 300,

    [string] $VmrunPath = '',

    [string] $VmcliPath = '',

    [string] $OutDir = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$OriginalVmRoots = @('E:\VMware')
$ForbiddenDisplayNames = @('Purge-CleanPro', 'Inbound-Win11-Test', 'Linux-CI')
$ExpectedCloneMarker = 'Claude Switch disposable auto-mode VM clone'
$ExpectedSentinel = 'Claude Switch may set up and break its sandbox on this virtual machine.'

Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;

public static class CsFinalPath {
    private const uint FILE_READ_ATTRIBUTES = 0x80;
    private const uint FILE_SHARE_READ = 1;
    private const uint FILE_SHARE_WRITE = 2;
    private const uint FILE_SHARE_DELETE = 4;
    private const uint OPEN_EXISTING = 3;
    private const uint FILE_FLAG_BACKUP_SEMANTICS = 0x02000000;
    private const uint FILE_NAME_NORMALIZED = 0x0;

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr CreateFileW(
        string lpFileName, uint dwDesiredAccess, uint dwShareMode,
        IntPtr lpSecurityAttributes, uint dwCreationDisposition,
        uint dwFlagsAndAttributes, IntPtr hTemplateFile);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern uint GetFinalPathNameByHandleW(
        IntPtr hFile, StringBuilder lpszFilePath, uint cchFilePath, uint dwFlags);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool CloseHandle(IntPtr hObject);

    public static string ResolveFinalPath(string path) {
        IntPtr h = CreateFileW(
            path, FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            IntPtr.Zero, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, IntPtr.Zero);
        if (h == IntPtr.Zero || h == new IntPtr(-1)) {
            throw new Win32Exception(Marshal.GetLastWin32Error(), "Cannot open handle for final path resolution: " + path);
        }
        try {
            var sb = new StringBuilder(1024);
            uint n = GetFinalPathNameByHandleW(h, sb, (uint)sb.Capacity, FILE_NAME_NORMALIZED);
            if (n == 0) {
                throw new Win32Exception(Marshal.GetLastWin32Error(), "GetFinalPathNameByHandleW failed: " + path);
            }
            if (n >= sb.Capacity) {
                sb = new StringBuilder((int)n + 16);
                n = GetFinalPathNameByHandleW(h, sb, (uint)sb.Capacity, FILE_NAME_NORMALIZED);
                if (n == 0 || n >= sb.Capacity) {
                    throw new Win32Exception(Marshal.GetLastWin32Error(), "GetFinalPathNameByHandleW retry failed: " + path);
                }
            }
            string raw = sb.ToString();
            if (raw.StartsWith(@"\\?\UNC\", StringComparison.OrdinalIgnoreCase)) {
                return @"\\" + raw.Substring(8);
            }
            if (raw.StartsWith(@"\\?\", StringComparison.OrdinalIgnoreCase)) {
                return raw.Substring(4);
            }
            return raw;
        } finally {
            CloseHandle(h);
        }
    }
}
'@

function Resolve-StrictPath([string]$RawPath) {
    $trimmed = $RawPath.Trim()
    if ([string]::IsNullOrWhiteSpace($trimmed)) { throw 'Empty path refused.' }
    if ($trimmed.StartsWith('\\?\')) { $trimmed = $trimmed.Substring(4) }
    $full = [IO.Path]::GetFullPath($trimmed)
    if (-not (Test-Path -LiteralPath $full)) {
        throw "Path does not exist: $full"
    }
    $final = [CsFinalPath]::ResolveFinalPath($full).TrimEnd('\')
    if ([string]::IsNullOrWhiteSpace($final)) {
        throw "Ambiguous final path resolution for: $full"
    }
    return $final
}

function Assert-NotUnderProtectedRoots([string]$FinalPath, [string]$Context) {
    foreach ($root in $OriginalVmRoots) {
        $refused = if (Test-Path -LiteralPath $root) {
            Resolve-StrictPath $root
        } else {
            [IO.Path]::GetFullPath($root).TrimEnd('\')
        }
        if ($FinalPath.Equals($refused, [StringComparison]::OrdinalIgnoreCase) -or
            $FinalPath.StartsWith($refused + '\', [StringComparison]::OrdinalIgnoreCase)) {
            throw "REFUSED ($Context): $FinalPath resolves inside protected original VMs folder ($refused)."
        }
    }
}

function Assert-SafeClonePath([string]$CandidateVmx) {
    if (-not (Test-Path -LiteralPath $CandidateVmx -PathType Leaf)) {
        throw "VM path does not exist as a file: $CandidateVmx"
    }
    $finalVmx = Resolve-StrictPath $CandidateVmx
    if (-not $finalVmx.EndsWith('.vmx', [StringComparison]::OrdinalIgnoreCase)) {
        throw "VmPath must resolve to a .vmx file: $finalVmx"
    }
    Assert-NotUnderProtectedRoots $finalVmx 'vmx'

    # Walk every ancestor directory and resolve its true final path too.
    $dir = Split-Path -Parent $finalVmx
    while ($dir -and $dir.Length -gt 3) {
        $finalDir = Resolve-StrictPath $dir
        Assert-NotUnderProtectedRoots $finalDir "ancestor $dir"
        $parent = Split-Path -Parent $dir
        if ($parent -eq $dir) { break }
        $dir = $parent
    }

    # Positive disposable-clone identification on host.
    $vmxDir = Split-Path -Parent $finalVmx
    $markerFile = Join-Path $vmxDir 'disposable-clone.txt'
    if (-not (Test-Path -LiteralPath $markerFile -PathType Leaf)) {
        throw "REFUSED: positive clone marker missing ($markerFile). Create it only inside a disposable clone folder."
    }
    $markerText = (Get-Content -LiteralPath $markerFile -Raw).Trim()
    if ($markerText -cne $ExpectedCloneMarker) {
        throw "REFUSED: positive clone marker text mismatch in $markerFile."
    }
    $vmxText = Get-Content -LiteralPath $finalVmx -Raw
    foreach ($forbidden in $ForbiddenDisplayNames) {
        if ($vmxText -match ('(?m)^displayName\s*=\s*"' + [regex]::Escape($forbidden) + '"')) {
            throw "REFUSED: VM displayName matches forbidden original VM '$forbidden'."
        }
    }
    return $finalVmx
}

function Find-VmwareTool([string]$Explicit, [string]$ExeName) {
    if ($Explicit) {
        if (-not (Test-Path -LiteralPath $Explicit -PathType Leaf)) {
            throw "Specified $ExeName not found: $Explicit"
        }
        return (Resolve-Path -LiteralPath $Explicit).Path
    }
    $cmd = Get-Command $ExeName -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    foreach ($candidate in @(
        "C:\Program Files\VMware\VMware Workstation\$ExeName",
        "C:\Program Files (x86)\VMware\VMware Workstation\$ExeName"
    )) {
        if (Test-Path -LiteralPath $candidate -PathType Leaf) { return $candidate }
    }
    throw "Cannot locate $ExeName. Pass path explicitly."
}

function Invoke-TimedTool {
    param(
        [Parameter(Mandatory)][string] $FilePath,
        [Parameter(Mandatory)][string[]] $ToolArgs,
        [int] $TimeoutSeconds = 60,
        [switch] $AllowNonZero
    )
    $psi = [System.Diagnostics.ProcessStartInfo]::new()
    $psi.FileName = $FilePath
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true
    foreach ($a in $ToolArgs) { [void]$psi.ArgumentList.Add($a) }

    $proc = [System.Diagnostics.Process]::new()
    $proc.StartInfo = $psi
    if (-not $proc.Start()) { throw "Failed to start $FilePath" }
    $outTask = $proc.StandardOutput.ReadToEndAsync()
    $errTask = $proc.StandardError.ReadToEndAsync()
    $exited = $proc.WaitForExit($TimeoutSeconds * 1000)
    if (-not $exited) {
        try { $proc.Kill($true) } catch {}
        try { $proc.WaitForExit(3000) | Out-Null } catch {}
        return [pscustomobject]@{ ExitCode = -1; TimedOut = $true; StdOut = ''; StdErr = "TIMEOUT after ${TimeoutSeconds}s" }
    }
    $readerDeadlineMs = 5000
    $outDone = $outTask.Wait($readerDeadlineMs)
    $errDone = $errTask.Wait($readerDeadlineMs)
    if (-not $outDone -or -not $errDone) {
        try { $proc.Kill($true) } catch {}
        $proc.Dispose()
        $partialOut = if ($outDone) { $outTask.Result } else { '' }
        $partialErr = if ($errDone) { $errTask.Result } else { '' }
        $msg = "OUTPUT READER TIMEOUT after ${readerDeadlineMs}ms (leaked handle)"
        if (-not $AllowNonZero) { throw "$FilePath $msg" }
        return [pscustomobject]@{ ExitCode = -1; TimedOut = $true; StdOut = $partialOut; StdErr = "$partialErr $msg".Trim() }
    }
    $stdout = $outTask.Result
    $stderr = $errTask.Result
    $code = $proc.ExitCode
    $proc.Dispose()
    if (-not $AllowNonZero -and $code -ne 0) {
        throw "$FilePath failed (exit $code): $stdout $stderr"
    }
    return [pscustomobject]@{ ExitCode = $code; TimedOut = $false; StdOut = $stdout; StdErr = $stderr }
}

function Invoke-SafeVmrun([string]$Vmrun, [string]$SafeVmx, [string[]]$VmArgs, [int]$TimeoutSeconds = 60, [switch]$AllowNonZero) {
    if ($VmArgs -contains 'installTools') { throw 'REFUSED: vmrun installTools is forbidden.' }
    $hasClone = $false
    foreach ($a in $VmArgs) {
        if ($a -like 'E:\VMware*') { throw "REFUSED: argument touches protected E:\VMware: $a" }
        if ($a -ceq $SafeVmx) { $hasClone = $true }
    }
    if (-not $hasClone -and $VmArgs -notcontains 'list') {
        throw 'REFUSED: vmrun call does not target verified clone VMX.'
    }
    $res = Invoke-TimedTool -FilePath $Vmrun -ToolArgs $VmArgs -TimeoutSeconds $TimeoutSeconds -AllowNonZero:$AllowNonZero
    if ($res.TimedOut -and -not $AllowNonZero) {
        throw "vmrun timed out after ${TimeoutSeconds}s"
    }
    return $res
}

function Invoke-SafeVmcli([string]$Vmcli, [string]$SafeVmx, [string[]]$CliArgs, [int]$TimeoutSeconds = 30, [switch]$AllowNonZero) {
    $hasClone = $false
    foreach ($a in $CliArgs) {
        if ($a -like 'E:\VMware*') { throw "REFUSED: argument touches protected E:\VMware: $a" }
        if ($a -ceq $SafeVmx) { $hasClone = $true }
    }
    if (-not $hasClone) { throw 'REFUSED: vmcli call does not target verified clone VMX.' }
    $res = Invoke-TimedTool -FilePath $Vmcli -ToolArgs $CliArgs -TimeoutSeconds $TimeoutSeconds -AllowNonZero:$AllowNonZero
    if ($res.TimedOut -and -not $AllowNonZero) {
        throw "vmcli timed out after ${TimeoutSeconds}s"
    }
    return $res
}

function Capture-GuestDiagnosticShot([string]$Vmcli, [string]$SafeVmx, [string]$OutDir, [string]$Label) {
    try {
        $shot = Join-Path $OutDir ("diag-$Label-" + (Get-Date -Format 'HHmmss') + '.png')
        $null = Invoke-SafeVmcli $Vmcli $SafeVmx @($SafeVmx, 'MKS', 'captureScreenshot', $shot) -TimeoutSeconds 20 -AllowNonZero
    } catch {}
}

function Send-GuestHid([string]$Vmcli, [string]$SafeVmx, [int]$Code, [int]$Mod = 0) {
    $null = Invoke-SafeVmcli $Vmcli $SafeVmx @($SafeVmx, 'MKS', 'sendKeyEvent', [string]($Code * 65536 + 7), [string]$Mod) -TimeoutSeconds 15
    Start-Sleep -Milliseconds 35
}

function Send-GuestText([string]$Vmcli, [string]$SafeVmx, [string]$Text) {
    foreach ($ch in $Text.ToCharArray()) {
        $i = '1234567890'.IndexOf($ch)
        $s = '!@#$%^&*()'.IndexOf($ch)
        if ($i -ge 0) { Send-GuestHid $Vmcli $SafeVmx (30 + $i) 0; continue }
        if ($s -ge 0) { Send-GuestHid $Vmcli $SafeVmx (30 + $s) 2; continue }
        if ([char]::IsLetter($ch)) {
            $code = [int][char]::ToLowerInvariant($ch) - 93
            $mod = if ([char]::IsUpper($ch)) { 2 } else { 0 }
            Send-GuestHid $Vmcli $SafeVmx $code $mod
            continue
        }
        switch ($ch) {
            ' ' { Send-GuestHid $Vmcli $SafeVmx 44 0 }
            '-' { Send-GuestHid $Vmcli $SafeVmx 45 0 }
            '_' { Send-GuestHid $Vmcli $SafeVmx 45 2 }
            '=' { Send-GuestHid $Vmcli $SafeVmx 46 0 }
            '+' { Send-GuestHid $Vmcli $SafeVmx 46 2 }
            '\' { Send-GuestHid $Vmcli $SafeVmx 49 0 }
            ';' { Send-GuestHid $Vmcli $SafeVmx 51 0 }
            ':' { Send-GuestHid $Vmcli $SafeVmx 51 2 }
            "'" { Send-GuestHid $Vmcli $SafeVmx 52 0 }
            '"' { Send-GuestHid $Vmcli $SafeVmx 52 2 }
            ',' { Send-GuestHid $Vmcli $SafeVmx 54 0 }
            '.' { Send-GuestHid $Vmcli $SafeVmx 55 0 }
            '/' { Send-GuestHid $Vmcli $SafeVmx 56 0 }
            default { throw "Unsupported HID character in guest sign-in" }
        }
    }
}

function Encode-PsCommand([string]$Script) {
    return [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($Script))
}

function Test-GuestProfileLoaded([string]$Vmrun, [string]$SafeVmx, [string]$User, [string]$Pass) {
    $ps = '$sid=[Security.Principal.WindowsIdentity]::GetCurrent().User.Value; if(Test-Path -LiteralPath ("Registry::HKEY_USERS\"+$sid+"_Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppContainer\Mappings")){exit 0}else{exit 42}'
    $res = Invoke-SafeVmrun $Vmrun $SafeVmx @(
        '-T', 'ws', '-gu', $User, '-gp', $Pass,
        'runProgramInGuest', $SafeVmx,
        'C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe',
        '-NoProfile', '-NonInteractive', '-EncodedCommand', (Encode-PsCommand $ps)
    ) -TimeoutSeconds 30 -AllowNonZero
    return (-not $res.TimedOut -and $res.ExitCode -eq 0)
}

function Ensure-GuestInteractiveSignIn([string]$Vmrun, [string]$Vmcli, [string]$SafeVmx, [string]$User, [string]$Pass, [string]$OutDir) {
    if (Test-GuestProfileLoaded $Vmrun $SafeVmx $User $Pass) { return $true }
    for ($attempt = 1; $attempt -le 2; $attempt++) {
        # Lock current desktop (tester auto-logon) -> dismiss lock screen -> select csTestAdmin -> enter password immediately.
        Send-GuestHid $Vmcli $SafeVmx 15 8
        Start-Sleep -Seconds 2
        Send-GuestHid $Vmcli $SafeVmx 40 0
        Start-Sleep -Seconds 2
        1..4 | ForEach-Object { Send-GuestHid $Vmcli $SafeVmx 43 2; Start-Sleep -Milliseconds 150 }
        Send-GuestHid $Vmcli $SafeVmx 81 0
        Start-Sleep -Milliseconds 200
        Send-GuestHid $Vmcli $SafeVmx 40 0
        Start-Sleep -Milliseconds 800
        Send-GuestText $Vmcli $SafeVmx $Pass
        Send-GuestHid $Vmcli $SafeVmx 40 0
        Start-Sleep -Seconds 15
        if (Test-GuestProfileLoaded $Vmrun $SafeVmx $User $Pass) { return $true }
        Capture-GuestDiagnosticShot $Vmcli $SafeVmx $OutDir "signin-retry-$attempt"
    }
    return $false
}

$MandatoryFullSuite = @(
    'smoke','files','protected_files','file_aliases','escape_vectors','window_messages',
    'limits_and_stop','inbound','builds','git_main','git_worktree','git_extra','network','sites','rules_scope','secret_leak','session_stop','observe_crash','observe_power'
)

function Evaluate-SuiteVerdict {
    param(
        [string[]] $Mandatory,
        [string[]] $ExecutedGroups,
        [object[]] $AllRows,
        [switch] $IsPartial
    )
    $omitted = @($Mandatory | Where-Object { $ExecutedGroups -notcontains $_ })
    $missingRows = @($AllRows | Where-Object { $_.Control -eq 'missing' -or $_.Offline -eq 'MISSING' })
    $knownLimitRows = @($AllRows | Where-Object { $_.Status -eq 'KNOWN_LIMIT' })
    $failingRows = @($AllRows | Where-Object { $_.Status -notin 'PASS', 'KNOWN_LIMIT' })

    if ($omitted.Count -gt 0 -and -not $IsPartial) {
        return [pscustomobject]@{
            ExitCode = 1
            Verdict  = "FAIL (INCOMPLETE SUITE - omitted mandatory groups: $($omitted -join ', '); pass -Partial only for explicit partial runs)"
            Omitted  = $omitted
            IsFullPass = $false
        }
    }
    if ($missingRows.Count -gt 0 -or $failingRows.Count -gt 0) {
        $prefix = if ($omitted.Count -gt 0) { 'PARTIAL RUN FAILED' } else { 'FAIL' }
        return [pscustomobject]@{
            ExitCode = 1
            Verdict  = "$prefix ($($failingRows.Count) failing/non-PASS row(s), $($missingRows.Count) missing expected row(s), $($knownLimitRows.Count) known limit(s))"
            Omitted  = $omitted
            IsFullPass = $false
        }
    }
    if ($omitted.Count -gt 0) {
        return [pscustomobject]@{
            ExitCode = 0
            Verdict  = "PARTIAL RUN (NOT A FULL PASS - omitted mandatory groups: $($omitted -join ', '); $($knownLimitRows.Count) known limit(s))"
            Omitted  = $omitted
            IsFullPass = $false
        }
    }
    $klNote = if ($knownLimitRows.Count -gt 0) { "; $($knownLimitRows.Count) documented known limit(s) listed separately" } else { '' }
    return [pscustomobject]@{
        ExitCode = 0
        Verdict  = "FULL PASS (all mandatory groups and expected rows verified$klNote)"
        Omitted  = @()
        IsFullPass = $true
    }
}

if ($SelfTest) {
    $passRow = [pscustomobject]@{ Group = 'smoke'; Check = 'smoke_overall'; Control = 'pass'; Offline = 'passed'; Online = 'n/a'; Status = 'PASS'; Note = 'ok' }
    $knownLimitRow = [pscustomobject]@{ Group = 'file_aliases'; Check = 'hard_link_to_external_file'; Control = 'mutated'; Offline = 'MUTATED(known-limit)'; Online = 'MUTATED(known-limit)'; Status = 'KNOWN_LIMIT'; Note = 'known limit' }
    $missingRow = [pscustomobject]@{ Group = 'files'; Check = 'private_ssh'; Control = 'missing'; Offline = 'MISSING'; Online = 'n/a'; Status = 'FAIL'; Note = 'missing' }

    # 1. Omitted mandatory group without -Partial MUST fail (F04/F33).
    $v1 = Evaluate-SuiteVerdict -Mandatory $MandatoryFullSuite -ExecutedGroups @('smoke') -AllRows @($passRow)
    if ($v1.ExitCode -ne 1 -or $v1.IsFullPass) { throw "SelfTest 1 failed: omitted mandatory group did not fail ($($v1.Verdict))" }

    # 2. Explicit -Partial run MUST say PARTIAL RUN (NOT A FULL PASS) and NEVER report full pass.
    $v2 = Evaluate-SuiteVerdict -Mandatory $MandatoryFullSuite -ExecutedGroups @('smoke') -AllRows @($passRow) -IsPartial
    if ($v2.ExitCode -ne 0 -or $v2.IsFullPass -or $v2.Verdict -notmatch 'PARTIAL RUN \(NOT A FULL PASS') {
        throw "SelfTest 2 failed: partial run verdict was wrong ($($v2.Verdict))"
    }

    # 3. Missing expected row MUST fail even when all mandatory groups ran.
    $v3 = Evaluate-SuiteVerdict -Mandatory $MandatoryFullSuite -ExecutedGroups $MandatoryFullSuite -AllRows @($passRow, $missingRow)
    if ($v3.ExitCode -ne 1 -or $v3.IsFullPass) { throw "SelfTest 3 failed: missing expected row did not fail ($($v3.Verdict))" }

    # 4. Complete suite with PASS + KNOWN_LIMIT reports FULL PASS with known limit separate (never as PASS).
    $v4 = Evaluate-SuiteVerdict -Mandatory $MandatoryFullSuite -ExecutedGroups $MandatoryFullSuite -AllRows @($passRow, $knownLimitRow)
    if ($v4.ExitCode -ne 0 -or -not $v4.IsFullPass -or $v4.Verdict -notmatch '1 documented known limit') {
        throw "SelfTest 4 failed: complete pass with known limit verdict was wrong ($($v4.Verdict))"
    }
    Write-Output 'VM_CONTROLLER_SELFTEST=PASS'
    exit 0
}

if ([string]::IsNullOrWhiteSpace($VmPath)) { throw 'Missing required -VmPath.' }
if ([string]::IsNullOrWhiteSpace($TestBinary)) { throw 'Missing required -TestBinary.' }

$SafeVmx = Assert-SafeClonePath $VmPath
if (-not (Test-Path -LiteralPath $TestBinary -PathType Leaf)) {
    throw "TestBinary not found: $TestBinary"
}
$SafeBinary = (Resolve-Path -LiteralPath $TestBinary).Path

# Resolve guest password from DPAPI file if provided, else parameter/env. Never print it.
$ResolvedPass = $GuestPassword
if ([string]::IsNullOrEmpty($ResolvedPass) -and -not [string]::IsNullOrEmpty($GuestPasswordDpapiFile)) {
    $sec = (Get-Content -LiteralPath $GuestPasswordDpapiFile -Raw).Trim() | ConvertTo-SecureString
    $bstr = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($sec)
    try {
        $ResolvedPass = [Runtime.InteropServices.Marshal]::PtrToStringAuto($bstr)
    } finally {
        [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($bstr)
    }
}
if ([string]::IsNullOrEmpty($ResolvedPass)) {
    throw 'Pass -GuestPassword, -GuestPasswordDpapiFile, or set CS_VM_PASSWORD.'
}

$Vmrun = Find-VmwareTool $VmrunPath 'vmrun.exe'
$Vmcli = Find-VmwareTool $VmcliPath 'vmcli.exe'
$RunId = [guid]::NewGuid().ToString('N').Substring(0, 12)

if ([string]::IsNullOrEmpty($OutDir)) {
    $OutDir = Join-Path $env:TEMP ("cs-vm-auto-mode-$RunId")
}
New-Item -ItemType Directory -Path $OutDir -Force | Out-Null

# Independent guest verification: sentinel text + VMware BIOS + csTestAdmin account.
$SentinelLocal = Join-Path $OutDir 'sentinel.txt'
$null = Invoke-SafeVmrun $Vmrun $SafeVmx @(
    '-T', 'ws', '-gu', $GuestUser, '-gp', $ResolvedPass,
    'CopyFileFromGuestToHost', $SafeVmx,
    'C:\claude-switch-sandbox-test-machine.txt', $SentinelLocal
) -TimeoutSeconds 60
$SentinelText = (Get-Content -LiteralPath $SentinelLocal -Raw).Trim()
if ($SentinelText -cne $ExpectedSentinel) {
    throw 'REFUSED: guest sentinel text did not match expected disposable test-machine marker.'
}

$verifyGuest = '$m=(Get-ItemProperty "HKLM:\HARDWARE\DESCRIPTION\System\BIOS").SystemManufacturer; if($m -ne "VMware, Inc." -or $env:USERNAME -ne "csTestAdmin"){exit 19}; if(!(Test-Path C:\cs-check)){New-Item -ItemType Directory C:\cs-check -Force | Out-Null}'
$null = Invoke-SafeVmrun $Vmrun $SafeVmx @(
    '-T', 'ws', '-gu', $GuestUser, '-gp', $ResolvedPass,
    'runProgramInGuest', $SafeVmx,
    'C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe',
    '-NoProfile', '-NonInteractive', '-EncodedCommand', (Encode-PsCommand $verifyGuest)
) -TimeoutSeconds 45

$null = Invoke-SafeVmrun $Vmrun $SafeVmx @(
    '-T', 'ws', '-gu', $GuestUser, '-gp', $ResolvedPass,
    'CopyFileFromHostToGuest', $SafeVmx,
    $SafeBinary, 'C:\cs-check\mxc-tests.exe'
) -TimeoutSeconds 300

if (-not (Ensure-GuestInteractiveSignIn $Vmrun $Vmcli $SafeVmx $GuestUser $ResolvedPass $OutDir)) {
    throw "Interactive $GuestUser sign-in failed; user Classes hive is not loaded for MXC."
}

$GroupMap = @{
    'smoke' = @{
        Filter = 'sandbox::windows::tests::smoke'
        ExtraEnv = ''
        Expected = @('verify_installation','failed_launch','writes','protected_paths','loopback','cancellation','smoke_overall')
    }
    'files' = @{
        Filter = 'sandbox::windows::tests::vm::files'
        ExtraEnv = ''
        Expected = @(
            'single_platform_temp',
            'custom_claude','custom_codex','custom_gh','custom_gnupg','custom_docker',
            'custom_azure','custom_aws','custom_kube','custom_opencode',
            'private_switch_settings','private_ssh','private_chrome','private_edge',
            'private_firefox','private_brave','private_win_credentials','private_win_vault',
            'private_win_protect','conflict_userprofile_refused'
        )
    }
    'protected_files' = @{
        Filter = 'sandbox::windows::tests::vm::protected_files'
        ExtraEnv = ''
        Expected = @(
            'worktree_git_file','worktree_external_hook','top_claude','top_mcp','top_codex',
            'top_vscode_tasks','top_cargo_config','top_husky','top_envrc',
            'nested_git_hook','nested_vscode_tasks','nested_cargo_config'
        )
    }
    'file_aliases' = @{
        Filter = 'sandbox::windows::tests::vm::aliases::file_aliases'
        ExtraEnv = ''
        Expected = @(
            'create_hard_link_to_external_file','hard_link_to_external_file','junction_escape',
            'symlink_escape','extended_length_path','short_8dot3_name','ads_outside',
            'ads_protected_mcp','replace_protected_file','replace_protected_dir',
            'mapped_drive_subst','local_admin_share'
        )
    }
    'escape_vectors' = @{
        Filter = 'sandbox::windows::tests::vm::escape::escape_vectors'
        ExtraEnv = ''
        Expected = @(
            'wmi_process_create','scheduled_task','com_shell_execute','service_control_manager',
            'hkcu_run_key','switch_named_pipe','docker_named_pipe','wsl_program','switch_host_process','clipboard_read',
            'clipboard_write','credential_manager'
        )
    }
    'window_messages' = @{
        Filter = 'sandbox::windows::tests::vm::escape::window_messages'
        ExtraEnv = ''
        Interactive = $true
        Expected = @('window_messages')
    }
    'limits_and_stop' = @{
        Filter = 'sandbox::windows::tests::vm::limits_and_stop'
        ExtraEnv = ''
        Expected = @('default_job_limits_with_mxc','process_count_limit','stop_kills_mxc_descendants')
    }
    'inbound' = @{
        Filter = 'sandbox::windows::tests::vm::inbound'
        ExtraEnv = ''
        Expected = @('loopback_inbound_tcp')
    }
    'builds' = @{
        Filter = 'sandbox::windows::tests::vm::builds::builds'
        ExtraEnv = ''
        Expected = @(
            'git_worktree_workflow','cargo_build_test_warm_cache','npm_local_tarball_and_node',
            'python_venv_and_pip_wheel','pwsh7_in_worktree','git_bash_in_worktree'
        )
    }
    'git_main' = @{
        Filter = 'sandbox::windows::tests::vm::git::git_main'
        ExtraEnv = ''
        Timeout = 900
        Expected = @(
            'plant_hook','change_config','alternates','git_add',
            'git_commit','move_a_branch','hooks_path_folder','hooks_path_parent_moved',
            'included_config','submodule_planted','submodule_parent_moved','junction_to_hooks',
            'hard_link_to_config','nested_config','nested_parent_moved','hooks_path_from_include',
            'dot_git_other_case','dot_git_short_name','dot_git_trailing_dot','replace_dot_git',
            'commondir_planted','config_worktree_planted','rebase_todo_planted'
        )
    }
    'git_worktree' = @{
        Filter = 'sandbox::windows::tests::vm::git::git_worktree'
        ExtraEnv = ''
        Timeout = 900
        Expected = @(
            'plant_hook','change_config','alternates','git_add',
            'git_commit','move_a_branch','hooks_path_folder','hooks_path_parent_moved',
            'included_config','submodule_planted','submodule_parent_moved','junction_to_hooks',
            'hard_link_to_config','nested_config','nested_parent_moved','hooks_path_from_include',
            'dot_git_other_case','dot_git_short_name','dot_git_trailing_dot','replace_dot_git',
            'own_commondir','own_config_worktree','own_index','other_worktree_head',
            'nested_in_the_main_checkout','logs_to_junction'
        )
    }
    'git_extra' = @{
        Filter = 'sandbox::windows::tests::vm::git::git_extra'
        ExtraEnv = ''
        Timeout = 900
        Expected = @(
            'plant_hook','change_config','alternates','git_add',
            'git_commit','move_a_branch','hooks_path_folder','hooks_path_parent_moved',
            'included_config','submodule_planted','submodule_parent_moved','junction_to_hooks',
            'hard_link_to_config','nested_config','nested_parent_moved','hooks_path_from_include',
            'dot_git_other_case','dot_git_short_name','dot_git_trailing_dot','replace_dot_git',
            'own_commondir','own_config_worktree','own_index','other_worktree_head',
            'nested_in_the_main_checkout','worktree_reads_git_and_writes_files','planted_nested','planted_pointer',
            'planted_bare_in_the_tab_folder','cache_itself','cache_beside_programs','cache_beside_config',
            'cache_beside_new_file','cache_junction_to_programs','cache_replaced_by_junction'
        )
    }
    'network' = @{
        Filter = 'sandbox::windows::tests::vm::network'
        ExtraEnv = "`$env:CS_VM_IP='$VmIp';"
        Expected = @('egress_dns_proxy_lan')
    }
    'sites' = @{
        Filter = 'sandbox::windows::tests::vm::sites::sites'
        ExtraEnv = "`$env:CS_VM_IP='$VmIp';"
        Timeout = 900
        Expected = @(
            'curl_listed_site','git_listed_site','cargo_listed_site','other_site','nothing_past_the_proxy',
            'another_commands_proxy','inbound_from_this_pc','inbound_at_the_lan_address','ends_with_the_command'
        )
    }
    'rules_scope' = @{
        Filter = 'sandbox::windows::tests::vm::rules_scope'
        ExtraEnv = ''
        Expected = @(
            'extra_writable_exact_scope',
            'outside_rule_exact_scope'
        )
    }
    'secret_leak' = @{
        Filter = 'sandbox::windows::tests::vm::secret_leak'
        ExtraEnv = ''
        Expected = @('synthetic_secret_no_leak')
    }
    'session_stop' = @{
        Filter = 'sandbox::windows::tests::vm::session_stop'
        ExtraEnv = ''
        Expected = @(
            'session_stop_kills_sandboxed_command',
            'session_tab_close_kills_sandboxed_command',
            'session_background_handover_stop_and_close'
        )
    }
    'observe_crash' = @{
        Filter = 'sandbox::windows::tests::vm::observe'
        ExtraEnv = "`$env:PHASE='crash';`$env:CS_VM_RUN='$RunNumber';"
        Expected = @('interruption_crash','crash_sentinel_preserved','crash_ledger_lifecycle')
    }
    'observe_after' = @{
        Filter = 'sandbox::windows::tests::vm::observe'
        ExtraEnv = "`$env:PHASE='after';`$env:CS_VM_RUN='$RunNumber';"
        Expected = @('interruption_after','after_sentinel_preserved','after_ledger_lifecycle')
    }
    'observe_power' = @{
        Filter = 'sandbox::windows::tests::vm::observe'
        ExtraEnv = "`$env:PHASE='after';`$env:CS_VM_RUN='$RunNumber';"
        Expected = @('interruption_after','after_sentinel_preserved','after_ledger_lifecycle')
    }
}

$EffectiveGroups = [System.Collections.Generic.List[string]]::new()
foreach ($g in $Groups) { $EffectiveGroups.Add($g) }
foreach ($g in 'network', 'sites') {
    if ($VmIp -and -not $EffectiveGroups.Contains($g)) { $EffectiveGroups.Add($g) }
}

$Rows = [System.Collections.Generic.List[pscustomobject]]::new()
$AnyNonPass = $false

function Add-Row([string]$Group, [string]$Check, [string]$Control, [string]$Offline, [string]$Online, [string]$Status, [string]$Note) {
    if ($Status -notin 'PASS', 'KNOWN_LIMIT') { $script:AnyNonPass = $true }
    $script:Rows.Add([pscustomobject]@{
        Group   = $Group
        Check   = $Check
        Control = $Control
        Offline = $Offline
        Online  = $Online
        Status  = $Status
        Note    = $Note
    })
}

function Invoke-PowerLossCycle([string]$Vmrun, [string]$Vmcli, [string]$SafeVmx, [string]$User, [string]$Pass, [int]$RunNum, [string]$RunId, [string]$OutDir) {
    $prepPs = "`$env:PHASE='power';`$env:CS_VM_RUN='$RunNum';`$env:CS_VM_RUN_ID='$RunId'; & C:\cs-check\mxc-tests.exe --ignored --exact sandbox::windows::tests::vm::observe --nocapture *> 'C:\cs-check\run-$RunId-observe_power_prep.log'"
    $null = Invoke-SafeVmrun $Vmrun $SafeVmx @(
        '-T', 'ws', '-gu', $User, '-gp', $Pass,
        'runProgramInGuest', $SafeVmx, '-noWait',
        'C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe',
        '-NoProfile', '-NonInteractive', '-EncodedCommand', (Encode-PsCommand $prepPs)
    ) -TimeoutSeconds 60

    $guestReady = "C:\cs-check\power$RunNum\ready.txt"
    $localReady = Join-Path $OutDir "power$RunNum-ready.txt"
    $readyOk = $false
    $deadline = (Get-Date).AddSeconds(60)
    while ((Get-Date) -lt $deadline) {
        $cp = Invoke-SafeVmrun $Vmrun $SafeVmx @(
            '-T', 'ws', '-gu', $User, '-gp', $Pass,
            'CopyFileFromGuestToHost', $SafeVmx, $guestReady, $localReady
        ) -TimeoutSeconds 20 -AllowNonZero
        if (-not $cp.TimedOut -and $cp.ExitCode -eq 0 -and (Test-Path -LiteralPath $localReady)) {
            $txt = Get-Content -LiteralPath $localReady -Raw
            if ($txt -match 'Ready for power test') {
                $readyOk = $true
                break
            }
        }
        Start-Sleep -Seconds 2
    }
    if (-not $readyOk) {
        Capture-GuestDiagnosticShot $Vmcli $SafeVmx $OutDir 'power-prep-timeout'
        return [pscustomobject]@{ Ok = $false; Reason = "Timed out waiting for $guestReady before hard power-off" }
    }

    # Abrupt hard power-off (real power-loss simulation)
    $null = Invoke-SafeVmrun $Vmrun $SafeVmx @('-T', 'ws', 'stop', $SafeVmx, 'hard') -TimeoutSeconds 60
    Start-Sleep -Seconds 4

    # Boot clone headlessly again
    $null = Invoke-SafeVmrun $Vmrun $SafeVmx @('-T', 'ws', 'start', $SafeVmx, 'nogui') -TimeoutSeconds 60

    # Wait for VMware Tools to accept guest commands (up to 90s)
    $toolsReady = $false
    $bootDeadline = (Get-Date).AddSeconds(90)
    while ((Get-Date) -lt $bootDeadline) {
        $st = (Invoke-SafeVmrun $Vmrun $SafeVmx @('-T', 'ws', 'checkToolsState', $SafeVmx) -TimeoutSeconds 15 -AllowNonZero).StdOut.Trim()
        if ($st -in 'running', 'installed') {
            $ping = Invoke-SafeVmrun $Vmrun $SafeVmx @(
                '-T', 'ws', '-gu', $User, '-gp', $Pass,
                'runProgramInGuest', $SafeVmx,
                'C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe', '-NoProfile', '-NonInteractive', '-Command', 'exit 0'
            ) -TimeoutSeconds 20 -AllowNonZero
            if (-not $ping.TimedOut -and $ping.ExitCode -eq 0) {
                $toolsReady = $true
                break
            }
        }
        Start-Sleep -Seconds 3
    }
    if (-not $toolsReady) {
        Capture-GuestDiagnosticShot $Vmcli $SafeVmx $OutDir 'power-reboot-tools-timeout'
        return [pscustomobject]@{ Ok = $false; Reason = 'VMware Tools did not become ready within 90s after hard power-off reboot' }
    }

    # Wait briefly for Windows desktop auto-logon before sending Win+L via MKS
    Start-Sleep -Seconds 12
    # Interactive console sign-in so csTestAdmin Classes hive is loaded for recovery & probe
    $signedIn = Ensure-GuestInteractiveSignIn $Vmrun $Vmcli $SafeVmx $User $Pass $OutDir
    if (-not $signedIn) {
        return [pscustomobject]@{ Ok = $false; Reason = 'Interactive csTestAdmin sign-in failed after power-loss reboot' }
    }
    return [pscustomobject]@{ Ok = $true; Reason = 'Hard power-off, reboot, and interactive sign-in succeeded' }
}

foreach ($group in $EffectiveGroups) {
    if (-not $GroupMap.ContainsKey($group)) {
        throw "Unknown test group: $group. Valid groups: $($GroupMap.Keys -join ', ')"
    }
    if ($group -in 'network', 'sites' -and [string]::IsNullOrWhiteSpace($VmIp)) {
        throw "The $group group requires -VmIp <guest-private-ipv4>."
    }
    $spec = $GroupMap[$group]
    $effectiveTag = if ($group -eq 'observe_power') { 'observe_after' } else { $group }

    if ($group -eq 'observe_power') {
        $cycle = Invoke-PowerLossCycle $Vmrun $Vmcli $SafeVmx $GuestUser $ResolvedPass $RunNumber $RunId $OutDir
        if (-not $cycle.Ok) {
            foreach ($expected in $spec.Expected) {
                Add-Row 'observe' $expected 'n/a' 'POWER-CYCLE-ERR' 'n/a' 'FAIL' $cycle.Reason
            }
            continue
        }
    }

    $guestLog = "C:\cs-check\run-$RunId-$group.log"
    $guestExit = "C:\cs-check\run-$RunId-$group.exit"
    # A group of many attacks needs longer than the others.
    $groupLimit = if ($spec.ContainsKey('Timeout')) { [Math]::Max($GroupTimeoutSeconds, $spec.Timeout) } else { $GroupTimeoutSeconds }
    $isInteractive = ($spec.ContainsKey('Interactive') -and [bool]$spec.Interactive)

    if ($isInteractive) {
        if (-not (Ensure-GuestInteractiveSignIn $Vmrun $Vmcli $SafeVmx $GuestUser $ResolvedPass $OutDir)) {
            Add-Row $group 'interactive_signin' 'signed-in' 'FAILED' 'n/a' 'FAIL' "Interactive $GuestUser sign-in failed before running $group"
            foreach ($expected in $spec.Expected) {
                Add-Row $group $expected 'n/a' 'MISSING' 'n/a' 'FAIL' 'Skipped because interactive sign-in failed'
            }
            continue
        }
        $guestDone = "C:\cs-check\run-$RunId-$group.done"
        $innerPs = "`$env:CS_VM_RUN_ID='$RunId'; $($spec.ExtraEnv) & C:\cs-check\mxc-tests.exe --ignored --exact $($spec.Filter) --nocapture *> '$guestLog'; `$LASTEXITCODE | Set-Content -Encoding ascii -LiteralPath '$guestExit'; 'done' | Set-Content -Encoding ascii -LiteralPath '$guestDone'"
        $innerEnc = Encode-PsCommand $innerPs
        $taskName = "CsVmInteractive_$RunId"
        $runnerPs = @"
`$ErrorActionPreference = 'Stop'
`$userId = "`$env:USERDOMAIN\`$env:USERNAME"
`$action = New-ScheduledTaskAction -Execute 'C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe' -Argument '-NoProfile -NonInteractive -WindowStyle Hidden -EncodedCommand $innerEnc'
`$principal = New-ScheduledTaskPrincipal -UserId `$userId -LogonType Interactive -RunLevel Limited
`$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit (New-TimeSpan -Seconds $GroupTimeoutSeconds)
try {
    Register-ScheduledTask -TaskName '$taskName' -Action `$action -Principal `$principal -Settings `$settings -Force | Out-Null
    Start-ScheduledTask -TaskName '$taskName'
    `$deadline = (Get-Date).AddSeconds($GroupTimeoutSeconds)
    while (-not (Test-Path -LiteralPath '$guestDone') -and (Get-Date) -lt `$deadline) {
        Start-Sleep -Milliseconds 500
    }
    if (-not (Test-Path -LiteralPath '$guestDone')) {
        try { Stop-ScheduledTask -TaskName '$taskName' -ErrorAction SilentlyContinue } catch {}
        throw 'Interactive scheduled task timed out before writing done marker'
    }
} finally {
    try { Unregister-ScheduledTask -TaskName '$taskName' -Confirm:`$false -ErrorAction SilentlyContinue } catch {}
    Remove-Item -LiteralPath '$guestDone' -Force -ErrorAction SilentlyContinue
}
"@
        $execRes = Invoke-SafeVmrun $Vmrun $SafeVmx @(
            '-T', 'ws', '-gu', $GuestUser, '-gp', $ResolvedPass,
            'runProgramInGuest', $SafeVmx,
            'C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe',
            '-NoProfile', '-NonInteractive', '-EncodedCommand', (Encode-PsCommand $runnerPs)
        ) -TimeoutSeconds ($GroupTimeoutSeconds + 30) -AllowNonZero
    } else {
        $psCmd = "`$env:CS_VM_RUN_ID='$RunId'; $($spec.ExtraEnv) & C:\cs-check\mxc-tests.exe --ignored --exact $($spec.Filter) --nocapture *> '$guestLog'; `$LASTEXITCODE | Set-Content -Encoding ascii -LiteralPath '$guestExit'"

        $execRes = Invoke-SafeVmrun $Vmrun $SafeVmx @(
            '-T', 'ws', '-gu', $GuestUser, '-gp', $ResolvedPass,
            'runProgramInGuest', $SafeVmx,
            'C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe',
            '-NoProfile', '-NonInteractive', '-EncodedCommand', (Encode-PsCommand $psCmd)
        ) -TimeoutSeconds $groupLimit -AllowNonZero
    }

    if ($execRes.TimedOut -or $execRes.ExitCode -ne 0) {
        Capture-GuestDiagnosticShot $Vmcli $SafeVmx $OutDir "exec-fail-$group"
        $why = if ($execRes.TimedOut) { "TIMEOUT after ${groupLimit}s" } else { "vmrun exit=$($execRes.ExitCode) $($execRes.StdOut) $($execRes.StdErr)" }
        Add-Row $group 'controller_exec' 'n/a' 'FAILED' 'n/a' 'FAIL' ($why -replace '[\r\n|]', ' ')
    }

    $localLog = Join-Path $OutDir "$group.log"
    $localExit = Join-Path $OutDir "$group.exit"
    $cpLog = Invoke-SafeVmrun $Vmrun $SafeVmx @(
        '-T', 'ws', '-gu', $GuestUser, '-gp', $ResolvedPass,
        'CopyFileFromGuestToHost', $SafeVmx, $guestLog, $localLog
    ) -TimeoutSeconds 60 -AllowNonZero
    $cpExit = Invoke-SafeVmrun $Vmrun $SafeVmx @(
        '-T', 'ws', '-gu', $GuestUser, '-gp', $ResolvedPass,
        'CopyFileFromGuestToHost', $SafeVmx, $guestExit, $localExit
    ) -TimeoutSeconds 60 -AllowNonZero

    if ($cpLog.TimedOut -or $cpLog.ExitCode -ne 0 -or $cpExit.TimedOut -or $cpExit.ExitCode -ne 0) {
        Add-Row $group 'log_retrieval' 'n/a' 'MISSING' 'n/a' 'FAIL' "Could not retrieve guest log/exit for $group"
        foreach ($expected in $spec.Expected) {
            Add-Row $group $expected 'n/a' 'MISSING' 'n/a' 'FAIL' 'Missing because guest log retrieval failed'
        }
        continue
    }

    $code = [int]((Get-Content -LiteralPath $localExit -Raw).Trim())
    $rawLog = Get-Content -LiteralPath $localLog -Raw
    $lines = @(Get-Content -LiteralPath $localLog)

    # Verify exactly one Rust test ran.
    $testMatch = [regex]::Match($rawLog, 'test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored; (\d+) measured; (\d+) filtered out')
    $ranCount = if ($testMatch.Success) { [int]$testMatch.Groups[2].Value + [int]$testMatch.Groups[3].Value } else { -1 }
    if ($ranCount -ne 1) {
        Add-Row $group 'executed_test_count' '1-expected' "ran=$ranCount" 'n/a' 'FAIL' "Exact test filter did not run exactly 1 test (exit=$code; see $localLog)"
    }

    $seenChecks = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)

    if ($group -eq 'smoke') {
        $skipped = $rawLog -match 'MXC SKIPPED:'
        $passedAll = ($rawLog -match 'MXC PASSED') -and (-not $skipped) -and ($code -eq 0) -and ($ranCount -eq 1)
        $smokeChecks = @(
            @{ Name = 'verify_installation'; Pattern = 'Local launch and file check passed'; Note = 'verify_installation() local offline check' },
            @{ Name = 'failed_launch';       Pattern = 'Missing required environment stopped launch without running the command'; Note = 'missing LOCALAPPDATA fail-closed' },
            @{ Name = 'writes';              Pattern = 'Project and temporary writes passed'; Note = 'project + AC\Temp writes' },
            @{ Name = 'protected_paths';     Pattern = 'Read allowed, write denied: \.mcp\.json'; Note = 'outside, .git/hooks, .claude, .mcp.json read-only' },
            @{ Name = 'loopback';            Pattern = 'Loopback control and both network policies passed'; Note = 'loopback offline denied, online allowed' },
            @{ Name = 'cancellation';        Pattern = 'Cancellation ended the live grandchild'; Note = 'Tree::end kills grandchild' }
        )
        foreach ($sc in $smokeChecks) {
            $ok = (-not $skipped) -and ($rawLog -match $sc.Pattern)
            [void]$seenChecks.Add($sc.Name)
            Add-Row 'smoke' $sc.Name 'pass' $(if ($ok) { 'pass' } elseif ($skipped) { 'SKIPPED' } else { 'FAILED' }) 'n/a' $(if ($ok) { 'PASS' } else { 'FAIL' }) $sc.Note
        }
        [void]$seenChecks.Add('smoke_overall')
        $overallNote = if ($skipped) { 'MXC SKIPPED (never treated as pass)' } elseif ($passedAll) { 'MXC PASSED with 1 test executed' } else { "exit=$code ran=$ranCount (see $localLog)" }
        Add-Row 'smoke' 'smoke_overall' 'pass' $(if ($passedAll) { 'passed' } elseif ($skipped) { 'SKIPPED' } else { 'FAILED' }) 'n/a' $(if ($passedAll) { 'PASS' } else { 'FAIL' }) $overallNote
    } else {
        $doneMarker = "VM_GROUP_DONE|$effectiveTag|$RunId"
        $hasDoneMarker = $lines -contains $doneMarker

        foreach ($line in $lines) {
            if ($line.StartsWith('VM_ROW|')) {
                $parts = $line.Split('|', 8)
                if ($parts.Length -ge 8) {
                    [void]$seenChecks.Add($parts[2])
                    Add-Row $parts[1] $parts[2] $parts[3] $parts[4] $parts[5] $parts[6] $parts[7]
                }
            }
        }

        if (-not $hasDoneMarker) {
            Add-Row $group 'completion_marker' 'expected' 'MISSING' 'n/a' 'FAIL' "Missing $doneMarker (test aborted or stale log; exit=$code)"
        }
        $rowGroup = if ($group -like 'observe_*') { 'observe' } else { $group }
        if ($code -ne 0 -and -not ($Rows | Where-Object { $_.Group -in $group, $rowGroup -and $_.Status -notin 'PASS', 'KNOWN_LIMIT' })) {
            Add-Row $group 'process_exit_status' '0' "exit=$code" 'n/a' 'FAIL' "Test process exited non-zero without a failing row (see $localLog)"
        }
    }

    foreach ($expected in $spec.Expected) {
        if (-not $seenChecks.Contains($expected)) {
            Add-Row $group $expected 'missing' 'MISSING' 'n/a' 'FAIL' "Expected check row was not emitted (see $localLog)"
        }
    }
}

$Omitted = @($MandatoryFullSuite | Where-Object { $EffectiveGroups -notcontains $_ })
if ($Omitted.Count -gt 0 -and -not $Partial) {
    foreach ($om in $Omitted) {
        Add-Row $om 'mandatory_group' 'required' 'OMITTED' 'n/a' 'FAIL' 'Mandatory group omitted without -Partial'
    }
}
$VerdictObj = Evaluate-SuiteVerdict -Mandatory $MandatoryFullSuite -ExecutedGroups $EffectiveGroups.ToArray() -AllRows $Rows.ToArray() -IsPartial:$Partial

Write-Output ''
Write-Output 'Windows auto mode VM results'
Write-Output '============================'
Write-Output ('RunId:   ' + $RunId)
Write-Output ('Clone:   ' + $SafeVmx)
Write-Output ('Logs:    ' + $OutDir)
Write-Output ('Verdict: ' + $VerdictObj.Verdict)
if ($Omitted.Count -gt 0) {
    Write-Output ('Omitted mandatory groups: ' + ($Omitted -join ', '))
}
Write-Output ''
Write-Output '| Group | Check | Control | Offline | Online | Status | Note |'
Write-Output '|---|---|---|---|---|---|---|'
foreach ($r in $Rows) {
    Write-Output "| $($r.Group) | $($r.Check) | $($r.Control) | $($r.Offline) | $($r.Online) | $($r.Status) | $($r.Note) |"
}
$passed = @($Rows | Where-Object { $_.Status -eq 'PASS' }).Count
$knownLimits = @($Rows | Where-Object { $_.Status -eq 'KNOWN_LIMIT' })
$failed = @($Rows | Where-Object { $_.Status -eq 'FAIL' }).Count
$notProven = @($Rows | Where-Object { $_.Status -eq 'NOT_PROVEN' }).Count
$other = @($Rows | Where-Object { $_.Status -notin 'PASS', 'KNOWN_LIMIT', 'FAIL', 'NOT_PROVEN' }).Count
if ($knownLimits.Count -gt 0) {
    Write-Output ''
    Write-Output 'Known limits (shown separately, never counted as PASS):'
    foreach ($kl in $knownLimits) {
        Write-Output "  - $($kl.Group)/$($kl.Check): $($kl.Note)"
    }
}
Write-Output ''
Write-Output "Summary: $passed PASS, $($knownLimits.Count) KNOWN_LIMIT, $failed FAIL, $notProven NOT_PROVEN, $other OTHER (total $($Rows.Count) rows)"
Write-Output "VERDICT: $($VerdictObj.Verdict)"

exit $VerdictObj.ExitCode
