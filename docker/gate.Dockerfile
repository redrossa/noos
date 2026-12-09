# The container for the checks in docs/checks.md: `docker compose run --rm gate`. See compose.yaml.
#
# Only mise.toml is copied in, so the image rebuilds when the pinned tools change and
# nothing else. The checkout itself is mounted read-only at /work when it runs.

FROM ubuntu:24.04

# A C compiler for ring (under iroh), git for cargo, what mise's downloads need, and the ssh and
# sshd the test of `noos connect` as SSH's proxy command logs in with.
RUN apt-get update \
    && apt-get install -y --no-install-recommends build-essential ca-certificates curl git \
       openssh-client openssh-server xz-utils \
    && rm -rf /var/lib/apt/lists/*

COPY --from=jdxcode/mise:2026.11.14 /usr/local/bin/mise /usr/local/bin/mise

# The checks run as an ordinary user, the image's own `ubuntu`: some tests rely on
# permissions that root ignores, such as failing to write into a read-only folder. Every path
# the tools or the volumes use is that user's, so new volumes start out owned by it.
RUN mkdir -p /opt/mise /opt/mise-cache /opt/rustup /opt/cargo/registry /opt/tools /target \
    && chown -R ubuntu:ubuntu /opt/mise /opt/mise-cache /opt/rustup /opt/cargo /opt/tools /target
USER ubuntu

# Tools live outside /root and outside the checkout. Build output goes to /target and the
# cargo registry to /opt/cargo/registry, both Docker volumes. The tools the checks don't
# need are left out, and mise doesn't try to install them.
ENV MISE_DATA_DIR=/opt/mise \
    MISE_CACHE_DIR=/opt/mise-cache \
    MISE_TRUSTED_CONFIG_PATHS=/work:/opt/tools \
    MISE_DISABLE_TOOLS=lefthook,release-plz,vhs,ttyd,conda:ffmpeg \
    MISE_EXEC_AUTO_INSTALL=false \
    RUSTUP_HOME=/opt/rustup \
    CARGO_HOME=/opt/cargo \
    CARGO_TARGET_DIR=/target \
    CARGO_TERM_COLOR=always

WORKDIR /opt/tools
COPY --chown=ubuntu:ubuntu mise.toml ./
RUN mise install rust cargo-deny cargo-dist github:bnjbvr/cargo-machete rumdl shellcheck

WORKDIR /work
ENTRYPOINT ["mise", "x", "--"]
CMD ["sh", "scripts/checks.sh"]
