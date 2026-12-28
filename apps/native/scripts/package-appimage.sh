#!/usr/bin/env bash
# Package the Linux archive as an AppImage. Usage:
#   package-appimage.sh [--version V] [--tool PATH] [--runtime PATH]
#
# The AppImage is made from the archive package-linux.sh wrote, not from a
# fresh build: the same wks-native, wks-shim, workspacer, wks-tui, build-stamp.json, launcher,
# icon and licences, so run package-linux.sh first. Output, beside the
# archive in apps/native/target/package/:
#   Workspacer-<version>-linux-<arch>.AppImage and its .sha256
#
# appimagetool and the AppImage runtime are pinned below by version and
# SHA-256 and downloaded once into target/appimage-tools/; a download that
# does not match is refused. --tool / --runtime (or APPIMAGETOOL /
# APPIMAGE_RUNTIME) use local copies instead, still checked against the pins.
# The runtime is the static type 2 runtime, so the AppImage needs no libfuse2
# on the machine that runs it. No update information is embedded: the app's
# own update check owns updates (see apps/native/README.md).
set -euo pipefail
native=$(cd -- "$(dirname -- "$0")/.." && pwd)
root=$(cd -- "$native/../.." && pwd)
version=
tool=${APPIMAGETOOL:-}
runtime=${APPIMAGE_RUNTIME:-}
while [ $# -gt 0 ]; do
    case "$1" in
    --version) version=$2; shift ;;
    --tool) tool=$2; shift ;;
    --runtime) runtime=$2; shift ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
    shift
done
if [ -z "$version" ]; then
    version=$(tr -d '[:space:]' <"$root/VERSION")
fi
[ -n "$version" ] || { echo "could not read the release version" >&2; exit 1; }

# Pins. Bump the version and both checksums together, from the files on
# https://github.com/AppImage/appimagetool/releases and
# https://github.com/AppImage/type2-runtime/releases.
appimagetool_version=1.9.1
runtime_version=20251108
case "$(uname -m)" in
x86_64)
    arch=x64 appimage_arch=x86_64
    tool_sha256=ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0
    runtime_sha256=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d
    ;;
aarch64)
    arch=arm64 appimage_arch=aarch64
    tool_sha256=f0837e7448a0c1e4e650a93bb3e85802546e60654ef287576f46c71c126a9158
    runtime_sha256=00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444
    ;;
*) echo "unsupported architecture: $(uname -m)" >&2; exit 1 ;;
esac

out=$native/target/package
base=workspacer-$version-linux-$arch
archive=$out/$base.tar.gz
[ -f "$archive" ] || { echo "missing $archive (run package-linux.sh first)" >&2; exit 1; }
(cd "$out" && sha256sum --quiet -c "$base.tar.gz.sha256")

# verified <file> <sha256>: the file exists and has exactly that checksum.
verified() {
    [ -f "$1" ] && [ "$(sha256sum "$1" | cut -d' ' -f1)" = "$2" ]
}
# pinned <url> <sha256> <cached file>: download once, refuse any other bytes.
pinned() {
    if ! verified "$3" "$2"; then
        mkdir -p "$(dirname -- "$3")"
        curl -fsSL --retry 3 -o "$3.part" "$1"
        verified "$3.part" "$2" || {
            rm -f "$3.part"
            echo "checksum mismatch for $1" >&2
            exit 1
        }
        mv "$3.part" "$3"
    fi
    chmod 755 "$3"
}
cache=$native/target/appimage-tools
if [ -z "$tool" ]; then
    tool=$cache/appimagetool-$appimagetool_version-$appimage_arch.AppImage
    pinned "https://github.com/AppImage/appimagetool/releases/download/$appimagetool_version/appimagetool-$appimage_arch.AppImage" \
        "$tool_sha256" "$tool"
fi
if [ -z "$runtime" ]; then
    runtime=$cache/runtime-$runtime_version-$appimage_arch
    pinned "https://github.com/AppImage/type2-runtime/releases/download/$runtime_version/runtime-$appimage_arch" \
        "$runtime_sha256" "$runtime"
fi
verified "$tool" "$tool_sha256" || { echo "$tool is not appimagetool $appimagetool_version" >&2; exit 1; }
verified "$runtime" "$runtime_sha256" || { echo "$runtime is not runtime $runtime_version" >&2; exit 1; }
# A local --tool copy is checked, not modified: it must already be executable.
# (The runtime is only read by appimagetool, so it needs no execute bit.)
[ -x "$tool" ] || { echo "$tool is not executable (chmod +x it)" >&2; exit 1; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
tar -xzf "$archive" -C "$work"
src=$work/$base
appdir=$work/Workspacer.AppDir
mkdir -p "$appdir/usr/lib/workspacer-native"
cp -a "$src/lib/workspacer-native/." "$appdir/usr/lib/workspacer-native/"
cp -a "$src/share" "$appdir/usr/"
install -m 755 "$native/packaging/linux/AppRun" "$appdir/AppRun"
# appimagetool wants the launcher and its icon at the AppDir root.
install -m 644 "$src/share/applications/workspacer-native.desktop" "$appdir/"
install -m 644 "$src/share/icons/hicolor/scalable/apps/workspacer-native.svg" "$appdir/"
ln -s workspacer-native.svg "$appdir/.DirIcon"

name=Workspacer-$version-linux-$arch.AppImage
rm -f "$out/$name" "$out/$name.sha256"
# The tool is itself an AppImage: extract-and-run needs no FUSE on the build
# machine. The commit time keeps the squashfs timestamps reproducible.
SOURCE_DATE_EPOCH=$(git -C "$root" log -1 --format=%ct 2>/dev/null || date +%s) \
    APPIMAGE_EXTRACT_AND_RUN=1 ARCH=$appimage_arch \
    "$tool" --no-appstream --runtime-file "$runtime" "$appdir" "$out/$name"
chmod 755 "$out/$name"
(cd "$out" && sha256sum "$name" >"$name.sha256")
echo "$out/$name"
