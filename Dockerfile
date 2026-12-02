# The official noos image, ghcr.io/redrossa/noos: a node that runs as `noos start --foreground`.
#
# Its build context is laid out by scripts/image-context.sh from a release's Linux archives,
# with the noos for each platform in <context>/<arch>/noos, byte for byte the archive's:
#
#   sh scripts/image-context.sh <archives> <context>
#   docker build --platform linux/amd64 -f docker/noos.Dockerfile --build-arg VERSION=X.Y.Z <context>
#
# CI builds it on every pull request from that commit's own archives, and
# .github/workflows/release-image.yml publishes it for every release.

# noos is a static musl build, so any Linux runs it. Alpine adds a shell and the usual tools,
# for `docker exec` to look around with.
FROM alpine:3.24

# The release's version, X.Y.Z, which `noos --version` prints too.
ARG VERSION
# Set by docker for the platform being built: amd64 or arm64.
ARG TARGETARCH

LABEL org.opencontainers.image.source="https://github.com/redrossa/noos" \
      org.opencontainers.image.version="${VERSION}"

# The node runs as noos, 1000:1000, not root. Its data folder is the node's own, as noos would
# create it: owned by noos with mode 0700. Docker copies both into a new named volume mounted
# there, so the volume starts out writable by noos. The account is written out rather than made
# with adduser, which would list noos as a member of its own group a second time.
RUN echo 'noos:x:1000:1000:noos:/data:/sbin/nologin' >> /etc/passwd \
    && echo 'noos:x:1000:' >> /etc/group \
    && echo 'noos:!::0:::::' >> /etc/shadow \
    && mkdir /data \
    && chown noos:noos /data \
    && chmod 0700 /data

COPY ${TARGETARCH}/noos /usr/local/bin/noos

ENV NOOS_HOME=/data
VOLUME /data
USER noos
WORKDIR /data

# The node is PID 1 and stops on the SIGTERM `docker stop` sends. Any other command, such as
# `noos --version`, replaces this one.
CMD ["noos", "start", "--foreground"]
