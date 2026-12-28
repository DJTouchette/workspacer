#!/usr/bin/env bash
# Build packaging/aur/workspacer-bin with makepkg from this machine's Linux
# archive (apps/native/target/package/, see package-linux.sh), install it with
# pacman in an Arch container, start what it installs and remove it again.
# Needs Docker and an x86_64 machine. Nothing is published.
set -euo pipefail
root=$(cd -- "$(dirname -- "$0")/.." && pwd)
version=$(tr -d '[:space:]' <"$root/VERSION")
archive=workspacer-$version-linux-x64.tar.gz
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
sum=$(sha256sum "$root/apps/native/target/package/$archive" | cut -d' ' -f1)
# The other architecture's checksum is never looked at here.
"$root/scripts/aur-update.py" --version "$version" --out "$work" \
    --sha256-x86_64 "$sum" --sha256-aarch64 "$(printf '0%.0s' {1..64})"
# makepkg takes a source that is already beside the PKGBUILD over a download.
cp "$root/apps/native/target/package/$archive" "$work/"
chmod -R a+rX "$work"
docker run --rm -i -v "$work:/pkg:ro" -e VERSION="$version" archlinux:base-devel bash -euo pipefail <<'ARCH'
useradd -m builder
cp /pkg/PKGBUILD /pkg/*.tar.gz /home/builder/
chown -R builder /home/builder
# Its dependencies are the desktop's (Vulkan, Wayland): the command line
# tools must start without them.
su builder -c 'cd ~ && makepkg --nodeps --nocheck'
pacman -U --noconfirm --nodeps --nodeps /home/builder/workspacer-bin-"$VERSION"-1-x86_64.pkg.tar.*
# Every file is world-readable, and nothing is left dangling.
test -z "$(pacman -Qlq workspacer-bin | xargs -d '\n' -I{} find {} -maxdepth 0 ! -perm -444)"
test -z "$(pacman -Qlq workspacer-bin | xargs -d '\n' -I{} find {} -maxdepth 0 -xtype l)"
su builder -c 'set -euo pipefail
    cd ~
    test "$(workspacer --version)" = "workspacer '"$VERSION"'"
    wks-tui --help | grep -q "Terminal client"
    /usr/lib/workspacer-native/wks-shim --help >/dev/null 2>&1 || test $? -ne 127
    # A hub of its own, found by the next command and stopped again.
    workspacer serve --detach
    workspacer status
    workspacer ps
    workspacer shutdown'
test "$(readlink -f /usr/bin/wks-native)" = /usr/lib/workspacer-native/wks-native
pacman -R --noconfirm workspacer-bin
test ! -e /usr/bin/workspacer
test ! -e /usr/lib/workspacer-native
ARCH
echo "AUR package $version: built, installed, started and removed"
