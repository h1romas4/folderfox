#!/bin/bash
# Package already-built Apple Silicon binaries. All signing is ad hoc, for
# local testing only. Work on new copies so Cargo outputs stay untouched.
set -Eeuo pipefail

fail() { printf '%s\n' "$*" >&2; exit 1; }
trap 'rc=$?; printf "bundle.sh: command failed with exit code %d near line %s\n" "$rc" "$LINENO" >&2; df -h "${out:-/}" >&2 || true; exit "$rc"' ERR
[[ $(uname -s) == Darwin && $(uname -m) == arm64 ]] || fail "An Apple Silicon Mac is required."
[[ -z ${DOCS_RS+x} ]] || fail "DOCS_RS disables the GPUI Metal shader build."
[[ $# -le 2 ]] || fail "Usage: bundle.sh [binary-directory [output-root]]"

root=$(cd "$(dirname "$0")/../.." && pwd)
target=${CARGO_TARGET_DIR:-"$root/target"}
bin=${1:-"$target/aarch64-apple-darwin/release"}
out=${2:-"$target/macos"}
minimum=${MACOSX_DEPLOYMENT_TARGET:-12.0}
package_version() {
    awk -F '"' '/^\[package\]$/ { pkg=1; next } /^\[/ { pkg=0 } pkg && /^version *= *"/ { print $2; exit }' "$1"
}
version=$(package_version "$root/Cargo.toml")
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "Expected a numeric Cargo package version."
[[ $version == "$(package_version "$root/crates/folderfox-preview-worker/Cargo.toml")" ]] ||
    fail "FolderFox and its preview worker must have the same version."
[[ $minimum =~ ^[0-9]+\.[0-9]+$ ]] || fail "Expected a major.minor deployment target."

mkdir -p "$out"
stage=$(mktemp -d "$out/FolderFox.XXXXXXXX")
app="$stage/image/FolderFox.app"
macos="$app/Contents/MacOS"
resources="$app/Contents/Resources"
icons="$stage/FolderFox.iconset"
artifacts="$stage/artifacts"
mkdir -p "$macos" "$resources" "$icons" "$artifacts"

for name in folderfox folderfox-look folderfox-preview-worker; do
    exe="$bin/$name"
    [[ -f $exe && -x $exe ]] || fail "Missing executable: $exe"
    [[ $(xcrun lipo -archs "$exe") == arm64 ]] || fail "Expected an arm64 Mach-O: $exe"
    build=$(xcrun vtool -show-build "$exe")
    grep -Eq 'platform[[:space:]]+MACOS$' <<<"$build" || fail "Not a macOS executable: $exe"
    minos=$(awk '$1 == "minos" {print $2; exit}' <<<"$build")
    [[ $minos == "$minimum" || $minos == "$minimum.0" ]] ||
        fail "$name has deployment target $minos, expected $minimum. Rebuild with MACOSX_DEPLOYMENT_TARGET set."
    # This first bundle ships no third-party dynamic libraries.
    deps=$(xcrun otool -L "$exe")
    if ! awk 'NR > 1 && $1 !~ /^\/(System\/Library|usr\/lib)\// {print; bad=1} END {exit bad}' <<<"$deps"; then
        fail "Unbundled dynamic library in $name"
    fi
    install -m 755 "$exe" "$macos/$name"
done

sed -e "s/@VERSION@/$version/g" -e "s/@MIN_MACOS@/$minimum/g" \
    "$root/packaging/macos/Info.plist.in" > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"
install -m 644 "$root/LICENSE" "$resources/LICENSE"
for size in 16 32 128 256 512; do
    for scale in 1 2; do
        pixels=$((size * scale))
        suffix=""
        if [[ $scale == 2 ]]; then suffix="@2x"; fi
        sips -z "$pixels" "$pixels" "$root/docs/brand/folderfox-512.png" \
            --out "$icons/icon_${size}x${size}${suffix}.png" >/dev/null
    done
done
iconutil -c icns "$icons" -o "$resources/FolderFox.icns"

# Sign nested code explicitly. The outer signature seals the main executable,
# the helpers, the plist and the resources.
for helper in folderfox-look folderfox-preview-worker; do
    codesign --force --sign - --timestamp=none "$macos/$helper"
done
codesign --force --sign - --timestamp=none "$app"
codesign --verify --deep --strict --verbose=2 "$app"
# Exercise dyld without opening a GUI or using the caller's configuration.
FOLDERFOX_CONFIG_DIR="$stage/smoke-config" "$macos/folderfox" --verify-update
"$macos/folderfox-preview-worker" </dev/null

base="FolderFox-$version-macos-arm64-adhoc"
ditto -c -k --sequesterRsrc --keepParent "$app" "$artifacts/$base.zip"
ln -s /Applications "$stage/image/Applications"
# hdiutil's automatic sizing can exhaust the mounted volume during the copy.
image_kib=$(du -sk "$stage/image" | awk '{print $1}')
[[ $image_kib =~ ^[0-9]+$ && $image_kib != 0 ]] || fail "Could not measure the DMG contents."
image_mib=$(( (image_kib * 5 + 4095) / 4096 + 128 ))
printf 'DMG contents: %s KiB, volume: %s MiB\n' "$image_kib" "$image_mib"
hdiutil create -volname FolderFox -size "${image_mib}m" -srcfolder "$stage/image" -format UDZO "$artifacts/$base.dmg"
hdiutil verify "$artifacts/$base.dmg"
(
    cd "$artifacts"
    shasum -a 256 "$base.zip" "$base.dmg" > SHA256SUMS
    shasum -a 256 -c SHA256SUMS
)
printf 'Ad-hoc test bundle: %s\nArtifacts: %s\n' "$app" "$artifacts"
if [[ -n ${GITHUB_OUTPUT:-} ]]; then
    printf 'artifacts=%s\n' "$artifacts" >> "$GITHUB_OUTPUT"
fi
