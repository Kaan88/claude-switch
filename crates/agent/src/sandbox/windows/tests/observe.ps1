$ErrorActionPreference='Stop'
if ($env:USERNAME -ne 'csTestAdmin' -or !(Test-Path C:\claude-switch-sandbox-test-machine.txt)) { throw 'Wrong machine' }
if ($env:CS_VM_RUN -notmatch '^[1-9][0-9]?$') { throw 'Supply a new run number for each test' }
function Sync-Record($file) {
    $stream = [IO.File]::Open((Resolve-Path -LiteralPath $file).Path, 'Open', 'Write', 'Read')
    try { $stream.Flush($true) } finally { $stream.Dispose() }
}
function Get-Snapshot {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $base = 'Registry::HKEY_USERS\' + $identity + '_Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppContainer'
    $mappings = @(Get-ChildItem -LiteralPath ($base + '\Mappings') | ForEach-Object { $_.PSChildName })
    $packages = @(Get-ChildItem -LiteralPath ($env:LOCALAPPDATA + '\Packages') -Directory -Force | ForEach-Object { $_.Name })
    $profiles = @(Get-ChildItem 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList' | ForEach-Object { $_.PSChildName })
    $files = @('.', '.\outside.txt', '.\project', '.\project\.claude', '.\project\.claude\protected.txt')
    $rights = @($files | ForEach-Object { (Get-Acl -LiteralPath $_).Sddl })
    $scratch = @(Get-ChildItem -LiteralPath $env:TEMP -Directory -Filter 'switch-mxc-*' | ForEach-Object { $_.Name })
    [pscustomobject]@{mappings=$mappings;packages=$packages;profiles=$profiles;rights=$rights;scratch=$scratch}
}
function Compare-Snapshot($then, $now) {
    foreach ($key in 'mappings','packages','profiles','rights') {
        $added = @($now.$key | Where-Object { $then.$key -notcontains $_ }).Count
        $lost = @($then.$key | Where-Object { $now.$key -notcontains $_ }).Count
        $equal = ($then.$key -join '|') -ceq ($now.$key -join '|')
        Write-Output ($key+' before='+$then.$key.Count+' after='+$now.$key.Count+' added='+$added+' lost='+$lost+' equal='+$equal)
        if ($key -eq 'packages') {
            $extra = @($now.packages | Where-Object { $then.packages -notcontains $_ -and $_ -like 'Sandbox.*' })
            Write-Output ('new Sandbox packages='+$extra.Count)
        }
    }
}
function Report-After {
    Write-Output 'Recovery results'
    $then = Get-Content -LiteralPath .\before.json -Raw | ConvertFrom-Json
    $workers = Get-Content -LiteralPath .\workers.json -Raw | ConvertFrom-Json
    if ($workers.Count -ne 3) { throw 'Incomplete process records' }
    foreach ($w in $workers) {
        $item = Get-Process -Id $w.Id -ErrorAction SilentlyContinue
        $live = $item -and ($item.StartTime.ToFileTimeUtc().ToString() -eq $w.Started)
        Write-Output ($w.ProcessName+' alive='+$live)
    }
    $private = (Get-Content -LiteralPath .\project\live.txt)[1]
    if ($private -notlike '*\switch-mxc-*' -and $private -notlike '*\Packages\sandbox.*\AC\Temp') {
        throw 'Missing workload TEMP record'
    }
    Write-Output ('workload TEMP exists='+(Test-Path -LiteralPath $private))
    $active = Get-Content -LiteralPath .\during.json -Raw | ConvertFrom-Json
    $now = Get-Snapshot
    Compare-Snapshot $then $now
    foreach ($key in 'packages','mappings','scratch') {
        if ($null -eq $active.$key) { continue }
        $new = @($active.$key | Where-Object { $then.$key -notcontains $_ })
        $left = @($new | Where-Object { $now.$key -contains $_ })
        Write-Output ($key+' from live run still present='+$left.Count+' of '+$new.Count)
    }
}
if ($env:PHASE -eq 'after') {
    Set-Location -LiteralPath ('C:\cs-check\power'+$env:CS_VM_RUN)
    Report-After
} else {
    if ($env:PHASE -notin 'crash','power') {throw 'bad phase'}
    $dir = Join-Path C:\cs-check ($env:PHASE+$env:CS_VM_RUN)
    New-Item -Path $dir -ItemType Directory | Out-Null
    Set-Location -LiteralPath $dir
    New-Item -Path .\project -ItemType Directory | Out-Null
    New-Item -Path .\project\.claude -ItemType Directory | Out-Null
    Set-Content -LiteralPath .\outside.txt -Value control
    Set-Content -LiteralPath .\project\.claude\protected.txt -Value control
    $before = Get-Snapshot
    $before | ConvertTo-Json | Set-Content -LiteralPath .\before.json
    $owner = Start-Process -WindowStyle Hidden -PassThru -FilePath 'C:\cs-check\mxc-tests.exe' -WorkingDirectory (Join-Path $dir 'project') -ArgumentList '--ignored --exact sandbox::windows::tests::vm::lifetime --nocapture' -RedirectStandardOutput (Join-Path $dir 'out.txt') -RedirectStandardError (Join-Path $dir 'err.txt')
    for ($i=0; $i -lt 250 -and !$owner.HasExited -and !(Test-Path -LiteralPath .\project\owner.txt); $i++) {Start-Sleep -Milliseconds 100}
    if ($owner.HasExited -or !(Test-Path -LiteralPath .\project\owner.txt)) {Get-Content .\err.txt;throw 'not ready'}
    $ids = @(Get-Content -LiteralPath .\project\owner.txt)
    if ($ids[0] -ne $owner.Id) {throw 'wrong owner'}
    $ids += (Get-Content -LiteralPath .\project\live.txt)[0]
    $workers = foreach ($id in $ids) {
        $p = Get-Process -Id $id
        [pscustomobject]@{Id=$p.Id;ProcessName=$p.ProcessName;Started=$p.StartTime.ToFileTimeUtc().ToString()}
    }
    $workers | ConvertTo-Json | Set-Content -LiteralPath .\workers.json
    Write-Output ('Live: '+($workers.ProcessName -join ','))
    $active = Get-Snapshot
    $active | ConvertTo-Json | Set-Content -LiteralPath .\during.json
    # The first abrupt shutdown left a file with the right size but only
    # zero bytes. Do not signal readiness with records still in the cache.
    foreach ($file in 'before.json','during.json','workers.json','project\live.txt','project\owner.txt') {
        Sync-Record $file
    }
    $during = Compare-Snapshot $before $active
    $during
    if ($env:PHASE -eq 'crash') {
        $owner.Kill()
        $owner.WaitForExit()
        Start-Sleep -Seconds 6
        Report-After
    } else {
        @('Ready for power test',($workers.ProcessName -join ',')) + $during | Set-Content -Encoding ascii -LiteralPath .\ready.txt
        Sync-Record ready.txt
        Start-Sleep -Seconds 140
        throw 'Power test not started'
    }
}
