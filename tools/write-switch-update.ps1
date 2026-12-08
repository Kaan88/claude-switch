# Write the toolkit manifest after packaging the tagged executable, and with -AppImage the Linux
# AppImage (tools/package-appimage.sh) beside it; with -MacArm64 and -MacX64 the macOS bundle zips
# (tools/package-macos.sh).
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string] $Version,
    [Parameter(Mandatory)][string] $Exe,
    [Parameter(Mandatory)][string] $Out,
    [string] $AppImage,
    [string] $MacArm64,
    [string] $MacX64
)

$ErrorActionPreference = 'Stop'
$number = '(?:0|[1-9][0-9]{0,8})'
if ($Version -cnotmatch "\A$number\.$number\.$number(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?\z" -or
    ($Matches[1] -and ($Matches[1].Length -gt 32 -or
        ($Matches[1].Split('.') | Where-Object { $_ -cmatch '\A[0-9]+\z' -and $_ -cnotmatch "\A$number\z" })))) {
    throw "Invalid update version '$Version'."
}

# The four lines of one platform's entry. The asset names are the ones Switch accepts
# (switch_update.rs, ASSET).
function Get-Entry([string] $platform, [string] $path, [string] $name) {
    $file = Get-Item -LiteralPath $path
    if ($file.PSIsContainer -or $file.Length -le 0 -or $file.Length -gt 128MB) {
        throw 'The app update must be a nonempty file of at most 128 MiB.'
    }
    $url = "https://github.com/Kaan88/claude-switch/releases/download/v$Version/$name"
    $hash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    $size = $file.Length.ToString([Globalization.CultureInfo]::InvariantCulture)
    "$platform.asset: $name"
    "$platform.url: $url"
    "$platform.sha256: $hash"
    "$platform.size: $size"
}

$lines = @(
    'manifest: 1'
    "version: $Version"
    Get-Entry 'windows-x86_64' $Exe 'claude-switch.exe'
    if ($AppImage) { Get-Entry 'linux-x86_64' $AppImage 'claude-switch-x86_64.AppImage' }
    if ($MacArm64) { Get-Entry 'macos-aarch64' $MacArm64 'claude-switch-macos-aarch64.zip' }
    if ($MacX64) { Get-Entry 'macos-x86_64' $MacX64 'claude-switch-macos-x86_64.zip' }
)
$path = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Out)
[IO.File]::WriteAllText($path, ($lines -join "`n") + "`n", [Text.UTF8Encoding]::new($false))
