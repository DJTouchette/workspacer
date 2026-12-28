#!/bin/sh
# Install Workspacer Native from this unpacked archive into PREFIX
# (default ~/.local). Records every file it writes so uninstall.sh removes
# exactly those and nothing a person put there.
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
prefix=${PREFIX:-$HOME/.local}
lib=$prefix/lib/workspacer-native
manifest=$lib/installed-files

[ -x "$here/lib/workspacer-native/wks-native" ] || {
    echo "install.sh must run from the unpacked archive" >&2
    exit 1
}

put() { # put <mode> <source> <destination>
    mkdir -p "$(dirname -- "$3")"
    install -m "$1" "$2" "$3"
    printf '%s\n' "$3" >>"$manifest.new"
}

mkdir -p "$lib"
: >"$manifest.new"
put 755 "$here/lib/workspacer-native/wks-native" "$lib/wks-native"
if [ -x "$here/lib/workspacer-native/wks-shim" ]; then
    put 755 "$here/lib/workspacer-native/wks-shim" "$lib/wks-shim"
fi
put 644 "$here/lib/workspacer-native/build-stamp.json" "$lib/build-stamp.json"
for tool in workspacer wks-tui; do
    put 755 "$here/lib/workspacer-native/$tool" "$lib/$tool"
done
put 755 "$here/uninstall.sh" "$lib/uninstall.sh"
put 644 "$here/README.txt" "$prefix/share/doc/workspacer-native/README.txt"
for license in "$here"/share/licenses/workspacer-native/*; do
    put 644 "$license" "$prefix/share/licenses/workspacer-native/$(basename -- "$license")"
done
put 644 "$here/share/icons/hicolor/scalable/apps/workspacer-native.svg" \
    "$prefix/share/icons/hicolor/scalable/apps/workspacer-native.svg"

for completion in bash-completion/completions/workspacer bash-completion/completions/wks-tui \
    zsh/site-functions/_workspacer zsh/site-functions/_wks-tui \
    fish/vendor_completions.d/workspacer.fish fish/vendor_completions.d/wks-tui.fish; do
    put 644 "$here/share/$completion" "$prefix/share/$completion"
done

# The launcher names the installed binary by full path: ~/.local/bin is not
# on every desktop session's PATH.
desktop=$prefix/share/applications/workspacer-native.desktop
mkdir -p "$(dirname -- "$desktop")"
sed "s|^Exec=wks-native|Exec=\"$lib/wks-native\"|" \
    "$here/share/applications/workspacer-native.desktop" >"$desktop"
chmod 644 "$desktop"
printf '%s\n' "$desktop" >>"$manifest.new"

mkdir -p "$prefix/bin"
link() { # link <name> <file in lib>
    ln -sf "$lib/$2" "$prefix/bin/$1"
    printf '%s\n' "$prefix/bin/$1" >>"$manifest.new"
}
link wks-native wks-native
link wks-native-uninstall uninstall.sh
# A command somebody else put there (`workspacer install-cli` from the server
# download, say) stays theirs.
for tool in workspacer wks-tui; do
    there=$prefix/bin/$tool
    if [ -e "$there" ] && [ "$(readlink -f -- "$there")" != "$(readlink -f -- "$lib/$tool")" ]; then
        echo "Note: left $there as it is; this version's is $lib/$tool"
    else
        link "$tool" "$tool"
    fi
done

mv "$manifest.new" "$manifest"
command -v update-desktop-database >/dev/null 2>&1 &&
    update-desktop-database "$prefix/share/applications" >/dev/null 2>&1 || true

echo "Installed Workspacer Native to $prefix"
case ":$PATH:" in
*":$prefix/bin:"*) echo "Start it from your launcher, or run wks-native --local" ;;
*) echo "Note: $prefix/bin is not on your PATH; start Workspacer Native from your launcher, or run $prefix/bin/wks-native --local" ;;
esac
