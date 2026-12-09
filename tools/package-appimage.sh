#!/usr/bin/env bash
# Build the Linux release of Claude Switch as an AppImage: the Linux counterpart of
# tools/package.ps1 (release executable, third-party notices, then the package).
set -euo pipefail

usage() {
    cat <<'EOF'
Usage: tools/package-appimage.sh [options]

Builds the release executable, writes its third-party notices and packs both, with the desktop
entry and icon, into dist/claude-switch-x86_64.AppImage. The self-update replaces the running
AppImage with the release asset of that name.

Options:
  --version X.Y.Z      Fail unless the workspace version is X.Y.Z (as package.ps1 -AppVersion)
  --out DIR            Where to write the AppImage and notices (default: dist)
  --runtime-file FILE  The AppImage type-2 runtime to embed; by default the pinned release is
                       downloaded once into $XDG_CACHE_HOME/claude-switch-build and hash checked
  --offline            Pass --offline to cargo (needs a filled cache and --runtime-file or a
                       cached runtime)
  -h, --help           Show this text

Needs: cargo, pwsh (the notices audit, tools/write-third-party-notices.ps1), appimagetool,
mksquashfs, curl and sha256sum. CARGO_TARGET_DIR is honoured.
EOF
}

app=claude-switch
asset="$app-x86_64.AppImage"
target=x86_64-unknown-linux-gnu
# The AppImage type-2 runtime (github.com/AppImage/type2-runtime), as markdown-viewer-rs pins it.
runtime_tag=20251108
runtime_sha256=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d

expected=
out=
runtime=
offline=()
while [ $# -gt 0 ]; do
    case "$1" in
        -h | --help) usage; exit 0 ;;
        --version) expected="${2:?--version needs X.Y.Z}"; shift 2 ;;
        --out) out="${2:?--out needs a folder}"; shift 2 ;;
        --runtime-file) runtime="${2:?--runtime-file needs a file}"; shift 2 ;;
        --offline) offline=(--offline); shift ;;
        *) echo "package-appimage.sh: unknown option '$1'" >&2; usage >&2; exit 2 ;;
    esac
done

if [ "$(uname -s)-$(uname -m)" != "Linux-x86_64" ]; then
    echo "package-appimage.sh: builds only on x86_64 Linux." >&2
    exit 1
fi
for tool in cargo pwsh appimagetool mksquashfs sha256sum; do
    command -v "$tool" >/dev/null || { echo "package-appimage.sh: $tool not found." >&2; exit 1; }
done

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# Paths given on the command line are the caller's, read before moving to the repository.
[ -z "$out" ] || out="$(realpath -m "$out")"
[ -z "$runtime" ] || runtime="$(realpath -m "$runtime")"
target_dir="$(realpath -m "${CARGO_TARGET_DIR:-$root/target}")"
cd "$root"
out="${out:-$root/dist}"

version="$(awk '/^\[workspace\.package\]/{p=1;next} /^\[/{p=0} p&&/^version[ ]*=/{gsub(/[" ]/,"",$3);print $3;exit}' Cargo.toml)"
[ -n "$version" ] || { echo "package-appimage.sh: cannot read the version from Cargo.toml." >&2; exit 1; }
if [ -n "$expected" ] && [ "$expected" != "$version" ]; then
    echo "package-appimage.sh: expected version $expected; the workspace is $version." >&2
    exit 1
fi

# 1. The release executable.
CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" cargo build --release --locked "${offline[@]}" -p "$app" \
    --target "$target" --target-dir "$target_dir"
exe="$target_dir/$target/release/$app"
[ -x "$exe" ] || { echo "package-appimage.sh: the build left no $exe." >&2; exit 1; }
# The build's version, as the Windows script reads the executable's file version.
# Settings shows "Version X.Y.Z" (concat! of CARGO_PKG_VERSION, one string in the binary).
grep -qaF "Version $version" "$exe" \
    || { echo "package-appimage.sh: $exe does not carry version $version." >&2; exit 1; }
# Weak symbols (` w ` in objdump's flags: newer calls used only when there) do not count.
glibc="$(objdump -T "$exe" 2>/dev/null | grep 'GLIBC_' | grep -v ' w ' | grep -o 'GLIBC_[0-9.]*' \
    | sed 's/GLIBC_//' | sort -V | tail -1 || true)"
[ -z "$glibc" ] || echo "Highest glibc symbol version needed: $glibc"
# GLIBC_FLOOR (the release sets it): the oldest glibc the AppImage must start on.
if [ -n "${GLIBC_FLOOR:-}" ] && [ -n "$glibc" ] \
    && [ "$(printf '%s\n%s\n' "$GLIBC_FLOOR" "$glibc" | sort -V | tail -1)" != "$GLIBC_FLOOR" ]; then
    echo "package-appimage.sh: $exe needs glibc $glibc, above the floor $GLIBC_FLOOR." >&2
    exit 1
fi

# 2. The notices, audited for the Linux dependency tree.
mkdir -p "$out"
notices="$out/THIRD-PARTY-NOTICES"
notice_flags=(-Target "$target" -Out "$notices")
[ ${#offline[@]} -eq 0 ] || notice_flags+=(-Offline)
pwsh -NoProfile -NonInteractive -File "$root/tools/write-third-party-notices.ps1" "${notice_flags[@]}"

# 3. The AppDir. The toolkit's updater accepts only the program AppRun leads to, so AppRun is a
#    link to usr/bin/claude-switch (mdshared-app docs/LINUX.md, "AppImage self-update").
appdir="$target_dir/appimage/AppDir"
rm -rf "$appdir"
mkdir -p "$appdir/usr/bin" "$appdir/usr/share/doc/$app" "$appdir/usr/share/icons/hicolor/256x256/apps"
install -m 755 "$exe" "$appdir/usr/bin/$app"
install -m 644 "$notices" "$appdir/usr/share/doc/$app/THIRD-PARTY-NOTICES"
install -m 644 LICENSE "$appdir/usr/share/doc/$app/LICENSE"
install -m 644 assets/logo-256.png "$appdir/usr/share/icons/hicolor/256x256/apps/$app.png"
install -m 644 assets/logo-256.png "$appdir/$app.png"
install -m 644 assets/logo-256.png "$appdir/.DirIcon"
install -m 644 tools/appimage/$app.desktop "$appdir/$app.desktop"
ln -s "usr/bin/$app" "$appdir/AppRun"

# 4. The runtime appimagetool embeds, checked against its pin, so appimagetool downloads nothing.
if [ -z "$runtime" ]; then
    cache="${XDG_CACHE_HOME:-$HOME/.cache}/claude-switch-build"
    runtime="$cache/runtime-x86_64-$runtime_tag"
    if [ ! -f "$runtime" ]; then
        if [ ${#offline[@]} -ne 0 ]; then
            echo "package-appimage.sh: no cached runtime at $runtime; pass --runtime-file." >&2
            exit 1
        fi
        command -v curl >/dev/null || { echo "package-appimage.sh: curl not found." >&2; exit 1; }
        mkdir -p "$cache"
        curl -fsSL -o "$runtime.part" \
            "https://github.com/AppImage/type2-runtime/releases/download/$runtime_tag/runtime-x86_64"
        # Kept only once it matches, so a bad download is fetched again next time.
        echo "$runtime_sha256  $runtime.part" | sha256sum -c --quiet - \
            || { rm -f "$runtime.part"; echo "package-appimage.sh: the downloaded runtime does not match its pin." >&2; exit 1; }
        mv "$runtime.part" "$runtime"
    fi
fi
echo "$runtime_sha256  $runtime" | sha256sum -c --quiet - \
    || { echo "package-appimage.sh: $runtime does not match the pinned runtime's SHA-256." >&2; exit 1; }

# 5. Pack. SOURCE_DATE_EPOCH (the commit's time) keeps the squashfs time stamps the same.
image="$out/$asset"
rm -f "$image"
epoch="$(git log -1 --format=%ct 2>/dev/null || date +%s)"
find "$appdir" -exec touch -h -d "@$epoch" {} +
ARCH=x86_64 SOURCE_DATE_EPOCH="$epoch" appimagetool --no-appstream --runtime-file "$runtime" \
    "$appdir" "$image" >/dev/null
chmod 755 "$image"

# 6. A smoke test that opens no window: the packed program prints its help. Extract-and-run needs
#    no FUSE (CI runners have none), and a throwaway home keeps it away from real settings.
scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
mkdir -p "$scratch/home/.config"
help="$(cd "$scratch" && env -i PATH=/usr/bin:/bin HOME="$scratch/home" XDG_CONFIG_HOME="$scratch/home/.config" \
    TMPDIR="$scratch" APPIMAGE_EXTRACT_AND_RUN=1 "$image" --help)"
case "$help" in
    "Claude Switch:"*) ;;
    *) echo "package-appimage.sh: the AppImage did not print its help." >&2; exit 1 ;;
esac

ls -l "$image"
sha256sum "$image"
