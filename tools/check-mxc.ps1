# Inspect the linked SDK's flags without launching the Windows application.
[CmdletBinding()]
param([Parameter(Mandatory)] [string] $Executable)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$bytes = [IO.File]::ReadAllBytes((Resolve-Path -LiteralPath $Executable).Path)
$text = [Text.Encoding]::ASCII.GetString($bytes)
$marker = 'CS-MXC-BUILD-v1!'
$start = $text.IndexOf($marker, [StringComparison]::Ordinal)
if ($start -lt 0 -or $start -ne $text.LastIndexOf($marker, [StringComparison]::Ordinal)) {
    throw 'Expected one MXC build record in the executable.'
}
$flags = $start + $marker.Length
if ($flags + 2 -gt $bytes.Length -or $bytes[$flags] -ne 0 -or $bytes[$flags + 1] -ne 0) {
    throw 'MXC has Microsoft routing or required diagnostic collection enabled, or the build record is incomplete.'
}
if ($text.Contains('mxc_telemetry.dll', [StringComparison]::OrdinalIgnoreCase) -or
    $text.Contains([string]::Join([char]0, 'mxc_telemetry.dll'.ToCharArray()), [StringComparison]::OrdinalIgnoreCase)) {
    throw 'Unexpected reference to the MXC telemetry component.'
}
Write-Output "MXC build record at $start in $Executable ($($bytes.Length) bytes). Microsoft routing and required collection are both off."
