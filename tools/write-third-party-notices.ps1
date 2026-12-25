# Generate the notices for the locked executable of one target (PowerShell 7): the Windows
# executable by default, the Linux one (packed by package-appimage.sh) or a macOS one (packed by
# package-macos.sh) with -Target.
[CmdletBinding()]
param(
    [string] $Out = (Join-Path $PSScriptRoot '../THIRD-PARTY-NOTICES'),
    [ValidateSet('x86_64-pc-windows-msvc', 'x86_64-unknown-linux-gnu', 'aarch64-apple-darwin', 'x86_64-apple-darwin')]
    [string] $Target = 'x86_64-pc-windows-msvc',
    [switch] $Offline
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$outPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Out)
$root = Split-Path -Parent $PSScriptRoot
$target = $Target
$flags = @('--locked')
if ($Offline) { $flags += '--offline' }

# Review all alternatives, not just the first acceptable choice. Slash is Cargo's legacy OR.
$allowed = 'MIT', 'MIT-0', 'Apache-2.0', 'BSD-2-Clause', 'BSD-3-Clause', 'ISC', 'Zlib', 'Unicode-3.0',
    'MPL-2.0', '0BSD', 'BSL-1.0', 'Unlicense', 'CC0-1.0', 'Unicode-DFS-2016', 'LicenseRef-Sublime-Text-Packages'
# Exceptions a licence may carry (`Apache-2.0 WITH LLVM-exception`): each only widens it.
$allowedExceptions = @('LLVM-exception')
function Assert-License([string] $expression, [string] $label) {
    # MXC enables ureq's certificate data on Windows. CDLA-Permissive-2.0 §2.1
    # requires the agreement alongside the data. Include this crate's LICENSE
    # below and keep the exception specific to the reviewed release.
    if ($label -ceq 'webpki-root-certs 1.0.12' -and $expression -ceq 'CDLA-Permissive-2.0') { return }
    $tokens = [regex]::Matches($expression, '[A-Za-z0-9.-]+|[()/]|\S').Value
    $operand = $true
    $exception = $false
    $depth = 0
    foreach ($token in $tokens) {
        if ($exception) {
            if ($token -cnotin $allowedExceptions) { throw "$label uses an unsupported licence exception: $expression" }
            $exception = $false
            continue
        }
        if ($operand -and $token -ceq '(') { $depth++; continue }
        if ($operand -and $token -cin $allowed) { $operand = $false; continue }
        if (-not $operand -and $token -ceq 'WITH') { $exception = $true; continue }
        if (-not $operand -and $token -cin @('AND', 'OR', '/')) { $operand = $true; continue }
        if (-not $operand -and $token -ceq ')' -and $depth -gt 0) { $depth--; continue }
        throw "$label uses an unsupported licence expression: $expression"
    }
    if ($operand -or $exception -or $depth -ne 0) { throw "$label has a missing or invalid licence expression: $expression" }
}

Push-Location -LiteralPath $root
try {
    # Cargo applies the real target cfg and feature resolution. Exclude proc macros and their
    # subtrees unless a crate also has a normal, non-proc-macro path to the executable.
    $tree = & cargo tree @flags -p claude-switch '--edges=normal,no-proc-macro' --target $target --prefix none --no-dedupe --format '{p}'
    if ($LASTEXITCODE -ne 0) { throw "cargo tree failed ($LASTEXITCODE)." }
    $json = & cargo metadata @flags --format-version 1 --filter-platform $target
    if ($LASTEXITCODE -ne 0) { throw "cargo metadata failed ($LASTEXITCODE)." }
    $metadata = ConvertFrom-Json -InputObject ($json -join "`n")
} finally {
    Pop-Location
}

# These exact checkouts were reviewed for assets. The toolkit's have a repository-level MIT
# LICENSE but crate manifests that omit the licence expression; the winit and softbuffer forks
# (the toolkit's Wayland shadow margin, root Cargo.toml's [patch.crates-io]) are the crates.io
# releases with one small patch each, their licences and licence files unchanged. New pins
# require another audit.
# This list says nothing about runtime behaviour: see docs/FABLE-REVIEW.md for what of a pin was read.
$reviewedGit = @(
    'git+https://github.com/Kaan88/markdown-shared-rs?rev=137121c6a0006ad524cffc40ef4d29410dcb332f#137121c6a0006ad524cffc40ef4d29410dcb332f'
    'git+https://github.com/Kaan88/markdown-shared-rs?rev=48eb3cefb17f5025f3ac418f7a01b31b7a914779#48eb3cefb17f5025f3ac418f7a01b31b7a914779'
    'git+https://github.com/Kaan88/markdown-shared-rs?rev=48eedb886610709fa7b6732fdeb5c2197de55d31#48eedb886610709fa7b6732fdeb5c2197de55d31'
    'git+https://github.com/Kaan88/markdown-shared-rs?rev=7613c96608f83d49789684baf8a3e8a60936b0d6#7613c96608f83d49789684baf8a3e8a60936b0d6'
    'git+https://github.com/Kaan88/markdown-shared-rs?rev=4969c96aab4ba11bb81f3af6da46e666604f8cdd#4969c96aab4ba11bb81f3af6da46e666604f8cdd'
    'git+https://github.com/Kaan88/markdown-shared-rs?rev=010ac7ede770432add93bc6d1cbb19a0492f7e2a#010ac7ede770432add93bc6d1cbb19a0492f7e2a'
    'git+https://github.com/Kaan88/markdown-shared-rs?rev=6aef65ec3b56039ff8cbc7b4dd81de6720f5d0b9#6aef65ec3b56039ff8cbc7b4dd81de6720f5d0b9'
    'git+https://github.com/Kaan88/markdown-shared-rs?rev=4d70dabe9669e4402e03d388995da098cfd040a7#4d70dabe9669e4402e03d388995da098cfd040a7'
    'git+https://github.com/Kaan88/markdown-shared-rs?rev=1641f1e35dbfbe541d337f03bdef5a869335a8a6#1641f1e35dbfbe541d337f03bdef5a869335a8a6'
    'git+https://github.com/Kaan88/markdown-shared-rs?rev=480d3c9bc48b0b4827777129ff6a1296d883854e#480d3c9bc48b0b4827777129ff6a1296d883854e'
    'git+https://github.com/Kaan88/winit?rev=89ace86e65387b44cec55730e5691e894b451722#89ace86e65387b44cec55730e5691e894b451722'
    'git+https://github.com/Kaan88/softbuffer?rev=dd18fec9d08e2f466c42d4c2cece62aa0ee1eba9#dd18fec9d08e2f466c42d4c2cece62aa0ee1eba9'
    'git+https://github.com/Kaan88/markdown-viewer-rs?rev=01f67b2aba1a89e0e1ccfba5f423b1b8085a6b99#01f67b2aba1a89e0e1ccfba5f423b1b8085a6b99'
    'git+https://github.com/Kaan88/markdown-viewer-rs?rev=3061d5d05b16b0821cbf9c28635aafcf404d0a0b#3061d5d05b16b0821cbf9c28635aafcf404d0a0b'
)
# These exact registry releases ship no licence text of their own (it is in their repository, or
# nowhere): the text below, in tools/notice-assets, was checked against each one's manifest and
# repository. A new version fails again until it is checked. All are macOS only (winit, trash).
$objc2 = @('notice-assets/objc2-mit.txt', 'notice-assets/objc2-license.md')
$reviewedTexts = @{
    # MXC 1.3.0 omits the root LICENSE.md (microsoft/mxc 6ed7dd96129b1acce9abcf612a353e5ef93cf20c).
    'mxc-sdk 1.3.0' = @('notice-assets/mxc-mit.txt')
    # Root licences from the repositories at the revisions in .cargo_vcs_info.json.
    # google/flatbuffers 7e163021, microsoft/tracelogging bdd914bd.
    'flatbuffers 25.12.19' = @('notice-assets/flatbuffers-apache-2.0.txt')
    'tracelogging 1.2.4' = @('notice-assets/tracelogging-mit.txt')
    'dispatch 0.2.0' = @('notice-assets/dispatch-mit.txt')
    # The native agent (crates/agent): oi-kit and the crates it brings that ship no licence file.
    # Texts copied from each repository's LICENSE (2026-12-19): Goose d7dcf76, ACP rust-sdk dd927ca,
    # ACP schema 0514d64, include_dir d742c6f, jsonschema 2e47462, Nugine/simd dff9585. Goose has
    # no NOTICE file.
    'oi-kit-agent 0.1.0-alpha.16' = @('notice-assets/goose-apache-2.0.txt')
    'oi-kit-context-management 0.1.0-alpha.16' = @('notice-assets/goose-apache-2.0.txt')
    'oi-kit-provider-types 0.1.0-alpha.16' = @('notice-assets/goose-apache-2.0.txt')
    'oi-kit-providers 0.1.0-alpha.16' = @('notice-assets/goose-apache-2.0.txt')
    'goose-acp-types 0.1.0-alpha.16' = @('notice-assets/goose-apache-2.0.txt')
    'agent-client-protocol 2.2.0' = @('notice-assets/acp-rust-sdk-apache-2.0.txt')
    'agent-client-protocol-schema 1.9.1' = @('notice-assets/acp-schema-apache-2.0.txt')
    'include_dir 0.7.4' = @('notice-assets/include_dir-mit.txt')
    'jsonschema-regex 0.61.2' = @('notice-assets/jsonschema-mit.txt')
    'jsonschema-value 0.61.2' = @('notice-assets/jsonschema-mit.txt')
    'uuid-simd 0.8.0' = @('notice-assets/nugine-simd-mit.txt')
    'vsimd 0.8.0' = @('notice-assets/nugine-simd-mit.txt')
    # tree-sitter's crate ships no licence file at its root; text from its repository's LICENSE at
    # v0.25.10 (da6fe9b, 2026-12-19).
    'tree-sitter 0.25.10' = @('notice-assets/tree-sitter-mit.txt')
    # The alloc-stdlib package omits the repository's BSD licence.
    'alloc-stdlib 0.2.4' = @('notice-assets/alloc-stdlib-bsd-3-clause.txt')
}
# The licence each reviewed text is: MIT unless named here.
$reviewedLicence = @{}
$reviewedLicence['alloc-stdlib 0.2.4'] = 'BSD-3-Clause'
foreach ($label in @(
    'oi-kit-agent 0.1.0-alpha.16', 'oi-kit-context-management 0.1.0-alpha.16', 'oi-kit-provider-types 0.1.0-alpha.16',
    'oi-kit-providers 0.1.0-alpha.16', 'goose-acp-types 0.1.0-alpha.16', 'agent-client-protocol 2.2.0',
    'agent-client-protocol-schema 1.9.1', 'flatbuffers 25.12.19'
)) { $reviewedLicence[$label] = 'Apache-2.0' }
foreach ($label in @(
    'block2 0.5.1', 'block2 0.6.2', 'dispatch2 0.3.1', 'objc-sys 0.3.5', 'objc2 0.5.3', 'objc2 0.6.5',
    'objc2-app-kit 0.2.2', 'objc2-app-kit 0.3.2', 'objc2-core-foundation 0.3.2',
    'objc2-core-graphics 0.3.2', 'objc2-core-services 0.3.2', 'objc2-core-text 0.3.2', 'objc2-image-io 0.3.2',
    'objc2-encode 4.1.0', 'objc2-foundation 0.2.2', 'objc2-foundation 0.3.2', 'objc2-quartz-core 0.3.2'
)) { $reviewedTexts[$label] = $objc2 }
$packages = @(
    foreach ($line in ($tree | Sort-Object -Unique -CaseSensitive)) {
        if ($line -cnotmatch '^(\S+) v(\S+)(?: \((.+)\))?$') { throw "Unrecognized cargo tree row: $line" }
        $name, $version, $location = $Matches[1], $Matches[2], $Matches[3]
        $candidates = $metadata.packages | Where-Object { $_.name -ceq $name -and $_.version -ceq $version }
        $match = @(
            if ($location -cmatch '^(https?://.+#[a-f0-9]+)$') {
                $candidates | Where-Object { $_.source -clike "git+$location*" }
            } elseif ($location) {
                $candidates | Where-Object { -not $_.source -and (Split-Path $_.manifest_path) -eq $location }
            } else {
                $candidates | Where-Object { $_.source -clike 'registry+*' -or $_.source -clike 'sparse+*' }
            }
        )
        if ($match.Count -ne 1) { throw "Could not uniquely resolve cargo tree row: $line" }
        $match[0]
    }
)
if (-not $packages -or 'claude-switch' -cnotin $packages.name) { throw 'Executable missing from the inventory.' }

$lines = [Collections.Generic.List[string]]::new()
$texts = [Collections.Generic.List[string]]::new()
$index = [Collections.Generic.Dictionary[string, int]]::new([StringComparer]::Ordinal)
$utf8 = [Text.UTF8Encoding]::new($false, $true)

function Add-Notice([string] $source, [string] $path) {
    $text = [IO.File]::ReadAllText($path, $utf8).Replace("`r`n", "`n").Replace("`r", "`n").TrimEnd("`n")
    if ([string]::IsNullOrWhiteSpace($text)) { throw "Empty licence/notice: $path" }
    if (-not $index.ContainsKey($text)) {
        $texts.Add($text)
        $index.Add($text, $texts.Count)
    }
    $lines.Add("  $source -> text $($index[$text])")
}

$lines.AddRange([string[]]@(
    'Claude Switch | Third-party notices'
    "Generated by tools/write-third-party-notices.ps1 for $target."
    'Inventory: locked normal dependencies, excluding proc-macro, build and dev-only trees.'
    'Workspace crates are listed for completeness. Identical notice texts are printed once.'
    ''
    'Crates'
    '======'
))
foreach ($p in ($packages | Sort-Object name, version, source -CaseSensitive -Culture en-US)) {
    $label = "$($p.name) $($p.version)"
    $dir = Split-Path $p.manifest_path
    $licence = $p.license
    $fallback = $null
    if ($p.source -clike 'git+*') {
        if ($p.source -cnotin $reviewedGit) { throw "Unaudited git source: $($p.source)" }
        $rev = ($p.source -split '#')[-1]
        $checkout = [IO.DirectoryInfo]::new($dir)
        while ($checkout -and -not $rev.StartsWith($checkout.Name, [StringComparison]::Ordinal)) {
            $checkout = $checkout.Parent
        }
        if (-not $checkout) { throw "Cannot find pinned checkout for $label" }
        $fallback = Join-Path $checkout.FullName 'LICENSE'
        # The softbuffer fork has no repository LICENSE: its manifest names the licences, and its
        # LICENSE-MIT and LICENSE-APACHE sit beside it.
        if (-not (Test-Path -LiteralPath $fallback -PathType Leaf)) {
            if (-not $licence) { throw "No licence for $label" }
            $fallback = $null
        }
        if (-not $licence) { $licence = 'MIT' }
    } elseif ($p.id -cin $metadata.workspace_members) {
        $fallback = Join-Path $root 'LICENSE'
    }
    Assert-License $licence $label
    $source = if ($p.source) { " ($($p.source))" } else { ' (Claude Switch workspace)' }
    $lines.Add('')
    $lines.Add("$label [$licence]$source")

    $files = @(Get-ChildItem -LiteralPath $dir -File | Where-Object {
        $_.Name -match '^(licen[sc]e|copying|notice|copyright|unlicense)([-_.]|$)'
    } | ForEach-Object FullName)
    if ($p.license_file) { $files += Join-Path $dir $p.license_file }
    # A NOTICE does not replace the workspace/checkout licence.
    if ($fallback) { $files += $fallback }
    $upstream = @()
    if (($p.source -clike 'registry+*' -or $p.source -clike 'sparse+*') -and $reviewedTexts.ContainsKey($label)) {
        $expected = if ($reviewedLicence.ContainsKey($label)) { $reviewedLicence[$label] } else { 'MIT' }
        if (-not ($licence -split ' OR ' -ceq $expected)) { throw "$label is no longer $expected`: review its text in tools/notice-assets" }
        $upstream = @($reviewedTexts[$label] | ForEach-Object { Join-Path $PSScriptRoot $_ })
        $files += $upstream
    }
    if (-not ($p.license_file -or $fallback -or $upstream -or ($files | Where-Object {
        (Split-Path $_ -Leaf) -match '^(licen[sc]e|copying|unlicense)([-_.]|$)'
    }))) { throw "No licence text found for $label" }
    foreach ($file in ($files | Sort-Object -Unique -CaseSensitive -Culture en-US)) {
        $fileLabel = if ($file -eq $fallback) { 'Repository LICENSE' } elseif ($file -cin $upstream) { "Upstream $(Split-Path $file -Leaf)" } else { [IO.Path]::GetRelativePath($dir, $file).Replace('\', '/') }
        Add-Notice $fileLabel $file
    }
    # Registry packages can carry additional notices beside vendored code or data.
    # The nested notices shipped so far: Unicode tables, tracing-core's vendored spin lock and the
    # Wayland protocol descriptions (Linux).
    if ($p.source -clike 'registry+*' -or $p.source -clike 'sparse+*') {
        $nested = @(Get-ChildItem -LiteralPath $dir -Recurse -File | Where-Object {
            $_.DirectoryName -ne $dir -and $_.Name -match '^(licen[sc]e|copying|notice|copyright|unlicense)([-_.]|$)'
        } | Sort-Object FullName -CaseSensitive -Culture en-US)
        foreach ($file in $nested) {
            $fileLabel = [IO.Path]::GetRelativePath($dir, $file.FullName).Replace('\', '/')
            $nestedLicence = switch -CaseSensitive ("$($p.name)/$fileLabel") {
                'regex-syntax/src/unicode_tables/LICENSE-UNICODE' { 'Unicode-DFS-2016' }
                'tracing-core/src/spin/LICENSE' { 'MIT' }
                # The vendored protocol descriptions the Wayland code is generated from.
                'wayland-protocols/protocols/COPYING' { 'MIT' }
                # ring (Linux: the usage request's TLS): its vendored fiat-crypto field arithmetic
                # and once_cell polyfill.
                'ring/third_party/fiat/LICENSE' { 'Apache-2.0' }
                'ring/src/polyfill/once_cell/LICENSE-APACHE' { 'Apache-2.0' }
                'ring/src/polyfill/once_cell/LICENSE-MIT' { 'MIT' }
                # KDE's protocol descriptions; winit generates its blur and shadow code from two
                # of them (blur.xml, shadow.xml: LGPL-2.1-or-later). Accepted by the owner for this
                # one file only (2026-12-09, before 0.1.20); not in $allowed.
                'wayland-protocols-plasma/plasma-wayland-protocols/COPYING.LIB' { 'LGPL-2.1-or-later' }
                # The mascot pictures it covers (Linux only, through wl-clipboard-rs) are docs
                # assets: no source file of petgraph 0.8.3 includes them.
                'petgraph/assets/images/LICENSE.md' { $null }
                # The native agent (crates/agent). minijinja vendors self_cell (Apache-2.0 OR
                # GPL-2.0; the file is the Apache text). zstd is BSD OR GPL-2.0: its BSD LICENSE is
                # the one taken, COPYING is the GPL alternative, not shipped.
                'minijinja/src/vendor/self_cell/LICENSE' { 'Apache-2.0' }
                'zstd-sys/zstd/LICENSE' { 'BSD-3-Clause' }
                'zstd-sys/zstd/COPYING' { $null }
                # tree-sitter (the native agent's command checks, M2 P2) vendors three ICU headers
                # (utf8.h, utf16.h, umachine.h) under ICU 58's Unicode licence, the file's first
                # section; its later sections cover ICU parts tree-sitter does not carry.
                'tree-sitter/src/unicode/LICENSE' { 'Unicode-DFS-2016' }
                # The Wasm standard library includes musl. Keep its complete copyright and licence text.
                'tree-sitter/src/wasm-stdlib/libc/LICENSE' { 'MIT' }
                # Code, not notices: Foundation's NSCopying protocol and its tests (macOS only).
                'objc2-foundation/src/copying.rs' { $null }
                'objc2-foundation/src/tests/copying.rs' { $null }
                default { throw "Unaudited nested licence/notice for $label`: $fileLabel" }
            }
            if (-not $nestedLicence) {
                if ("$($p.name) $($p.version)" -cnotin @('petgraph 0.8.3', 'objc2-foundation 0.2.2', 'objc2-foundation 0.3.2', 'zstd-sys 2.2.0+zstd.1.6.0')) { throw "Re-audit $label`: $fileLabel" }
                continue
            }
            if ($nestedLicence -cne 'LGPL-2.1-or-later') { Assert-License $nestedLicence "$label $fileLabel" }
            Add-Notice "$fileLabel [$nestedLicence]" $file.FullName
        }
    }
}

$fonts = if ($target -clike '*-windows-*') { 'Windows' } elseif ($target -clike '*-apple-*') { 'macOS' } else { 'system (Fontconfig)' }
$lines.AddRange([string[]]@(
    ''
    'Bundled assets'
    '=============='
    "The reviewed markdown-shared-rs and markdown-viewer-rs checkouts use installed $fonts"
    'fonts, not bundled font files. The viewer icon and fixtures are not part of these libraries'
    'in Claude Switch. The toolkit highlighter loads the embedded Syntect syntax/theme packs.'
))
$syntect = @($packages | Where-Object name -ceq 'syntect')
if ($syntect.Count -ne 1 -or $syntect[0].version -cne '5.3.0') { throw 'Re-audit the syntax/theme packs for this Syntect version.' }
$assetList = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'notice-assets/syntect-5.3.0.json') -Raw | ConvertFrom-Json
foreach ($pack in $assetList.packs) {
    $path = Join-Path (Split-Path $syntect[0].manifest_path) "assets/$($pack.file)"
    if ((Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ne $pack.sha256) {
        throw "Syntect asset changed: $($pack.file)"
    }
}

foreach ($asset in $assetList.notices) {
    Assert-License $asset.license $asset.name
    $lines.Add('')
    $lines.Add("$($asset.name) [$($asset.license)]")
    Add-Notice $asset.source (Join-Path $PSScriptRoot "notice-assets/$($asset.file)")
}

# Source copied from OpenAI Codex into crates/agent/src/command_safety/codex (each file names its
# source and commit). Copied source is no crate the inventory can see, so its licence and Codex's
# NOTICE are listed here. Texts copied from Codex 8aedba0c (2026-12-19).
$codex = 'https://github.com/openai/codex/blob/8aedba0c4f5e0f52abb8e49388d9cc8b1f84ec1e'
$lines.Add('')
$lines.Add('OpenAI Codex command checks, copied into the native agent [Apache-2.0]')
if ($Target -like '*-windows-*') {
    $lines.Add('OpenAI Codex mxc-sandbox, adapted for native Windows commands [Apache-2.0]')
}
Add-Notice "$codex/LICENSE" (Join-Path $PSScriptRoot 'notice-assets/codex-apache-2.0.txt')
Add-Notice "$codex/NOTICE" (Join-Path $PSScriptRoot 'notice-assets/codex-notice.txt')

$lines.Add('')
$lines.Add('OpenCode shell capture and output previews, adapted into the native agent [MIT]')
Add-Notice 'https://github.com/anomalyco/opencode/blob/c3a0e3dea16b/LICENSE' (Join-Path $PSScriptRoot 'notice-assets/opencode-mit.txt')

$lines.AddRange([string[]]@('', 'Licence and notice texts', '========================'))
for ($i = 0; $i -lt $texts.Count; $i++) {
    $lines.AddRange([string[]]@('', "----- text $($i + 1) -----", $texts[$i]))
}
[void][IO.Directory]::CreateDirectory((Split-Path -Parent $outPath))
[IO.File]::WriteAllText($outPath, ($lines -join "`n") + "`n", $utf8)
Write-Host "Wrote $($packages.Count) crates and $($assetList.notices.Count) asset notices to $outPath."
