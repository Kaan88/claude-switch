#!/usr/bin/env bash
# Build the macOS release of Claude Switch as a zipped .app bundle: the macOS counterpart of
# tools/package-appimage.sh (release executable, third-party notices, then the package).
set -euo pipefail

usage() {
    cat <<'EOF'
Usage: tools/package-macos.sh [options]

Builds the release executable for this Mac's processor (or --arch), writes its third-party
notices, puts both with the icon into "Claude Switch.app", signs it ad hoc and zips it as
dist/claude-switch-macos-<arch>.zip. The self-update unpacks the release asset of that name,
checks its signature and bundle identifier, and swaps it for the running bundle. The same bundle
also goes into dist/claude-switch-macos-<arch>.dmg, the disk image a person installs from: drag
the app onto the Applications link beside it.

Options:
  --version X.Y.Z    Fail unless the workspace version is X.Y.Z (as package.ps1 -AppVersion)
  --arch ARCH        aarch64 or x86_64 (default: this Mac's)
  --out DIR          Where to write the zip, disk image and notices (default: dist)
  --sign IDENTITY    A codesign identity (default: "-", an ad-hoc signature, which Gatekeeper
                     does not trust for a download: see docs/MACOS-PORT.md)
  --offline          Pass --offline to cargo (needs a filled cache)
  -h, --help         Show this text

Needs: cargo, pwsh (the notices audit, tools/write-third-party-notices.ps1), and the system's
sips, iconutil, codesign, ditto, hdiutil and shasum. CARGO_TARGET_DIR is honoured.
EOF
}

app=claude-switch
bundle_name="Claude Switch"
bundle_id=io.github.kaan88.claude-switch

expected=
out=
arch=
sign=-
offline=()
while [ $# -gt 0 ]; do
    case "$1" in
        -h | --help) usage; exit 0 ;;
        --version) expected="${2:?--version needs X.Y.Z}"; shift 2 ;;
        --arch) arch="${2:?--arch needs aarch64 or x86_64}"; shift 2 ;;
        --out) out="${2:?--out needs a folder}"; shift 2 ;;
        --sign) sign="${2:?--sign needs an identity}"; shift 2 ;;
        --offline) offline=(--offline); shift ;;
        *) echo "package-macos.sh: unknown option '$1'" >&2; usage >&2; exit 2 ;;
    esac
done

if [ "$(uname -s)" != "Darwin" ]; then
    echo "package-macos.sh: builds only on macOS." >&2
    exit 1
fi
if [ -z "$arch" ]; then
    case "$(uname -m)" in
        arm64) arch=aarch64 ;;
        x86_64) arch=x86_64 ;;
        *) echo "package-macos.sh: unknown processor $(uname -m); pass --arch." >&2; exit 1 ;;
    esac
fi
case "$arch" in
    aarch64 | x86_64) ;;
    *) echo "package-macos.sh: --arch is aarch64 or x86_64." >&2; exit 1 ;;
esac
target="$arch-apple-darwin"
asset="$app-macos-$arch.zip"
image="$app-macos-$arch.dmg"
for tool in cargo pwsh sips iconutil codesign ditto hdiutil shasum; do
    command -v "$tool" >/dev/null || { echo "package-macos.sh: $tool not found." >&2; exit 1; }
done

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# Paths given on the command line are the caller's, made absolute before moving to the repository.
absolute() { case "$1" in /*) echo "$1" ;; *) echo "$PWD/$1" ;; esac; }
[ -z "$out" ] || out="$(absolute "$out")"
target_dir="$(absolute "${CARGO_TARGET_DIR:-$root/target}")"
cd "$root"
out="${out:-$root/dist}"

version="$(awk '/^\[workspace\.package\]/{p=1;next} /^\[/{p=0} p&&/^version[ ]*=/{gsub(/[" ]/,"",$3);print $3;exit}' Cargo.toml)"
[ -n "$version" ] || { echo "package-macos.sh: cannot read the version from Cargo.toml." >&2; exit 1; }
if [ -n "$expected" ] && [ "$expected" != "$version" ]; then
    echo "package-macos.sh: expected version $expected; the workspace is $version." >&2
    exit 1
fi

# 1. The release executable.
rustup target add "$target" >/dev/null 2>&1 || true
CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" cargo build --release --locked ${offline[@]+"${offline[@]}"} -p "$app" \
    --target "$target" --target-dir "$target_dir"
exe="$target_dir/$target/release/$app"
[ -x "$exe" ] || { echo "package-macos.sh: the build left no $exe." >&2; exit 1; }
# Settings shows "Version X.Y.Z" (concat! of CARGO_PKG_VERSION, one string in the binary).
grep -qaF "Version $version" "$exe" \
    || { echo "package-macos.sh: $exe does not carry version $version." >&2; exit 1; }

# 2. The notices, audited for the macOS dependency tree.
mkdir -p "$out"
notices="$out/THIRD-PARTY-NOTICES"
notice_flags=(-Target "$target" -Out "$notices")
[ ${#offline[@]} -eq 0 ] || notice_flags+=(-Offline)
pwsh -NoProfile -NonInteractive -File "$root/tools/write-third-party-notices.ps1" "${notice_flags[@]}"

# 3. The bundle. The updater requires the executable at Contents/MacOS under the running one's
#    name, an Info.plist with the same CFBundleIdentifier, and a signature that verifies.
work="$target_dir/macos-bundle/$arch"
bundle="$work/$bundle_name.app"
rm -rf "$work"
mkdir -p "$bundle/Contents/MacOS" "$bundle/Contents/Resources"
install -m 755 "$exe" "$bundle/Contents/MacOS/$app"
install -m 644 "$notices" "$bundle/Contents/Resources/THIRD-PARTY-NOTICES"
install -m 644 LICENSE "$bundle/Contents/Resources/LICENSE"

iconset="$work/$app.iconset"
mkdir -p "$iconset"
for size in 16 32 128 256; do
    sips -z "$size" "$size" assets/logo-256.png --out "$iconset/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    [ "$double" -gt 256 ] && continue
    sips -z "$double" "$double" assets/logo-256.png --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$bundle/Contents/Resources/$app.icns"

cat >"$bundle/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>$bundle_name</string>
  <key>CFBundleDisplayName</key><string>$bundle_name</string>
  <key>CFBundleIdentifier</key><string>$bundle_id</string>
  <key>CFBundleExecutable</key><string>$app</string>
  <key>CFBundleIconFile</key><string>$app</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
</dict>
</plist>
PLIST
plutil -lint "$bundle/Contents/Info.plist" >/dev/null

# A real identity also gets the hardened runtime notarization asks for; an ad-hoc one is only
# what the updater's check needs.
sign_flags=(--force --deep --sign "$sign")
[ "$sign" = "-" ] || sign_flags+=(--options runtime --timestamp)
codesign "${sign_flags[@]}" "$bundle"
codesign --verify --deep --strict "$bundle"

# 4. Pack: a zip of the bundle itself, as the updater unpacks it (ditto keeps its links and modes).
zip="$out/$asset"
rm -f "$zip"
ditto -c -k --sequesterRsrc --keepParent "$bundle" "$zip"

# 5. A smoke test that opens no window: the bundled program prints its help, with a throwaway home
#    that keeps it away from real settings.
scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
mkdir -p "$scratch/home"
ditto -x -k "$zip" "$scratch/unpacked"
help="$(cd "$scratch" && env -i PATH=/usr/bin:/bin HOME="$scratch/home" TMPDIR="$scratch/" \
    "$scratch/unpacked/$bundle_name.app/Contents/MacOS/$app" --help)"
case "$help" in
    "Claude Switch:"*) ;;
    *) echo "package-macos.sh: the bundled program did not print its help." >&2; exit 1 ;;
esac

# 6. The disk image: the unpacked bundle (the one the smoke test ran) beside a link to
#    /Applications, compressed read-only. A real identity signs the image too.
stage="$scratch/dmg"
mkdir -p "$stage"
ditto "$scratch/unpacked/$bundle_name.app" "$stage/$bundle_name.app"
ln -s /Applications "$stage/Applications"
dmg="$out/$image"
rm -f "$dmg"
hdiutil create -quiet -volname "$bundle_name" -srcfolder "$stage" -fs HFS+ -format UDZO -ov "$dmg"
[ "$sign" = "-" ] || codesign --force --timestamp --sign "$sign" "$dmg"
hdiutil verify -quiet "$dmg"

ls -l "$zip" "$dmg"
shasum -a 256 "$zip" "$dmg"
