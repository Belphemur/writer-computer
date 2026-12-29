# Writer's self-hosted server image (SPECs/server-mode-spec.md §5.1): the release
# `writer-desktop` binary plus the explicit runtime libraries it links, no build toolchain.
# The image starts as root with `entrypoint.sh` as its only root step (no USER directive):
# the entrypoint fixes /data ownership and execs `writer serve` as writer-host (uid 1001,
# primary group writer-agent gid 1000) with only CAP_SETUID+CAP_SETGID.
FROM ubuntu:26.04

ENV DEBIAN_FRONTEND=noninteractive

# Runtime libraries for writer-desktop (WebKitGTK/GTK and their direct dependencies, verified
# against the binary's ldd output), CA certificates, git + git-lfs for the vault, bubblewrap
# and python3 for the agent sandbox, tzdata for the zone the desktop passes in TZ (an unknown
# name means UTC) with tzdata-legacy for the older names a computer may still have
# (US/Eastern, America/Montreal: Ubuntu keeps them apart since 24.04), and util-linux for
# setpriv in the entrypoint.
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
        bubblewrap \
        python3 \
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
    && rm -rf /var/lib/apt/lists/*

COPY writer-desktop /usr/local/bin/writer-desktop
COPY entrypoint.sh /usr/local/bin/entrypoint.sh

RUN chmod 0755 /usr/local/bin/writer-desktop /usr/local/bin/entrypoint.sh \
    && ln -s writer-desktop /usr/local/bin/writer \
    && { userdel -r "$(id -nu 1000)" 2>/dev/null || true; } \
    && { groupdel "$(getent group 1000 | cut -d: -f1)" 2>/dev/null || true; } \
    && groupadd --gid 1000 writer-agent \
    && useradd --uid 1000 --gid 1000 --no-create-home --home-dir /data/agents/home --shell /usr/sbin/nologin writer-agent \
    && useradd --uid 1001 --gid 1000 --no-create-home --home-dir /data/writer --shell /usr/sbin/nologin writer-host \
    && mkdir -p /data /data/writer /data/vault /data/agents \
    && chown root:root /data \
    && chmod 0755 /data

# No USER: the container starts as root so the entrypoint can fix ownership and set caps.
VOLUME ["/data", "/data/vault"]
EXPOSE 8443

HEALTHCHECK --interval=30s --timeout=5s CMD writer serve health --data-dir /data/writer

ENTRYPOINT ["/usr/local/bin/entrypoint.sh"]
