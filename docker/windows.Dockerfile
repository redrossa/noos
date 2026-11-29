# A Windows build of noos, run with Wine, for demos that show a Windows node next to a Linux
# one on this machine: `docker compose run windows`. See compose.yaml.
#
# Wine is not Windows, so this is for showing noos rather than testing it: the tests run on
# real Windows, in the Gate workflow's `windows` job. Only mise.toml is copied in, so the
# image rebuilds when the pinned tools change; the checkout is mounted read-only at /work.

FROM ubuntu:24.04

# A C compiler and a linker for Windows (MinGW), and Wine to run what they build.
RUN dpkg --add-architecture i386 \
    && apt-get update \
    && apt-get install -y --no-install-recommends \
        build-essential ca-certificates curl git mingw-w64 wine wine64 xz-utils \
    && rm -rf /var/lib/apt/lists/*

COPY --from=jdxcode/mise:2026.11.14 /usr/local/bin/mise /usr/local/bin/mise

# An ordinary user, the image's own `ubuntu`, owning every path the tools and volumes use.
RUN mkdir -p /opt/mise /opt/mise-cache /opt/rustup /opt/cargo/registry /opt/tools /opt/wine /target \
    && chown -R ubuntu:ubuntu /opt/mise /opt/mise-cache /opt/rustup /opt/cargo /opt/tools /opt/wine /target
USER ubuntu

# Only the pinned Rust, plus its Windows target. Wine's own logging is off, so what a command
# prints is noos's alone.
ENV MISE_DATA_DIR=/opt/mise \
    MISE_CACHE_DIR=/opt/mise-cache \
    MISE_TRUSTED_CONFIG_PATHS=/work:/opt/tools \
    MISE_DISABLE_TOOLS=cargo-dist,conda:ffmpeg,lefthook,release-plz,rumdl,shellcheck,ttyd,vhs \
    MISE_EXEC_AUTO_INSTALL=false \
    RUSTUP_HOME=/opt/rustup \
    CARGO_HOME=/opt/cargo \
    CARGO_TARGET_DIR=/target \
    CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc \
    WINEPREFIX=/opt/wine \
    WINEDEBUG=-all

# iroh is also built as a DLL, which exports more symbols than MinGW's linker can number.
# Nothing links against that DLL, so it exports none.
ENV CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS="-C link-arg=-Wl,--exclude-all-symbols"

WORKDIR /opt/tools
COPY --chown=ubuntu:ubuntu mise.toml ./
RUN mise install rust && mise x -- rustup target add x86_64-pc-windows-gnu

# `noos` runs the Windows build, which `noos-build` makes from the checkout. Wine's prefix is
# made when the container first runs rather than in the image: one made during the build
# records the build's network, and a node in it then finds no address to be reached on.
COPY --chmod=755 <<'SCRIPT' /usr/local/bin/noos
#!/bin/sh
[ -f "$WINEPREFIX/system.reg" ] || wineboot --init >/dev/null 2>&1
exec wine /target/x86_64-pc-windows-gnu/debug/noos.exe "$@"
SCRIPT
COPY --chmod=755 <<'SCRIPT' /usr/local/bin/noos-build
#!/bin/sh
[ -f "$WINEPREFIX/system.reg" ] || wineboot --init >/dev/null 2>&1
cd /work && exec mise x -- cargo build --locked --quiet --target x86_64-pc-windows-gnu -p noos-cli
SCRIPT

WORKDIR /work
CMD ["sleep", "infinity"]
