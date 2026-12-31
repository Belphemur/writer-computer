# Writer's self-hosted server image (SPECs/server-mode-spec.md §5.1): the release `writer-desktop`
# binary, the runtime libraries it links, and the services that keep its secrets, under s6-overlay
# with one ordinary user (ADR 2026-12-31-run-the-server-image-under-s6-overlay-with-one-user).
#
# PID 1 is s6's and root's. `rootfs/usr/local/lib/writer-server/init` is the one other root step: it
# chooses the user, gives it the mounted folders and prepares the passphrase of the secret store.
# Everything after it runs as that user, with no capability.
#
# `runtime` is everything but Writer's own binary, so CI can build and check it on a pull request that
# has none (the `server-image` job of ci.yml). The image is shipped for amd64; the arm64 pins are for
# building it on a Mac.
FROM ubuntu:26.04@sha256:a8417def3fc37c2d8cf513fe69ef871d415a45a27847779fae461c5047710edd AS base

# What is not in Ubuntu, each by version and SHA-256. s6-overlay and the bridge publish no signature,
# so these pins are the verification. Renovate moves the release files (`customManagers` in
# renovate.json5); the licences and the source link below are moved by hand, and a test asks for one
# version of each.
FROM scratch AS pinned-amd64
ADD --checksum=sha256:e6befcc96a437a3831386ecfc51808c5d3e939dc5fe3c02ae9284599e8aa2408 https://github.com/just-containers/s6-overlay/releases/download/v3.2.3.2/s6-overlay-x86_64.tar.xz /s6-arch.tar.xz
ADD --checksum=sha256:098ea280438adc187a8c0b3d44b5229a7d3a9554dce3dbd530657f8a53c16163 https://github.com/grimsteel/pass-secret-service/releases/download/v0.7.2/pass-secret-service-x86_64 /pass-secret-service

FROM scratch AS pinned-arm64
ADD --checksum=sha256:b17f17a82e7a515c682a91edaf2ffdabb73f891981b6c1fd712115693a2f8b4c https://github.com/just-containers/s6-overlay/releases/download/v3.2.3.2/s6-overlay-aarch64.tar.xz /s6-arch.tar.xz
ADD --checksum=sha256:8dd8ad8758a5aa3ba5e4de272158448e2322463dda8f4b9ff3ab74785eee34d4 https://github.com/grimsteel/pass-secret-service/releases/download/v0.7.2/pass-secret-service-aarch64 /pass-secret-service

FROM pinned-${TARGETARCH} AS pinned

FROM base AS supervisor
RUN apt-get update && apt-get install -y --no-install-recommends xz-utils
ADD --checksum=sha256:5379750ed30a84bbd2e2dd74847ba6b5bd29cd0b2e3ea2ec58049b57eb2eda12 https://github.com/just-containers/s6-overlay/releases/download/v3.2.3.2/s6-overlay-noarch.tar.xz /s6-noarch.tar.xz
COPY --from=pinned / /pinned/
# The licences: ISC for s6-overlay and s6, GPL-3.0 for the bridge, with where its source is.
ADD --checksum=sha256:7184c7d1dae02fc4a23e0d2cda2c8a107ba08fbc0158bc25f4d0f404941780db https://raw.githubusercontent.com/just-containers/s6-overlay/v3.2.3.2/COPYING /out/usr/share/doc/s6-overlay/COPYING
ADD --checksum=sha256:26bee3a3c78ae6a29c81c18832cadb1a4433cf8a786624312f11667d93fcce41 https://raw.githubusercontent.com/skarnet/s6/v2.15.1.0/COPYING /out/usr/share/doc/s6/COPYING
ADD --checksum=sha256:3972dc9744f6499f0f9b2dbf76696f2ae7ad8af9b23dde66d6af86c9dfb36986 https://raw.githubusercontent.com/grimsteel/pass-secret-service/v0.7.2/LICENSE /out/usr/share/doc/pass-secret-service/LICENSE
RUN tar -C /out -Jxpf /s6-noarch.tar.xz \
    && tar -C /out -Jxpf /pinned/s6-arch.tar.xz \
    && install -D -m 0755 /pinned/pass-secret-service /out/usr/local/bin/pass-secret-service \
    && echo 'https://github.com/grimsteel/pass-secret-service/tree/v0.7.2' > /out/usr/share/doc/pass-secret-service/SOURCE \
    && chmod -R u=rwX,go=rX /out/usr/share

FROM base AS runtime

ENV DEBIAN_FRONTEND=noninteractive

# Runtime libraries for writer-desktop (WebKitGTK/GTK and their direct dependencies, verified
# against the binary's ldd output), CA certificates, git + git-lfs for the vault, the OpenSSH
# client for a Git remote over SSH, bubblewrap for the agents' and the scripts' sandbox, tzdata for
# the zone the desktop passes in TZ (an unknown name means UTC) with tzdata-legacy for the older names
# a computer may still have (US/Eastern, America/Montreal: Ubuntu keeps them apart since 24.04),
# pass, GnuPG and D-Bus for the secret store, and util-linux for setpriv. No python3 here: the image
# has one Python, uv's (below).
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
        tzdata \
        tzdata-legacy \
        util-linux \
        pass \
        gnupg \
        gpg-agent \
        dbus-daemon \
        dbus-bin \
    && rm -rf /var/lib/apt/lists/* \
    # setuid root, and only for host-based authentication, which nothing here uses
    && chmod u-s /usr/lib/openssh/ssh-keysign \
    # systemd's ssh settings turn host key checking off for its own kinds of host (`vsock/…`)
    && rm -f /etc/ssh/ssh_config.d/20-systemd-ssh-proxy.conf

# uv and its Python (ADR 2026-12-30-carry-uv-and-a-uv-managed-python-in-the-server-image). uv's
# version is the one pin: each uv release carries its own list of CPython builds, so Renovate's
# update of this line moves both, and an unchanged line gives the same Python in every build.
COPY --from=ghcr.io/astral-sh/uv:0.14.0@sha256:63f073253f2826c7776cfd6072c08003422c4ada0ed87c7edc734ad2358f2c7f /uv /uvx /usr/local/bin/

# Under /usr, which both sandboxes already show read-only to a script. Root's, so neither the server
# nor an agent changes it. `uv tool install` puts its programs in the agents' own folder on PATH.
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

COPY --from=supervisor /out/ /
COPY rootfs/ /

# The server's accounts are written at the start (init), with the ids of that container; Ubuntu's own
# ordinary user would only stand in their way.
RUN { userdel -r ubuntu 2>/dev/null || true; } \
    && chmod -R u=rwX,go=rX /etc/s6-overlay /usr/local/lib/writer-server \
    && find /usr/local/lib/writer-server /etc/s6-overlay/s6-rc.d -type f \
        \( -name run -o -name finish -o -path '/usr/local/lib/writer-server/*' ! -name '*.*' \) -exec chmod 0755 {} + \
    && mkdir -p /data/vault \
    && chmod 0755 /data

# A start that fails stops the container: the desktop reads that as the failure.
ENV S6_BEHAVIOUR_IF_STAGE2_FAILS=2 \
    S6_KILL_GRACETIME=500 \
    S6_VERBOSITY=1

FROM runtime

COPY --chmod=0755 writer-desktop /usr/local/bin/writer-desktop
RUN ln -s writer-desktop /usr/local/bin/writer

# /data/pass, the secrets, is not declared: Docker would then give it a new, empty volume each time the
# container is made again, and leave the secrets behind in the old one. Without a mount of the user's
# own it is a folder of the data volume.
VOLUME ["/data", "/data/vault"]
EXPOSE 8443

HEALTHCHECK --interval=30s --timeout=5s --start-period=60s CMD ["/usr/local/lib/writer-server/health"]

# No USER and no CMD: s6 is PID 1, and the services take the server's user themselves.
ENTRYPOINT ["/init"]
