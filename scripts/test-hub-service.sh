#!/usr/bin/env bash
# Take `workspacer service` through its life under this machine's real service
# manager, for the user running this. It needs that user to have never used the
# app: it makes the app's data folder and deletes it again.
#   test-hub-service.sh <workspacer>
# With no `claude` on the machine it puts a stand-in in ~/.local/bin, which it
# deletes again, and follows an agent through all of it. A login shell must have
# that folder on its PATH; without it the agent part is skipped, which fails if
# REQUIRE_AGENT is set.
# On Linux the user's systemd must run (`loginctl enable-linger` starts it).
set -euo pipefail
workspacer=$1
here=$(cd -- "$(dirname -- "$0")/.." && pwd)/services/hub-rs/tests/fixtures
case "$(uname -s)" in
Linux)
    data=${XDG_DATA_HOME:-$HOME/.local/share}/"Workspacer Native"
    export XDG_RUNTIME_DIR=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
    unit=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/workspacer-hub.service
    ;;
Darwin)
    data=$HOME/Library/"Application Support/Workspacer Native"
    unit=$HOME/Library/LaunchAgents/dev.workspacer.hub.plist
    ;;
esac
if [ -e "$data" ] || [ -e "$unit" ]; then
    echo "This user has used Workspacer; not touching $data" >&2
    exit 1
fi
field() { # field <name>: of `service status --json`
    "$workspacer" --json service status | python3 -c 'import json,sys; print(json.load(sys.stdin)[sys.argv[1]])' "$1"
}
answers() {
    "$workspacer" --config-dir "$data/config" --hub "$(field busUrl)" status >/dev/null
}
fake=
# The agent works on one turn the whole time: `hang` never ends it.
fake_agent() {
    shell=${SHELL:-/bin/sh}
    [ ! -e "$HOME/.local/bin/claude" ] || return 0
    mkdir -p "$HOME/.local/bin"
    { echo "#!$(command -v python3)"; cat "$here/fake_claude_cli_session.py"; } >"$HOME/.local/bin/claude"
    chmod 755 "$HOME/.local/bin/claude"
    fake=$HOME/.local/bin/claude
    [ "$("$shell" -ilc 'command -v claude' 2>/dev/null </dev/null | tail -1)" = "$fake" ]
}
# Its own process, not the shim's, which names it too.
agent() { pgrep -if "python[^ ]* $HOME/.local/bin/claude" | head -1; }
state() { "$workspacer" --json ps --all | python3 -c 'import json,sys; print(json.load(sys.stdin)[0]["state"])'; }
same_agent() { # the agent still works, in the process it began in
    if [ "$(agent)" != "$began" ]; then
        echo "the agent was $began and is now: $(agent)"
        return 1
    fi
    for _ in $(seq 30); do
        if [ "$(state)" = working ]; then return 0; fi
        sleep 1
    done
    "$workspacer" ps --all
    return 1
}
finish() {
    code=$?
    if [ "$code" != 0 ]; then
        "$workspacer" service status || true
        journalctl --user -u workspacer-hub -n 40 --no-pager 2>/dev/null || cat "$data/logs/service.log" || true
    fi
    "$workspacer" service remove --force >/dev/null 2>&1 || true
    rm -rf "$data"
    [ -z "$fake" ] || rm -f "$fake"
    exit "$code"
}
trap finish EXIT

echo "== refused before the app was ever used"
if "$workspacer" service install; then exit 1; fi
test ! -e "$unit"

echo "== install"
mkdir -p "$data/config"
head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n' >"$data/config/remote-token"
chmod 600 "$data/config/remote-token"
"$workspacer" service install
test -f "$unit"
answers
test "$(field running)" = True
"$workspacer" service status
# The one hub, found with nothing named.
"$workspacer" ps

echo "== a second install changes nothing"
"$workspacer" service install
answers

began=
if fake_agent; then
    echo "== an agent"
    "$workspacer" run --cwd "$HOME" "hang on" </dev/null
    for _ in $(seq 30); do
        if [ "$(state)" = working ]; then break; fi
        sleep 1
    done
    began=$(agent)
    test -n "$began"
    same_agent
    if "$workspacer" service stop; then echo "stopped a working agent"; exit 1; fi
else
    echo "== no agent: this user's login shell does not have ~/.local/bin on its PATH"
    [ -z "${REQUIRE_AGENT:-}" ]
fi

echo "== started again after a crash"
first=$(field pid)
kill -9 "$first"
for _ in $(seq 60); do
    now=$(field pid || true)
    if [ "$now" != None ] && [ -n "$now" ] && [ "$now" != "$first" ]; then break; fi
    sleep 1
done
test "$(field pid)" != "$first"
answers
[ -z "$began" ] || same_agent

echo "== installed again, as an update of the unit"
before=$(field pid)
"$workspacer" service install
test "$(field pid)" != "$before"
answers
[ -z "$began" ] || same_agent

echo "== restart"
before=$(field pid)
"$workspacer" service restart
test "$(field pid)" != "$before"
answers
[ -z "$began" ] || same_agent

echo "== stop stays stopped, start"
"$workspacer" service stop --force
sleep 5
if [ -n "$began" ] && [ -n "$(agent)" ]; then echo "the agent is still there"; exit 1; fi
test "$(field running)" = False
"$workspacer" service start
answers
if [ -n "$began" ]; then "$workspacer" ps --all; test "$(state)" != working; fi

echo "== remove"
"$workspacer" service remove
test ! -e "$unit"
test "$(field installed)" = False
echo "The service was set up, crashed, restarted, stopped, started and removed"
