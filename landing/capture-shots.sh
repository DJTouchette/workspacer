#!/usr/bin/env bash
# Retake the website's pictures in landing/shots: app-*, native-*, phone-* and social.png.
#
#   landing/capture-shots.sh                 all of them
#   landing/capture-shots.sh native-jobs     only these
#
# Every picture is the real wks-native window or the real phone page (/m-next),
# at 2x. What they show comes from a scripted hub on a private port: one made-up
# project, told in scripts/landing-shots/story.mjs. No agent is started, no
# credentials are read and no model is called.
#
# Needs: Xvfb, xdotool, cwebp, bun, python3 with Pillow, node with this repo's
# Playwright and its Chromium, and a Vulkan driver the virtual display can use
# (Mesa's lavapipe). Build the app first, or name one in WKS_NATIVE_BIN:
#
#   (cd apps/native && cargo build --locked --bin wks-native)
#
# LANDING_SHOTS_PORT picks the hub's port and WORKERS how many windows run at once.
# Phone pictures come as phone-NAME-dark and phone-NAME-light.
# Look at every picture before you commit it.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
scripts=$root/scripts/landing-shots
bin=${WKS_NATIVE_BIN:-$root/apps/native/target/debug/wks-native}
out=$root/landing/shots

fail() { echo "capture-shots: $*" >&2; exit 1; }
for tool in Xvfb xdotool cwebp bun python3 node; do
  command -v "$tool" >/dev/null || fail "missing $tool"
done
python3 -c 'import PIL' 2>/dev/null || fail "missing Pillow (python3-pil)"
(cd "$scripts" && node -e 'require.resolve("playwright")') 2>/dev/null || fail "missing playwright (npm install)"

native=() phone=()
for name in "$@"; do
  case $name in phone-*) phone+=("$name") ;; *) native+=("$name") ;; esac
done
want_native=$(( $# == 0 || ${#native[@]} > 0 ))
want_phone=$(( $# == 0 || ${#phone[@]} > 0 ))
[ "$want_native" = 0 ] || [ -x "$bin" ] || fail "build wks-native first, or set WKS_NATIVE_BIN"

# Clocks in the pictures read a little after ten in the morning at any hour.
offset=$(( $(date -u +%-H) - 10 ))
[ "$offset" -le 12 ] || offset=$(( offset - 24 ))
export TZ
TZ=Etc/GMT$(printf '%+d' "$offset")

export PORT=${LANDING_SHOTS_PORT:-7820}
lavapipe=/usr/share/vulkan/icd.d/lvp_icd.json
if [ -z "${VK_ICD_FILENAMES:-}" ] && [ -f "$lavapipe" ]; then export VK_ICD_FILENAMES=$lavapipe; fi

work=$(mktemp -d)
hub=
trap '[ -z "$hub" ] || kill "$hub" 2>/dev/null || true; rm -rf "$work"' EXIT
bun "$scripts/hub.mjs" >"$work/hub.log" 2>&1 & hub=$!
for _ in $(seq 50); do
  grep -q 'landing-shots hub on' "$work/hub.log" && break
  kill -0 "$hub" 2>/dev/null || { cat "$work/hub.log" >&2; hub=; fail "the scripted hub did not start"; }
  sleep 0.1
done

[ "$want_phone" = 0 ] || node "$scripts/phone.mjs" "$work" "${phone[@]}"
[ "$want_native" = 0 ] || python3 "$scripts/native.py" "$bin" "$work" "${native[@]}"

for png in "$work"/*.png; do
  webp=$work/$(basename "$png" .png).webp
  cwebp -quiet -q 84 -m 6 "$png" -o "$webp"
  size=$(stat -c %s "$webp")
  [ "$size" -lt 200000 ] || fail "$(basename "$webp") is $size bytes; the page wants less than 200 KB"
done
cp "$work"/*.webp "$out/"
[ ! -f "$work/app-dark.webp" ] || node "$scripts/social.mjs"
echo "capture-shots: wrote $(ls "$work"/*.webp | wc -l) pictures to landing/shots"
