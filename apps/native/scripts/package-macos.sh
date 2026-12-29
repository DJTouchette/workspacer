#!/usr/bin/env bash
# Package the native client for macOS as Workspacer.app inside a .dmg.
# Usage: package-macos.sh [--no-build] [--version V] [--arch arm64|x64]
#
# --arch builds for the other kind of Mac: the Intel package is made on Apple
# silicon. Without it, for this one.
#
# By default the app is ad-hoc signed, not notarized: a downloaded copy needs
# its quarantine flag cleared once (xattr -cr /Applications/Workspacer.app).
#
# Developer ID signing and notarization, from the environment (release.yml
# sets these when the Apple secrets exist; docs/macos-notarization.md):
#   WKS_MACOS_SIGN_IDENTITY   a "Developer ID Application" identity (name or
#                             SHA-1). Signs the bundle's programs and the .dmg
#                             with the hardened runtime, a secure timestamp
#                             and packaging/macos/entitlements.plist.
#   WKS_MACOS_KEYCHAIN        optional keychain holding that identity and
#                             the notary profile.
#   WKS_MACOS_NOTARY_PROFILE  a `notarytool store-credentials` profile. With
#                             it, the app and then the .dmg are notarized and
#                             stapled, and Gatekeeper must accept both.
# Launched from Finder it owns its local engine (see macos_bundle_launch in
# src/main.rs); the version is read back from build-stamp.json beside the
# binary (in Contents/Resources: codesign treats Contents/MacOS as code).
set -euo pipefail
native=$(cd -- "$(dirname -- "$0")/.." && pwd)
root=$(cd -- "$native/../.." && pwd)
build=1
version=
arch=
while [ $# -gt 0 ]; do
    case "$1" in
    --no-build) build=0 ;;
    --version) version=$2; shift ;;
    --arch) arch=$2; shift ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
    shift
done
if [ -z "$version" ]; then
    version=$(tr -d '[:space:]' <"$root/VERSION")
fi
[ -n "$version" ] || { echo "could not read the release version" >&2; exit 1; }
[ "$(uname -s)" = Darwin ] || { echo "package on macOS" >&2; exit 1; }
case "$(uname -m)" in
arm64) host=arm64 ;;
x86_64) host=x64 ;;
*) echo "unsupported architecture: $(uname -m)" >&2; exit 1 ;;
esac
arch=${arch:-$host}
case "$arch" in
arm64) triple=aarch64-apple-darwin; macho=arm64 ;;
x64) triple=x86_64-apple-darwin; macho=x86_64 ;;
*) echo "--arch takes arm64 or x64, not $arch" >&2; exit 2 ;;
esac
# Cargo puts a named target's output in a folder of its own.
target_args=()
release=release
if [ "$arch" != "$host" ]; then
    target_args=(--target "$triple")
    release=$triple/release
fi
# CFBundleShortVersionString takes digits only; the full version (with any
# -nightly stamp) stays in CFBundleVersion's companion, the build stamp.
short_version=${version%%-*}

identity=${WKS_MACOS_SIGN_IDENTITY:-}
keychain=${WKS_MACOS_KEYCHAIN:-}
notary_profile=${WKS_MACOS_NOTARY_PROFILE:-}
if [ -n "$notary_profile" ] && [ -z "$identity" ]; then
    echo "WKS_MACOS_NOTARY_PROFILE needs WKS_MACOS_SIGN_IDENTITY: only Developer ID code is notarized" >&2
    exit 1
fi
keychain_args=()
notary_args=()
if [ -n "$keychain" ]; then
    keychain_args=(--keychain "$keychain")
fi
if [ -n "$notary_profile" ]; then
    notary_args=(--keychain-profile "$notary_profile" ${keychain_args[@]+"${keychain_args[@]}"})
fi
# developer_id_sign <path>: hardened runtime, secure timestamp, entitlements.
developer_id_sign() {
    codesign --force --sign "$identity" ${keychain_args[@]+"${keychain_args[@]}"} --options runtime --timestamp \
        --entitlements "$native/packaging/macos/entitlements.plist" "$1"
}
# notarize <file>: submit, wait, and fail with Apple's log unless accepted.
notarize() {
    local result id status
    result=$(xcrun notarytool submit "$1" ${notary_args[@]+"${notary_args[@]}"} --wait --timeout 45m --output-format json) || true
    id=$(printf '%s' "$result" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("id",""))' 2>/dev/null || true)
    status=$(printf '%s' "$result" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("status",""))' 2>/dev/null || true)
    echo "notarization of $(basename -- "$1"): ${status:-no result}${id:+ ($id)}"
    if [ "$status" != Accepted ]; then
        if [ -n "$id" ]; then
            xcrun notarytool log "$id" ${notary_args[@]+"${notary_args[@]}"} >&2 || true
        fi
        return 1
    fi
}

if [ "$build" = 1 ]; then
    (cd "$native" && cargo build --locked --release ${target_args[@]+"${target_args[@]}"} --bin wks-native)
    # The agent shim (on by default; WORKSPACER_AGENT_SHIM=0 turns it off), found beside wks-native.
    cargo build --locked --release ${target_args[@]+"${target_args[@]}"} \
        --manifest-path "$root/crates/workspacer-shim/Cargo.toml"
    # The command line tools: the server's `workspacer`, and the terminal client.
    cargo build --locked --release ${target_args[@]+"${target_args[@]}"} \
        --manifest-path "$root/services/hub-rs/Cargo.toml" --bin workspacer-rust
    cargo build --locked --release ${target_args[@]+"${target_args[@]}"} \
        --manifest-path "$root/apps/tui/Cargo.toml"
fi
cli=$root/services/hub-rs/target/$release/workspacer-rust
tui=$root/apps/tui/target/$release/wks-tui
for tool in "$cli" "$tui"; do
    [ -x "$tool" ] || { echo "missing $tool (build it, or drop --no-build)" >&2; exit 1; }
done
binary=$native/target/$release/wks-native
[ -x "$binary" ] || { echo "missing $binary (build it, or drop --no-build)" >&2; exit 1; }
shim=$root/crates/workspacer-shim/target/$release/wks-shim
if [ "$build" = 1 ] && [ ! -x "$shim" ]; then
    echo "missing $shim" >&2
    exit 1
fi
for code in "$binary" "$shim" "$cli" "$tui"; do
    if [ -x "$code" ] && [ "$(lipo -archs "$code")" != "$macho" ]; then
        echo "$code is $(lipo -archs "$code"), not $macho" >&2
        exit 1
    fi
done

out=$native/target/package
name=Workspacer-$version-macos-$arch
work=$out/macos-stage
app=$work/Workspacer.app
rm -rf "$work" "$out/$name.dmg" "$out/$name.dmg.sha256"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"

install -m 755 "$binary" "$app/Contents/MacOS/wks-native"
# Each program beside the app's own is signed on its own.
add_program() { # add_program <file> <name>
    install -m 755 "$1" "$app/Contents/MacOS/$2"
    if [ -n "$identity" ]; then
        developer_id_sign "$app/Contents/MacOS/$2"
    else
        codesign --force --sign - --timestamp=none "$app/Contents/MacOS/$2"
    fi
}
if [ -x "$shim" ]; then
    # The engine runs a copy from the data folder.
    add_program "$shim" wks-shim
fi
add_program "$cli" workspacer
add_program "$tui" wks-tui
commit=$(git -C "$root" rev-parse HEAD 2>/dev/null || true)
if [ -n "$commit" ]; then commit="\"$commit\""; else commit=null; fi
cat >"$app/Contents/Resources/build-stamp.json" <<STAMP
{
  "component": "native",
  "version": "$version",
  "commit": $commit,
  "platform": "darwin-$arch",
  "backend": "rust"
}
STAMP

# Icon: every size iconutil expects, from the 1024px PNG.
iconset=$work/Workspacer.iconset
mkdir -p "$iconset"
for size in 16 32 128 256 512; do
    sips -z $size $size "$native/packaging/icons/icon.png" --out "$iconset/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    sips -z $double $double "$native/packaging/icons/icon.png" --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/Workspacer.icns"
rm -rf "$iconset"

# The hardened runtime (Developer ID builds) prompts for these on behalf of
# programs the app runs; see packaging/macos/entitlements.plist.
usage=
if [ -n "$identity" ]; then
    usage='
  <key>NSAppleEventsUsageDescription</key><string>Programs you run in Workspacer, such as coding agents, ask to control other apps.</string>
  <key>NSMicrophoneUsageDescription</key><string>Programs you run in Workspacer ask to use the microphone.</string>
  <key>NSCameraUsageDescription</key><string>Programs you run in Workspacer ask to use the camera.</string>'
fi
cat >"$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Workspacer</string>
  <key>CFBundleDisplayName</key><string>Workspacer</string>
  <key>CFBundleIdentifier</key><string>dev.workspacer.native</string>
  <key>CFBundleExecutable</key><string>wks-native</string>
  <key>CFBundleIconFile</key><string>Workspacer</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$short_version</string>
  <key>CFBundleVersion</key><string>$short_version</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key><true/>$usage
</dict>
</plist>
PLIST
plutil -lint "$app/Contents/Info.plist" >/dev/null

mkdir -p "$app/Contents/Resources/licenses"
install -m 644 "$root/LICENSE" "$native/assets/fonts/Inter-LICENSE.txt" \
    "$native/assets/fonts/JetBrainsMono-LICENSE.txt" "$app/Contents/Resources/licenses/"

if [ -n "$identity" ]; then
    developer_id_sign "$app"
else
    # Ad-hoc signature: Apple Silicon refuses to run unsigned code at all.
    codesign --force --sign - --timestamp=none "$app"
fi
codesign --verify --strict --verbose=2 "$app"

if [ -n "$notary_profile" ]; then
    # The app first, so the copy inside the .dmg carries its own ticket and
    # opens offline once it is copied out; then the .dmg itself.
    ditto -c -k --keepParent "$app" "$out/Workspacer-notarize.zip"
    notarize "$out/Workspacer-notarize.zip"
    rm -f "$out/Workspacer-notarize.zip"
    xcrun stapler staple "$app"
    xcrun stapler validate "$app"
    spctl --assess --type execute --verbose=4 "$app"
fi

ln -s /Applications "$work/Applications"
install -m 644 "$native/packaging/macos/README.txt" "$work/README.txt"
hdiutil create -volname Workspacer -srcfolder "$work" -fs HFS+ -format UDZO -ov "$out/$name.dmg" >/dev/null
if [ -n "$identity" ]; then
    codesign --force --sign "$identity" ${keychain_args[@]+"${keychain_args[@]}"} --timestamp "$out/$name.dmg"
    codesign --verify --strict --verbose=2 "$out/$name.dmg"
fi
if [ -n "$notary_profile" ]; then
    notarize "$out/$name.dmg"
    xcrun stapler staple "$out/$name.dmg"
    xcrun stapler validate "$out/$name.dmg"
    spctl --assess --type open --context context:primary-signature --verbose=4 "$out/$name.dmg"
fi
# After stapling: the checksum is of the file people download.
(cd "$out" && shasum -a 256 "$name.dmg" >"$name.dmg.sha256")
rm -rf "$work"
echo "$out/$name.dmg"
