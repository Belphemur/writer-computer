# Writer's self-hosted server image (SPECs/server-mode-spec.md §5.1): the release
# `writer-desktop` binary plus the explicit runtime libraries it links, no build toolchain.
# The image starts as root with `entrypoint.sh` as its only root step (no USER directive):
# the entrypoint fixes /data ownership and execs `writer serve` as writer-host (uid 1001,
# primary group writer-agent gid 1000) with only CAP_SETUID+CAP_SETGID.
#
# Two stages: `runtime` is everything but Writer's own files, so CI can build and check it on a
# pull request that has no Linux binary (the `server-image` job of ci.yml).
FROM ubuntu:26.04 AS runtime

ENV DEBIAN_FRONTEND=noninteractive

# Runtime libraries for writer-desktop (WebKitGTK/GTK and their direct dependencies, verified
# against the binary's ldd output), CA certificates, git + git-lfs for the vault, the OpenSSH
# client for a Git remote over SSH, bubblewrap for the agent sandbox, tzdata for the zone the
# desktop passes in TZ (an unknown name means UTC) with tzdata-legacy for the older names a
# computer may still have (US/Eastern, America/Montreal: Ubuntu keeps them apart since 24.04),
# and util-linux for setpriv in the entrypoint. No python3 here: the image has one Python, uv's (below).
#
# The source label links the package to this repository on GHCR: without it the first
# push of `ghcr.io/belphemur/writer-server` creates an unlinked package and the
# repository-scoped GITHUB_TOKEN is denied on the manifest PUT.
LABEL org.opencontainers.image.source=https://github.com/Belphemur/writer-computer
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        curl \
        git \
        git-lfs \
        openssh-client \
        bubblewrap \
        libwebkit2gtk-4.1-0 \
        libgtk-3-0t64 \
        libsoup-3.0-0 \
        libayatana-appindicator3-1 \
        librsvg2-2 \
        libxdo3 \
        libssl3t64 \
        libcap2-bin \
        tzdata \
        tzdata-legacy \
        util-linux \
    && rm -rf /var/lib/apt/lists/* \
    # setuid root, and only for host-based authentication, which nothing here uses
    && chmod u-s /usr/lib/openssh/ssh-keysign \
    # systemd's ssh settings turn host key checking off for its own kinds of host (`vsock/…`)
    && rm -f /etc/ssh/ssh_config.d/20-systemd-ssh-proxy.conf

# uv and its Python (ADR 2026-12-30-carry-uv-and-a-uv-managed-python-in-the-server-image). uv's
# version is the one pin: each uv release carries its own list of CPython builds, so Renovate's
# update of this line moves both, and an unchanged line gives the same Python in every build.
COPY --from=ghcr.io/astral-sh/uv:0.14.0@sha256:63f073253f2826c7776cfd6072c08003422c4ada0ed87c7edc734ad2358f2c7f /uv /uvx /usr/local/bin/

# Under /usr, which both sandboxes already show read-only to a script. Root's, so neither the host
# nor the agent changes it. `uv tool install` puts its programs in the agent's own folder on PATH.
ENV UV_PYTHON_INSTALL_DIR=/usr/local/share/uv/python \
    UV_TOOL_BIN_DIR=/data/agents/bin \
    UV_TLS_CA_STORE=system

# With no version uv installs its newest stable CPython. The lock file it leaves is writable by
# everyone, so it goes.
RUN UV_PYTHON_BIN_DIR=/usr/local/bin uv python install --default --compile-bytecode --no-cache \
    && rm -rf "$UV_PYTHON_INSTALL_DIR/.lock" "$UV_PYTHON_INSTALL_DIR/.temp" \
    && chmod -R u=rwX,go=rX "$UV_PYTHON_INSTALL_DIR"

# Set after the install above, which it would refuse: one Python, never a second one at run time.
ENV UV_PYTHON_DOWNLOADS=never

RUN { userdel -r "$(id -nu 1000)" 2>/dev/null || true; } \
    && { groupdel "$(getent group 1000 | cut -d: -f1)" 2>/dev/null || true; } \
    && groupadd --gid 1000 writer-agent \
    && useradd --uid 1000 --gid 1000 --no-create-home --home-dir /data/agents/home --shell /usr/sbin/nologin writer-agent \
    && useradd --uid 1001 --gid 1000 --no-create-home --home-dir /data/writer --shell /usr/sbin/nologin writer-host \
    && mkdir -p /data /data/writer /data/vault /data/agents \
    && chown root:root /data \
    && chmod 0755 /data

FROM runtime

COPY writer-desktop /usr/local/bin/writer-desktop
COPY entrypoint.sh /usr/local/bin/entrypoint.sh

RUN chmod 0755 /usr/local/bin/writer-desktop /usr/local/bin/entrypoint.sh \
    && ln -s writer-desktop /usr/local/bin/writer

# No USER: the container starts as root so the entrypoint can fix ownership and set caps.
VOLUME ["/data", "/data/vault"]
EXPOSE 8443

HEALTHCHECK --interval=30s --timeout=5s CMD writer serve health --data-dir /data/writer

ENTRYPOINT ["/usr/local/bin/entrypoint.sh"]
