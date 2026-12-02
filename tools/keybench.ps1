<#
.SYNOPSIS
  Types into a Claude Switch window by posting key messages to it, for measuring typing latency.

.DESCRIPTION
  Start Switch with CLAUDE_SWITCH_KEYTRACE set to a file (see bins/claude-switch/src/keytrace.rs),
  give the composer or the terminal the keyboard by hand, then run this with that process's id.
  The keys are posted straight to that window (not sent through the system's input), so nothing
  is typed anywhere else and the window need not be in front. Each character is a WM_KEYDOWN,
  WM_CHAR and WM_KEYUP; after each burst as many Backspaces clear what was typed.

  With -Burn N, N threads burn the CPU at normal priority while typing (the "under load" case).

.EXAMPLE
  $env:CLAUDE_SWITCH_KEYTRACE = "D:\keys.tsv"; $p = Start-Process claude-switch.exe -ArgumentList --demo -PassThru
  ./tools/keybench.ps1 -ProcessId $p.Id -Count 200 -IntervalMs 50 -Burn 28
#>
param(
    [Parameter(Mandatory)] [int] $ProcessId,
    [int] $Count = 200,
    [int] $IntervalMs = 50,
    [int] $Burst = 40,
    [int] $Burn = 0,
    # Resize the window first (logical size is up to the window's scale), e.g. 1920x1080.
    [string] $Size = '',
    # The CLAUDE_SWITCH_KEYTRACE file: the keys of this run are summed up from it at the end.
    [string] $Trace = ''
)

Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class KeyBench {
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] static extern int GetWindowTextLength(IntPtr h);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern uint MapVirtualKey(uint code, uint type);
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int w, int ht, uint f);
    delegate bool EnumProc(IntPtr h, IntPtr l);
    public static IntPtr Find(uint pid) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((h, l) => {
            uint p; GetWindowThreadProcessId(h, out p);
            if (p == pid && IsWindowVisible(h) && GetWindowTextLength(h) > 0) { found = h; return false; }
            return true;
        }, IntPtr.Zero);
        return found;
    }
    public static void Key(IntPtr h, uint vk, char ch) {
        uint scan = MapVirtualKey(vk, 0);
        IntPtr down = (IntPtr)(1 | (scan << 16));
        IntPtr up = (IntPtr)(unchecked((int)(1 | (scan << 16) | (1u << 30) | (1u << 31))));
        PostMessage(h, 0x0100, (IntPtr)vk, down);
        if (ch != '\0') PostMessage(h, 0x0102, (IntPtr)ch, down);
        PostMessage(h, 0x0101, (IntPtr)vk, up);
    }
}
"@

$hwnd = [KeyBench]::Find([uint32]$ProcessId)
if ($hwnd -eq [IntPtr]::Zero) { throw "No visible window of process $ProcessId." }
if ($Size) {
    $w, $h = $Size -split 'x' | ForEach-Object { [int]$_ }
    # SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE
    [void][KeyBench]::SetWindowPos($hwnd, [IntPtr]::Zero, 0, 0, $w, $h, 0x0002 -bor 0x0004 -bor 0x0010)
    Start-Sleep -Seconds 1
}

$skip = if ($Trace -and (Test-Path $Trace)) { (Get-Content $Trace).Count } else { 0 }
$burners = @()
if ($Burn -gt 0) {
    $burners = 1..$Burn | ForEach-Object {
        Start-Job -ScriptBlock { $end = (Get-Date).AddMinutes(10); $x = 0; while ((Get-Date) -lt $end) { $x++ } }
    }
    Start-Sleep -Seconds 3
}
try {
    $letters = 'abcdefghijklmnopqrstuvwxyz'
    $typed = 0
    while ($typed -lt $Count) {
        $n = [Math]::Min($Burst, $Count - $typed)
        for ($i = 0; $i -lt $n; $i++) {
            $c = $letters[($typed + $i) % 26]
            [KeyBench]::Key($hwnd, [uint32][char]::ToUpper($c), $c)
            Start-Sleep -Milliseconds $IntervalMs
        }
        for ($i = 0; $i -lt $n; $i++) {
            [KeyBench]::Key($hwnd, 0x08, [char]8)
            Start-Sleep -Milliseconds $IntervalMs
        }
        $typed += $n
    }
} finally {
    $burners | Stop-Job -PassThru | Remove-Job
}

if ($Trace) {
    Start-Sleep -Milliseconds 500
    $lines = Get-Content $Trace | Select-Object -Skip $skip
    $keys = $lines | Where-Object { $_ -like 'key*' } | ForEach-Object {
        $f = $_ -split "`t"; [pscustomobject]@{ Latency = [double]$f[2]; Queued = [double]$f[3]; Handler = [double]$f[4]; Draw = [double]$f[5] }
    }
    # A terminal's keys: from the key to the frame that drew its echo.
    $echo = @($lines | Where-Object { $_ -like 'echo*' } | ForEach-Object { [double](($_ -split "`t")[2]) })
    $at = { param($xs, $q) $s = @($xs | Sort-Object); if ($s.Count) { $s[[int][Math]::Floor(($s.Count - 1) * $q)] } else { 0 } }
    foreach ($col in 'Latency', 'Queued', 'Handler', 'Draw') {
        $xs = $keys | ForEach-Object { $_.$col }
        '{0,-8} keys {1,4}  median {2,7:N2}  p90 {3,7:N2}  p99 {4,7:N2}  max {5,7:N2} ms' -f $col, @($xs).Count, (& $at $xs 0.5), (& $at $xs 0.9), (& $at $xs 0.99), (& $at $xs 1.0)
    }
    if ($echo.Count) {
        '{0,-8} keys {1,4}  median {2,7:N2}  p90 {3,7:N2}  p99 {4,7:N2}  max {5,7:N2} ms' -f 'Echo', $echo.Count, (& $at $echo 0.5), (& $at $echo 0.9), (& $at $echo 0.99), (& $at $echo 1.0)
    }
}
