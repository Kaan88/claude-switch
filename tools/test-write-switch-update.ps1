# Check the release manifest writer without an installer or network.
$ErrorActionPreference = 'Stop'
$fixture = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'fixtures/claude-switch-update.txt')
$scratch = Join-Path ([IO.Path]::GetTempPath()) ('cs-update-manifest-' + [guid]::NewGuid())
$null = [IO.Directory]::CreateDirectory($scratch)
$exe = Join-Path $scratch 'claude-switch.exe'
$out = Join-Path $scratch 'claude-switch-update.txt'
$image = Join-Path $scratch 'claude-switch-x86_64.AppImage'
$mac = Join-Path $scratch 'claude-switch-macos-aarch64.zip'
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

    # With the AppImage, its entry follows the Windows one.
    [IO.File]::WriteAllText($image, 'abc')
    & $writer -Version '0.2.0' -Exe $exe -Out $out -AppImage $image
    $linux = @(
        'linux-x86_64.asset: claude-switch-x86_64.AppImage'
        'linux-x86_64.url: https://github.com/Kaan88/claude-switch/releases/download/v0.2.0/claude-switch-x86_64.AppImage'
        'linux-x86_64.sha256: ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad'
        'linux-x86_64.size: 3'
    )
    $expected = (($fixture + $linux) -join "`n") + "`n"
    $actual = [Text.Encoding]::UTF8.GetString([IO.File]::ReadAllBytes($out))
    if ($actual -cne $expected) { throw 'Unexpected manifest with the AppImage.' }

    # With a macOS zip, its entry follows the Linux one.
    [IO.File]::WriteAllText($mac, 'abc')
    & $writer -Version '0.2.0' -Exe $exe -Out $out -AppImage $image -MacArm64 $mac
    $macos = @(
        'macos-aarch64.asset: claude-switch-macos-aarch64.zip'
        'macos-aarch64.url: https://github.com/Kaan88/claude-switch/releases/download/v0.2.0/claude-switch-macos-aarch64.zip'
        'macos-aarch64.sha256: ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad'
        'macos-aarch64.size: 3'
    )
    $expected = (($fixture + $linux + $macos) -join "`n") + "`n"
    $actual = [Text.Encoding]::UTF8.GetString([IO.File]::ReadAllBytes($out))
    if ($actual -cne $expected) { throw 'Unexpected manifest with the macOS zip.' }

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
    Write-Host '9 update manifest writer cases passed.'
} finally {
    Remove-Item -LiteralPath $exe, $out, $image, $mac -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $scratch
}
