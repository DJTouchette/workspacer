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
umask 077
mkdir -p "$home" "$config" "$home/.config/workspacer-hub" "$home/.local/share/claudemon" \
  "$home/.cache" /data/repos /data/logs
# A fresh Railway volume is owned by root. Fix only the top levels on every
# boot; a recursive chown over a large volume would slow every cold start.
chown 10001:10001 /data /data/repos /data/logs "$home" "$home/.config" "$home/.local" \
  "$home/.local/share" "$home/.cache" "$config" "$home/.config/workspacer-hub" \
  "$home/.local/share/claudemon"
if [ ! -f /data/.wks-owned ]; then
  chown -R 10001:10001 /data
  touch /data/.wks-owned
fi

# The endpoint is public and launches agents with shell access, so a host
# token is required. Set WKS_HUB_TOKEN (a long random string, e.g.
# `openssl rand -base64 36`) as a Railway variable; it seeds the token file
# on first boot. After that the file on the volume is the credential.
token_file="$config/remote-token"
if [ ! -s "$token_file" ]; then
  if [ -z "${WKS_HUB_TOKEN:-}" ]; then
    echo "entrypoint: no host token. Set the WKS_HUB_TOKEN variable (32+ random characters) and redeploy." >&2
    exit 1
  fi
  if [ "${#WKS_HUB_TOKEN}" -lt 32 ]; then
    echo "entrypoint: WKS_HUB_TOKEN is too short; use at least 32 random characters." >&2
    exit 1
  fi
  printf '%s\n' "$WKS_HUB_TOKEN" > "$token_file"
  chown 10001:10001 "$token_file"
  chmod 0600 "$token_file"
  echo "entrypoint: host token seeded from WKS_HUB_TOKEN"
elif [ -n "${WKS_HUB_TOKEN:-}" ] && [ "$(tr -d '[:space:]' < "$token_file")" != "$WKS_HUB_TOKEN" ]; then
  echo "entrypoint: WKS_HUB_TOKEN differs from the token on the volume; the volume's token wins. Delete $token_file to rotate." >&2
fi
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
