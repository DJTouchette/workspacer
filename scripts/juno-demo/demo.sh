#!/usr/bin/env bash
# The real app with Juno and real agents, on a virtual display, to build something
# through Workspacer and take pictures of it. Linux (Debian/Ubuntu) only.
#
#   scripts/juno-demo/demo.sh setup     packages, builds, and a clone for the agents to work in
#   scripts/juno-demo/demo.sh start     the app, with its own hub (again: nothing happens)
#   scripts/juno-demo/demo.sh stop      the app and its display; chats and boards stay
#   scripts/juno-demo/demo.sh status
#   scripts/juno-demo/demo.sh check     a picture of the app and two of the phone page
#   scripts/juno-demo/demo.sh pair      pair the phone browser with the hub (Full control)
#
# Then look and act with window.py (the app) and phone.mjs (/m-next).
#
# `claude` must already be able to answer; nothing here reads or copies a sign-in.
# Everything is kept in JUNO_DEMO_HOME (~/juno-demo): the app's data, the phone's
# browser profile, the clone, logs and pictures. Delete it to start over.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
export JUNO_DEMO_HOME=${JUNO_DEMO_HOME:-$HOME/juno-demo}
export JUNO_DEMO_DISPLAY=${JUNO_DEMO_DISPLAY:-:88}
demo=$JUNO_DEMO_HOME
ports=$demo/data/config/running-ports.json
app=$root/apps/native/target/debug/wks-native
hub=$root/services/hub-rs/target/debug/workspacer-rust

fail() { echo "juno-demo: $*" >&2; exit 1; }
# A pid file names a process only while that process is still the program it was.
running() { [ -f "$demo/$1.pid" ] && [ "$(cat "/proc/$(cat "$demo/$1.pid")/comm" 2>/dev/null)" = "$2" ]; }

setup() {
  local sudo=; [ "$(id -u)" = 0 ] || sudo=sudo
  $sudo apt-get update -qq
  $sudo apt-get install -y -qq libxkbcommon-dev libxkbcommon-x11-dev libfontconfig1-dev libwayland-dev \
    libssl-dev libasound2-dev libvulkan1 mesa-vulkan-drivers xvfb xauth xdotool fonts-dejavu-core >/dev/null
  python3 -c 'import PIL' 2>/dev/null || $sudo apt-get install -y -qq python3-pil >/dev/null
  command -v claude >/dev/null || fail "missing claude"
  node -e 'require.resolve("playwright")' 2>/dev/null || fail "missing playwright"
  (cd "$root/apps/native" && cargo build --locked --bin wks-native)
  (cd "$root/services/hub-rs" && cargo build --locked --bin workspacer-rust)
  mkdir -p "$demo"/{data/config,shots,logs}
  # The agents get a clone of their own, so what they do never touches this checkout.
  if [ ! -d "$demo/workspacer/.git" ]; then
    git clone -q "$(git -C "$root" remote get-url origin)" "$demo/workspacer"
  fi
  # Only where there is none: what was set in the app since stays.
  [ -f "$demo/data/config/config.yaml" ] || cat >"$demo/data/config/config.yaml" <<YAML
projects:
  $demo/workspacer:
    label: workspacer
    favourite: true
updates:
  enabled: false
YAML
  echo "ready: $demo"
}

start() {
  [ -x "$app" ] && [ -d "$demo/data/config" ] || fail "run setup first"
  if ! running display Xvfb; then
    Xvfb "$JUNO_DEMO_DISPLAY" -screen 0 2880x1800x24 -nolisten tcp >"$demo/logs/display.log" 2>&1 &
    echo $! >"$demo/display.pid"
    sleep 1
    running display Xvfb || fail "no display: $(cat "$demo/logs/display.log")"
  fi
  if ! running app wks-native; then
    local lavapipe=/usr/share/vulkan/icd.d/lvp_icd.json vars=()
    [ -n "${VK_ICD_FILENAMES:-}" ] || [ ! -f "$lavapipe" ] || vars+=("VK_ICD_FILENAMES=$lavapipe")
    touch "$demo/starting"
    # When Claude Code runs this, the app's agents are not part of that session:
    # the same variables the background hub drops (hub-rs/src/cli/background.rs).
    env -u CLAUDECODE -u CLAUDE_CODE_CHILD_NOTES_DIR -u CLAUDE_CODE_ENTRYPOINT \
      -u CLAUDE_CODE_LAUNCHED_BY_SESSION_IDS -u CLAUDE_CODE_MESSAGING_SOCKET -u CLAUDE_CODE_MESSAGING_TOKEN \
      -u CLAUDE_CODE_SESSION_ATTENDED -u CLAUDE_CODE_SESSION_ID -u CLAUDE_EFFORT -u CLAUDE_PID -u CLAUDE_PROJECT_DIR \
      "${vars[@]}" DISPLAY="$JUNO_DEMO_DISPLAY" GPUI_X11_SCALE_FACTOR=2 WKS_NATIVE_KEEP_PATH=1 \
      setsid "$app" --rust-local-dir "$demo/data" --no-claude-hooks >"$demo/logs/app.log" 2>&1 </dev/null &
    echo $! >"$demo/app.pid"
    sleep 1
    # Written at every start, so an older one is of the run before.
    for _ in $(seq 60); do
      [ "$ports" -nt "$demo/starting" ] && break
      running app wks-native || fail "the app stopped: $(tail -5 "$demo/logs/app.log")"
      sleep 0.5
    done
  fi
  python3 "$here/window.py" fit
  status
}

# The app stops its agents and closes its database on the way out.
stop() {
  local name pid
  for name in app:wks-native display:Xvfb; do
    running "${name%:*}" "${name#*:}" || continue
    pid=$(cat "$demo/${name%:*}.pid")
    kill "$pid"
    for _ in $(seq 120); do kill -0 "$pid" 2>/dev/null || break; sleep 0.5; done
    ! kill -0 "$pid" 2>/dev/null || fail "${name%:*} ($pid) is still stopping"
  done
}

port() { python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["hub"])' "$ports"; }

status() {
  running app wks-native || { echo "not running"; return; }
  echo "app $(cat "$demo/app.pid") on $JUNO_DEMO_DISPLAY, phone page http://127.0.0.1:$(port)/m-next/"
}

# The code works once and for ten minutes; it goes to the browser, never to the screen.
pair() {
  "$hub" --config-dir "$demo/data/config" token pair --scope operator --url "http://127.0.0.1:$(port)" \
    | head -1 | node "$here/phone.mjs" pair
  touch "$demo/phone.paired"
}

case ${1:-} in
  setup | start | stop | status | pair) "$1" ;;
  check)
    python3 "$here/window.py" shot check-app
    [ -f "$demo/phone.paired" ] || pair
    node "$here/phone.mjs" shot check-phone
    ;;
  *) sed -n '2,/^set /p' "$0" | sed '$d;s/^# \{0,1\}//'; exit 2 ;;
esac
