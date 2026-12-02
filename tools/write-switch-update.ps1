# Write the toolkit manifest after packaging the tagged executable.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string] $Version,
    [Parameter(Mandatory)][string] $Exe,
    [Parameter(Mandatory)][string] $Out
)

$ErrorActionPreference = 'Stop'
$number = '(?:0|[1-9][0-9]{0,8})'
if ($Version -cnotmatch "\A$number\.$number\.$number(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?\z" -or
    ($Matches[1] -and ($Matches[1].Length -gt 32 -or
        ($Matches[1].Split('.') | Where-Object { $_ -cmatch '\A[0-9]+\z' -and $_ -cnotmatch "\A$number\z" })))) {
    throw "Invalid update version '$Version'."
}

$file = Get-Item -LiteralPath $Exe
if ($file.PSIsContainer -or $file.Length -le 0 -or $file.Length -gt 128MB) {
    throw 'The app update must be a nonempty file of at most 128 MiB.'
}
$name = 'claude-switch.exe'
$url = "https://github.com/Kaan88/claude-switch/releases/download/v$Version/$name"
$hash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
$size = $file.Length.ToString([Globalization.CultureInfo]::InvariantCulture)
$lines = @(
    'manifest: 1'
    "version: $Version"
    "windows-x86_64.asset: $name"
    "windows-x86_64.url: $url"
    "windows-x86_64.sha256: $hash"
    "windows-x86_64.size: $size"
)
$path = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Out)
[IO.File]::WriteAllText($path, ($lines -join "`n") + "`n", [Text.UTF8Encoding]::new($false))
