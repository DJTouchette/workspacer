# syntax=docker/dockerfile:1
# Workspacer remote host for Railway: one container running the Rust backend
# (hub + embedded claudemon engine) and the agent CLIs it launches.
# Build context: the repository root. See deploy/railway/README.md.
ARG RUST_IMAGE=rust:1-trixie
ARG NODE_IMAGE=node:22-trixie-slim

FROM ${RUST_IMAGE} AS rustbuild
WORKDIR /src
COPY services/hub-rs/ services/hub-rs/
COPY services/claudemon/ services/claudemon/
COPY crates/workspacer-kernel/ crates/workspacer-kernel/
COPY crates/workspacer-shim/ crates/workspacer-shim/
COPY contracts/ contracts/
COPY VERSION VERSION
COPY vendor/portable-pty/ vendor/portable-pty/
# No cache mounts: Railway's builder only accepts ids prefixed with the
# service id (s/<service-id>-...), which can't be committed here.
RUN CARGO_TARGET_DIR=/build/target cargo build --locked --release \
      --manifest-path services/hub-rs/Cargo.toml --bin workspacer-rust && \
    CARGO_TARGET_DIR=/build/target cargo build --locked --release \
      --manifest-path services/claudemon/Cargo.toml --bin claudemon && \
    mkdir -p /out && cp /build/target/release/workspacer-rust /build/target/release/claudemon /out/
ARG RAILWAY_GIT_COMMIT_SHA
ARG TARGETARCH
COPY scripts/write-build-stamp.sh /usr/local/bin/write-build-stamp.sh
RUN case "${TARGETARCH:-amd64}" in amd64) p=linux-x64 ;; arm64) p=linux-arm64 ;; *) p="linux-${TARGETARCH}" ;; esac && \
    WKS_STAMP_COMPONENT=railway-host WKS_STAMP_INSTALL=source \
    WKS_STAMP_VERSION="$(tr -d '[:space:]' < /src/VERSION)" \
    WKS_STAMP_COMMIT="${RAILWAY_GIT_COMMIT_SHA:-unknown}" WKS_STAMP_PLATFORM="$p" \
    bash /usr/local/bin/write-build-stamp.sh /out/build-stamp

# Debian trixie with Node 22 (Claude Code's runtime). Toolchains go under
# /usr/local and /opt, never under HOME, so the volume mounted at /data can't
# hide them.
FROM ${NODE_IMAGE} AS runtime
ARG TARGETARCH
# Empty = the newest stable release at build time.
ARG GO_VERSION=
ARG DOTNET_CHANNEL=10.0
ARG CLAUDE_CODE_VERSION=latest
ARG BUN_VERSION=latest
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates curl git gh openssh-client tini procps iproute2 jq \
      ripgrep less unzip xz-utils rsync build-essential pkg-config \
      libicu76 libssl3t64 zlib1g && \
    rm -rf /var/lib/apt/lists/*

# Go, checked against the sha256 go.dev publishes for the file.
RUN arch="${TARGETARCH:-amd64}" && \
    curl -fsSL 'https://go.dev/dl/?mode=json&include=all' -o /tmp/go.json && \
    v="go${GO_VERSION:-$(jq -r '[.[] | select(.stable)][0].version' /tmp/go.json | sed 's/^go//')}" && \
    f="${v}.linux-${arch}.tar.gz" && \
    sum="$(jq -r --arg f "$f" '.[].files[] | select(.filename == $f) | .sha256' /tmp/go.json)" && \
    test -n "$sum" && \
    curl -fsSL "https://go.dev/dl/${f}" -o /tmp/go.tgz && \
    echo "${sum}  /tmp/go.tgz" | sha256sum -c - && \
    tar -C /usr/local -xzf /tmp/go.tgz && rm /tmp/go.tgz /tmp/go.json && \
    /usr/local/go/bin/go version

# .NET SDK (C# builds)
RUN curl -fsSL https://dot.net/v1/dotnet-install.sh -o /tmp/dotnet-install.sh && \
    bash /tmp/dotnet-install.sh --channel "${DOTNET_CHANNEL}" --install-dir /usr/share/dotnet && \
    ln -s /usr/share/dotnet/dotnet /usr/local/bin/dotnet && rm /tmp/dotnet-install.sh && \
    DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1 dotnet --info >/dev/null

# Bun and Claude Code
RUN npm install -g "bun@${BUN_VERSION}" "@anthropic-ai/claude-code@${CLAUDE_CODE_VERSION}" && \
    bun --version && claude --version && npm cache clean --force && rm -rf /root/.npm

COPY --from=rustbuild /out/workspacer-rust /out/claudemon /usr/local/bin/
COPY --from=rustbuild /out/build-stamp /usr/local/share/workspacer/build-stamp
COPY plugins/examples/ /usr/local/share/workspacer/examples/
RUN ln -s workspacer-rust /usr/local/bin/workspacer && \
    groupadd -g 10001 wks && \
    useradd -u 10001 -g 10001 --no-create-home --no-log-init --home-dir /data/home --shell /bin/bash wks
COPY --chmod=0755 deploy/railway/entrypoint.sh /usr/local/lib/wks/entrypoint.sh

ENV PATH="/usr/local/go/bin:/usr/share/dotnet:/usr/local/bin:/usr/local/sbin:/usr/sbin:/usr/bin:/sbin:/bin" \
    DOTNET_ROOT=/usr/share/dotnet
# Claude Code: no updates, telemetry, error reports, feedback, release notes
# or feature flags; and no marketplace auto-install (not covered by the
# first). Remote Control and other flag-gated features won't work.
ENV CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 \
    CLAUDE_CODE_DISABLE_OFFICIAL_MARKETPLACE_AUTOINSTALL=1 \
    DISABLE_AUTOUPDATER=1
# Toolchains: nothing phones home on its own.
ENV DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1 DOTNET_SKIP_FIRST_TIME_EXPERIENCE=1 \
    DOTNET_GENERATE_ASPNET_CERTIFICATE=false \
    GOTOOLCHAIN=local GOTELEMETRY=off \
    DO_NOT_TRACK=1 NEXT_TELEMETRY_DISABLED=1
# The one Railway-specific switch: server mode (quiesce when idle so
# Serverless can sleep; pause quiet sessions). Tunables live in config.yaml
# `server:` or as WKS_* variables; see deploy/railway/README.md.
# The container runs nothing else, so a sleep may stop any agent left in it.
ENV WKS_SERVER_MODE=1 WKS_DEDICATED_HOST=1 PORT=7895

EXPOSE 7895
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/lib/wks/entrypoint.sh"]
