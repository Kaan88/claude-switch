# Check the release manifest writer without an installer or network.
$ErrorActionPreference = 'Stop'
$fixture = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'fixtures/claude-switch-update.txt')
$scratch = Join-Path ([IO.Path]::GetTempPath()) ('cs-update-manifest-' + [guid]::NewGuid())
$null = [IO.Directory]::CreateDirectory($scratch)
$exe = Join-Path $scratch 'claude-switch.exe'
$out = Join-Path $scratch 'claude-switch-update.txt'
$writer = Join-Path $PSScriptRoot 'write-switch-update.ps1'

try {
    [IO.File]::WriteAllText($exe, 'abc')
    foreach ($version in '0.2.0', '0.2.0-rc.1') {
        & $writer -Version $version -Exe $exe -Out $out
        $expected = (($fixture -join "`n") + "`n").Replace('0.2.0', $version)
        $actual = [Text.Encoding]::UTF8.GetString([IO.File]::ReadAllBytes($out))
        if ($actual -cne $expected) {
            throw "Unexpected manifest for $version."
        }
    }

    foreach ($version in '1.2', '01.2.3', '1.2.3-rc.01', '1.2.3+meta') {
        $refused = $false
        try {
            & $writer -Version $version -Exe $exe -Out $out
        } catch {
            $refused = $_.Exception.Message -like 'Invalid update version*'
        }
        if (-not $refused) { throw "Expected the writer to refuse '$version'." }
    }
    [IO.File]::WriteAllBytes($exe, [byte[]]::new(0))
    $refused = $false
    try {
        & $writer -Version '1.2.3' -Exe $exe -Out $out
    } catch {
        $refused = $_.Exception.Message -like '*nonempty file*'
    }
    if (-not $refused) { throw 'Expected the writer to refuse an empty app.' }
    Write-Host '7 update manifest writer cases passed.'
} finally {
    Remove-Item -LiteralPath $exe, $out -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $scratch
}
