$ErrorActionPreference='Stop'
if ($env:USERNAME -ne 'csTestAdmin' -or !(Test-Path C:\claude-switch-sandbox-test-machine.txt)) { throw 'Wrong machine' }
if ($env:CS_VM_RUN -notmatch '^[1-9][0-9]?$') { throw 'Supply a new run number for each test' }
function Sync-Record($file) {
    $stream = [IO.File]::Open((Resolve-Path -LiteralPath $file).Path, 'Open', 'Write', 'Read')
    try { $stream.Flush($true) } finally { $stream.Dispose() }
}
function To-List($val) {
    $list = [System.Collections.Generic.List[string]]::new()
    if ($null -ne $val) {
        foreach ($x in @($val)) {
            if ($null -ne $x -and "$x" -ne '') { $list.Add("$x") }
        }
    }
    return ,$list
}
function Get-Snapshot {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $base = 'Registry::HKEY_USERS\' + $identity + '_Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppContainer'
    $mappings = @(Get-ChildItem -LiteralPath ($base + '\Mappings') -ErrorAction SilentlyContinue | ForEach-Object { $_.PSChildName })
    $packages = @(Get-ChildItem -LiteralPath ($env:LOCALAPPDATA + '\Packages') -Directory -Force -ErrorAction SilentlyContinue | ForEach-Object { $_.Name })
    $profiles = @(Get-ChildItem 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList' | ForEach-Object { $_.PSChildName })
    $files = @('.', '.\outside.txt', '.\project', '.\project\.claude', '.\project\.claude\protected.txt')
    $rights = @($files | ForEach-Object { (Get-Acl -LiteralPath $_).Sddl })
    $scratch = @(Get-ChildItem -LiteralPath $env:TEMP -Directory -Filter 'switch-mxc-*' -ErrorAction SilentlyContinue | ForEach-Object { $_.Name })
    $ledgerDir = Join-Path $env:LOCALAPPDATA 'claude-switch\mxc-active'
    $ledger = @(Get-ChildItem -LiteralPath $ledgerDir -File -Filter '*.json' -ErrorAction SilentlyContinue | ForEach-Object { $_.Name })
    [pscustomobject]@{
        mappings = $mappings
        packages = $packages
        profiles = $profiles
        rights   = $rights
        scratch  = $scratch
        ledger   = $ledger
    }
}
function Compare-Snapshot($then, $now) {
    foreach ($key in 'mappings','packages','profiles','rights','ledger') {
        $a = To-List $then.$key
        $b = To-List $now.$key
        $added = @($b | Where-Object { $a -notcontains $_ }).Count
        $lost = @($a | Where-Object { $b -notcontains $_ }).Count
        $equal = ($a -join '|') -ceq ($b -join '|')
        Write-Output ($key+' before='+$a.Count+' after='+$b.Count+' added='+$added+' lost='+$lost+' equal='+$equal)
        if ($key -eq 'packages') {
            $extra = @($b | Where-Object { $a -notcontains $_ -and $_ -like 'Sandbox.*' })
            Write-Output ('new Sandbox packages='+$extra.Count)
        }
    }
}
function Report-After {
    Write-Output 'Recovery results'
    $then = Get-Content -LiteralPath .\before.json -Raw | ConvertFrom-Json
    $workers = @(Get-Content -LiteralPath .\workers.json -Raw | ConvertFrom-Json)
    if ($workers.Count -ne 3) { throw 'Incomplete process records' }
    foreach ($w in $workers) {
        $item = Get-Process -Id $w.Id -ErrorAction SilentlyContinue
        $live = [bool]($item -and ($item.StartTime.ToFileTimeUtc().ToString() -eq $w.Started))
        Write-Output ($w.ProcessName+' alive='+$live)
    }
    $private = (Get-Content -LiteralPath .\project\live.txt)[1]
    if ($private -notlike '*\Packages\sandbox.*\AC\Temp') {
        throw 'Missing container package AC\Temp record'
    }
    Write-Output ('workload TEMP exists='+(Test-Path -LiteralPath $private))
    $active = Get-Content -LiteralPath .\during.json -Raw | ConvertFrom-Json
    $now = Get-Snapshot
    Compare-Snapshot $then $now
    foreach ($key in 'packages','mappings','scratch','ledger') {
        $t = To-List $then.$key
        $a = To-List $active.$key
        $n = To-List $now.$key
        $new = @($a | Where-Object { $t -notcontains $_ })
        $left = @($new | Where-Object { $n -contains $_ })
        Write-Output ($key+' from live run still present='+$left.Count+' of '+$new.Count)
    }
}

if ($env:PHASE -eq 'after') {
    Set-Location -LiteralPath ('C:\cs-check\power'+$env:CS_VM_RUN)
    Report-After
} elseif ($env:PHASE -eq 'crash_after') {
    Set-Location -LiteralPath ('C:\cs-check\crash'+$env:CS_VM_RUN)
    Report-After
} else {
    if ($env:PHASE -notin 'crash_start','power') { throw ('bad phase: ' + $env:PHASE) }
    $prefix = if ($env:PHASE -eq 'crash_start') { 'crash' } else { 'power' }
    $dir = Join-Path C:\cs-check ($prefix+$env:CS_VM_RUN)
    if (Test-Path -LiteralPath $dir) { throw ('Run directory already exists (must be fresh): ' + $dir) }
    New-Item -Path $dir -ItemType Directory | Out-Null
    Set-Location -LiteralPath $dir
    New-Item -Path .\project -ItemType Directory | Out-Null
    New-Item -Path .\project\.claude -ItemType Directory | Out-Null
    Set-Content -LiteralPath .\outside.txt -Value control
    Set-Content -LiteralPath .\project\.claude\protected.txt -Value control
    $before = Get-Snapshot
    $before | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath .\before.json
    $owner = Start-Process -WindowStyle Hidden -PassThru -FilePath 'C:\cs-check\mxc-tests.exe' -WorkingDirectory (Join-Path $dir 'project') -ArgumentList '--ignored --exact sandbox::windows::tests::vm::lifetime --nocapture' -RedirectStandardOutput (Join-Path $dir 'out.txt') -RedirectStandardError (Join-Path $dir 'err.txt')
    for ($i=0; $i -lt 250 -and !$owner.HasExited -and !(Test-Path -LiteralPath .\project\owner.txt); $i++) { Start-Sleep -Milliseconds 100 }
    if ($owner.HasExited -or !(Test-Path -LiteralPath .\project\owner.txt)) {
        if (Test-Path .\err.txt) { Get-Content .\err.txt }
        if (Test-Path .\out.txt) { Get-Content .\out.txt }
        throw 'not ready'
    }
    $ids = @(Get-Content -LiteralPath .\project\owner.txt)
    if ($ids[0] -ne $owner.Id) { throw 'wrong owner' }
    $ids += (Get-Content -LiteralPath .\project\live.txt)[0]
    $workers = @(foreach ($id in $ids) {
        $p = Get-Process -Id $id
        [pscustomobject]@{Id=$p.Id;ProcessName=$p.ProcessName;Started=$p.StartTime.ToFileTimeUtc().ToString()}
    })
    $workers | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath .\workers.json
    Write-Output ('Live: '+($workers.ProcessName -join ','))
    $active = Get-Snapshot
    $active | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath .\during.json
    $beforeLedger = To-List $before.ledger
    $activeLedger = To-List $active.ledger
    $newLedger = @($activeLedger | Where-Object { $beforeLedger -notcontains $_ })
    Write-Output ('live_ledger_added='+$newLedger.Count)
    foreach ($file in 'before.json','during.json','workers.json','project\live.txt','project\owner.txt') {
        Sync-Record $file
    }
    $during = Compare-Snapshot $before $active
    $during
    if ($env:PHASE -eq 'crash_start') {
        $owner.Kill()
        $owner.WaitForExit()
        Start-Sleep -Seconds 3
        Write-Output 'crash_killed=True'
    } else {
        @('Ready for power test',('live_ledger_added='+$newLedger.Count),($workers.ProcessName -join ',')) + $during | Set-Content -Encoding ascii -LiteralPath .\ready.txt
        Sync-Record ready.txt
        Start-Sleep -Seconds 140
        throw 'Power test not started'
    }
}
