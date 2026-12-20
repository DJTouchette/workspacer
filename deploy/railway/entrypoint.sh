#!/usr/bin/env bash
# Railway entrypoint: prepare the volume, seed the host token, then run the
# Workspacer backend (hub + engine) as the unprivileged wks user.
#
# Everything that must survive a sleep lives on the volume: HOME (so
# ~/.claude transcripts, Claude and git credentials), repos and worktrees,
# the hub's config/state and the engine's session database. Railway's sleep
# is a cold stop, so a boot always starts from the volume.
set -euo pipefail

data="${RAILWAY_VOLUME_MOUNT_PATH:-/data}"
if [ "$data" != /data ]; then
  echo "entrypoint: mount the volume at /data (found $data); the wks user's HOME is /data/home" >&2
  exit 1
fi
if ! mountpoint -q /data && [ "${WKS_ALLOW_EPHEMERAL:-}" != 1 ]; then
  echo "entrypoint: /data is not a volume. Add a Railway volume mounted at /data, or set WKS_ALLOW_EPHEMERAL=1 to run without persistence." >&2
  exit 1
fi

home=/data/home
config="$home/.config/workspacer"
token_file="$config/remote-token"
as_wks() { setpriv --reuid=10001 --regid=10001 --init-groups "$@"; }

# Second pass, as wks: everything under /data that the agents can also
# write. Root never touches those paths, so a symlink an agent plants there
# (say /data/logs -> /etc) cannot turn a reboot into a root-owned write.
if [ "${1:-}" = --prepare-volume ]; then
  umask 077
  mkdir -p "$home" "$config" "$home/.config/workspacer-hub" "$home/.local/share/claudemon" \
    "$home/.cache" /data/repos /data/logs
  # The endpoint is public and launches agents with shell access, so a host
  # token is required. Set WKS_HUB_TOKEN (a long random string, e.g.
  # `openssl rand -base64 36`) as a Railway variable; it seeds the token file
  # on first boot. After that the file on the volume is the credential.
  if [ ! -s "$token_file" ]; then
    if [ -z "${WKS_HUB_TOKEN:-}" ]; then
      echo "entrypoint: no host token. Set the WKS_HUB_TOKEN variable (32+ random characters) and redeploy." >&2
      exit 1
    fi
    if [ "${#WKS_HUB_TOKEN}" -lt 32 ]; then
      echo "entrypoint: WKS_HUB_TOKEN is too short; use at least 32 random characters." >&2
      exit 1
    fi
    rm -f "$token_file"
    printf '%s\n' "$WKS_HUB_TOKEN" > "$token_file"
    chmod 0600 "$token_file"
    echo "entrypoint: host token seeded from WKS_HUB_TOKEN"
  elif [ -n "${WKS_HUB_TOKEN:-}" ] && [ "$(tr -d '[:space:]' < "$token_file")" != "$WKS_HUB_TOKEN" ]; then
    echo "entrypoint: WKS_HUB_TOKEN differs from the token on the volume; the volume's token wins. Delete $token_file to rotate." >&2
  fi
  exit 0
fi

# As root: only the volume's root, which is the mount point itself and so
# can't be a symlink. A fresh Railway volume is owned by root.
chown -h 10001:10001 /data
if [ ! -e /data/.wks-owned ]; then
  # First boot only (no agent has run yet). -R does not follow symlinks.
  chown -R -P 10001:10001 /data
  : > /data/.wks-owned
fi
as_wks "$0" --prepare-volume
# The agents run as this user too; keep the seed out of their environment.
unset WKS_HUB_TOKEN

echo "entrypoint: build $(tr '\n' ' ' < /usr/local/share/workspacer/build-stamp 2>/dev/null || echo unknown)"

trusted="${HUB_TRUSTED_HOSTS:-${RAILWAY_PUBLIC_DOMAIN:-}}"
args=(serve --quiet --host 0.0.0.0 --hub-port "${PORT:-7895}"
  # Railway terminates TLS at its edge and forwards plain HTTP.
  --allow-insecure-remote
  --home-dir "$home" --config-dir "$config"
  --data-dir "$home/.config/workspacer-hub"
  --claudemon-db-path "$home/.local/share/claudemon/state.db"
  --examples-dir /usr/local/share/workspacer/examples)
if [ -n "$trusted" ]; then
  args+=(--trusted-host "$trusted")
fi

export HOME="$home" USER=wks LOGNAME=wks SHELL=/bin/bash
export XDG_CONFIG_HOME="$home/.config" XDG_DATA_HOME="$home/.local/share" \
  XDG_STATE_HOME="$home/.local/state" XDG_CACHE_HOME="$home/.cache"
cd /data/repos
exec setpriv --reuid=10001 --regid=10001 --init-groups /usr/local/bin/workspacer-rust "${args[@]}"
