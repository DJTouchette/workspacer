#!/bin/sh
# Remove what install.sh wrote, by its own list. Sessions, settings and logs
# (under your data and config directories) are not touched.
set -eu
self=$(readlink -f -- "$0")
lib=$(dirname -- "$self")
manifest=$lib/installed-files
[ -f "$manifest" ] || {
    echo "No install record at $manifest; nothing removed." >&2
    exit 1
}
# The hub as a service (`workspacer service`) would start a program that is gone.
unit=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/workspacer-hub.service
if grep -qsF "\"$lib/workspacer\"" "$unit"; then
    "$lib/workspacer" service remove --force ||
        echo "The service was not removed: $unit" >&2
fi
while IFS= read -r path; do
    [ -n "$path" ] || continue
    # A command somebody else put there since stays theirs.
    case $path in
    */bin/workspacer | */bin/wks-tui)
        [ "$(readlink -m -- "$path")" = "$lib/$(basename -- "$path")" ] || continue
        ;;
    esac
    rm -f -- "$path"
    # Leave any directory that still holds something else.
    rmdir -p -- "$(dirname -- "$path")" 2>/dev/null || true
done <"$manifest"
rm -f -- "$manifest"
# Links made since, by `workspacer install-cli`.
for tool in workspacer wks-tui; do
    link=$(dirname -- "$(dirname -- "$lib")")/bin/$tool
    if [ -L "$link" ] && [ "$(readlink -m -- "$link")" = "$lib/$tool" ]; then
        rm -f -- "$link"
    fi
done
# What in-app updates leave beside the install: the version kept for a
# rollback, a prepared update, and copies that could not be deleted.
parent=$(dirname -- "$lib")
name=$(basename -- "$lib")
for leftover in "$parent/.$name.previous" "$parent/.$name.staged" "$parent/.$name".stale-*; do
    [ -e "$leftover" ] || [ -L "$leftover" ] || continue
    chmod -R u+w -- "$leftover" 2>/dev/null || true
    rm -rf -- "$leftover"
done
rmdir -p -- "$lib" 2>/dev/null || true
rmdir -p -- "$parent" 2>/dev/null || true
echo "Removed Workspacer Native. Your sessions and settings were kept."
