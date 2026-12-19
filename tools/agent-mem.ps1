# Samples the memory of agent processes and everything under them (PowerShell 7), for the native
# agent's memory comparison (docs/NATIVE-AGENT-PLAN.md, section 7, N9). Every -Every seconds, for
# each root process, it adds up private bytes (commit) and working set over the root and all its
# descendants, writes one CSV row per root, and at the end prints peak and median per root.
#
#   ./tools/agent-mem.ps1 -Name claude-switch -Label native-1 -Seconds 600 -Out native-1.csv
#   ./tools/agent-mem.ps1 -Name opencode -Label opencode-1 -Seconds 600 -Out opencode-1.csv
#   ./tools/agent-mem.ps1 -Id 1234,5678 -Label pair -Seconds 60
#
# Press Ctrl+C to stop early: the rows so far are already in the CSV. Nothing is sent anywhere.
[CmdletBinding()]
param(
    # Process names (without .exe) whose processes are roots; every match is a root of its own.
    [string[]] $Name = @(),
    # Process ids that are roots.
    [int[]] $Id = @(),
    [string] $Label = 'run',
    [ValidateRange(1, 86400)] [int] $Seconds = 300,
    [ValidateRange(1, 60)] [int] $Every = 2,
    [string] $Out = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (-not $Name -and -not $Id) { throw 'Give -Name or -Id.' }
if (-not $Out) { $Out = Join-Path (Get-Location) "agent-mem-$Label.csv" }

function Get-Tree([System.Diagnostics.Process[]] $all, [int] $root) {
    # Children by parent id, walked breadth first; a process id seen once is not walked again.
    $children = @{}
    foreach ($p in $all) {
        $parent = $null
        try { $parent = $p.Parent } catch { }
        if ($parent) {
            if (-not $children.ContainsKey($parent.Id)) { $children[$parent.Id] = [System.Collections.Generic.List[object]]::new() }
            $children[$parent.Id].Add($p)
        }
    }
    $seen = [System.Collections.Generic.HashSet[int]]::new()
    $queue = [System.Collections.Generic.Queue[int]]::new()
    $queue.Enqueue($root)
    $out = [System.Collections.Generic.List[object]]::new()
    while ($queue.Count -gt 0) {
        $id = $queue.Dequeue()
        if (-not $seen.Add($id)) { continue }
        $p = $all | Where-Object Id -EQ $id | Select-Object -First 1
        if ($p) { $out.Add($p) }
        if ($children.ContainsKey($id)) { foreach ($c in $children[$id]) { $queue.Enqueue($c.Id) } }
    }
    $out
}

$rows = [System.Collections.Generic.List[object]]::new()
'time,label,root,rootName,processes,privateMB,workingSetMB' | Set-Content -Path $Out -Encoding utf8
$end = (Get-Date).AddSeconds($Seconds)
while ((Get-Date) -lt $end) {
    $all = @(Get-Process)
    $roots = @($all | Where-Object { $Id -contains $_.Id -or $Name -contains $_.ProcessName })
    $now = (Get-Date).ToString('s')
    foreach ($r in $roots) {
        $tree = @(Get-Tree $all $r.Id)
        $private = ($tree | Measure-Object -Property PrivateMemorySize64 -Sum).Sum
        $ws = ($tree | Measure-Object -Property WorkingSet64 -Sum).Sum
        $row = [pscustomobject]@{
            time = $now; label = $Label; root = $r.Id; rootName = $r.ProcessName; processes = $tree.Count
            privateMB = [math]::Round($private / 1MB, 1); workingSetMB = [math]::Round($ws / 1MB, 1)
        }
        $rows.Add($row)
        "$($row.time),$($row.label),$($row.root),$($row.rootName),$($row.processes),$($row.privateMB),$($row.workingSetMB)" |
            Add-Content -Path $Out -Encoding utf8
    }
    Start-Sleep -Seconds $Every
}

function Median([double[]] $v) {
    if ($v.Count -eq 0) { return 0 }
    $s = $v | Sort-Object
    $m = [int][math]::Floor($s.Count / 2)
    if ($s.Count % 2) { $s[$m] } else { ($s[$m - 1] + $s[$m]) / 2 }
}

"Wrote $($rows.Count) rows to $Out"
$rows | Group-Object root | ForEach-Object {
    $p = [double[]]($_.Group.privateMB)
    $w = [double[]]($_.Group.workingSetMB)
    [pscustomobject]@{
        root = $_.Name
        name = $_.Group[0].rootName
        samples = $_.Count
        privatePeakMB = ($p | Measure-Object -Maximum).Maximum
        privateMedianMB = Median $p
        workingSetPeakMB = ($w | Measure-Object -Maximum).Maximum
        workingSetMedianMB = Median $w
    }
} | Format-Table -AutoSize
