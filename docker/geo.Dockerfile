# geo for CI on Linux: the programs of the Linux download and the Docker command line. Nothing is compiled here.
#
# `packages/cli/scripts/release.sh images DIR` makes the folder that this file is built from (DIR/images/geo): linux-amd64/ and linux-arm64/ are
# the unpacked downloads of the release, without the installer.
#
#   docker run --rm --network host -v /var/run/docker.sock:/var/run/docker.sock \
#     -v "$PWD:$PWD" -w "$PWD" ghcr.io/geometerlabs/geo:<version> ci
#
# The container talks to the Docker of the host through the socket. The project is mounted at the same path as on the host, because Geometer
# starts containers that have to see it.
FROM alpine:3.22
ARG VERSION
ARG TARGETARCH
# docker-cli: the `docker` calls of Geometer. The compose plugin reads a project's compose file; without it no services are found. buildx makes
# `docker build` use BuildKit, which many Dockerfiles need. git and GNU tar: the snapshot of the project. procps-ng: `ps -p`.
RUN apk add --no-cache docker-cli docker-cli-compose docker-cli-buildx git tar procps-ng ca-certificates
# The same layout as tools/release/install.sh makes, under /opt/geometer.
COPY linux-${TARGETARCH}/ /opt/geometer/lib/geometer/${VERSION}/
RUN set -eu; L=/opt/geometer/lib/geometer; \
    ln -s "${VERSION}" "$L/current"; mkdir -p /opt/geometer/bin; \
    ln -s ../lib/geometer/current/bin/geo /opt/geometer/bin/geo; \
    for p in geo-verify geo-guard; do ln -s "../lib/geometer/current/adapters/programs/$p" "/opt/geometer/bin/$p"; done; \
    for p in geo geo-verify geo-guard; do ln -s "/opt/geometer/bin/$p" "/usr/local/bin/$p"; done; \
    geo bundle verify
LABEL org.opencontainers.image.title="Geometer" \
      org.opencontainers.image.description="Geometer for CI: geo with the Docker command line. Uses the host's Docker through its socket." \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.source="https://github.com/GeometerLabs/geometer-core" \
      org.opencontainers.image.licenses="Apache-2.0"
ENV GEO_HOME=/root/.geometer-host \
    DOCKER_BUILDKIT=1
ENTRYPOINT ["geo"]
