# Guard for servers: the static geo-guard on a small base without a shell, a package manager or root. Nothing is compiled here.
#
# `packages/cli/scripts/release.sh images DIR` makes the folder that this file is built from (DIR/images/geo-guard):
#   amd64/geo-guard, arm64/geo-guard   the program, with the public key of Geometer's licences built in (ADR-0070)
#   share/                             the licences and the parts list
#   state/                             an empty folder
#
#   docker run -d --name guard --read-only \
#     -v "$PWD/guard:/etc/geo-guard:ro" -v guard-state:/var/lib/geo-guard \
#     -e PROVIDER_API_KEY -p 8080:8080 ghcr.io/geometerlabs/geo-guard:<version>
#
# The configuration (guard.toml and the policy bundle) is mounted read-only and holds no secret: it names them as ${env:NAME} or ${file:/path}.
# Guard writes only to the volume at /var/lib/geo-guard.
#
# The base has CA certificates, time zones and the user 65532. The servers that run Guard keep its records in a volume of that user, so another
# user would lock them out. To take a newer base, change the digest: crane digest gcr.io/distroless/static-debian12:nonroot
FROM gcr.io/distroless/static-debian12:nonroot@sha256:afa5c872c891853ca7fcf1f12c3edb23f7eeef36189728842dd51042ff57f7ab
ARG VERSION
ARG TARGETARCH
COPY --chmod=0755 ${TARGETARCH}/geo-guard /usr/local/bin/geo-guard
COPY share/ /usr/share/doc/geo-guard/
# A new volume takes over the owner of this folder, so Guard can write to it.
COPY --chown=65532:65532 state/ /var/lib/geo-guard/
LABEL org.opencontainers.image.title="Geometer Guard" \
      org.opencontainers.image.description="Geometer Guard: checks each action of an AI agent against your rules before it reaches your systems." \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.source="https://github.com/GeometerLabs/geometer-core" \
      org.opencontainers.image.licenses="Apache-2.0" \
      dev.geometer.notices="/usr/share/doc/geo-guard/THIRD_PARTY_NOTICES.txt"
USER 65532:65532
VOLUME /var/lib/geo-guard
WORKDIR /var/lib/geo-guard
# GEO_GUARD_DRAIN_MS: how long Guard still takes calls after SIGTERM while /readyz says "draining". It is one second here and three outside a
# container, because some Docker set-ups give `docker stop` little time. Raise it together with `docker run --stop-timeout`.
ENV GEO_GUARD_CONFIG=/etc/geo-guard/guard.toml \
    GEO_GUARD_HEALTH_LISTEN=0.0.0.0:8081 \
    GEO_GUARD_DRAIN_MS=1000
# 8080: the agents. 8081: health, without a token. 8082: the admin port.
EXPOSE 8080 8081 8082
HEALTHCHECK --interval=10s --timeout=3s --start-period=10s --retries=3 CMD ["/usr/local/bin/geo-guard", "health", "127.0.0.1:8081/readyz"]
# `run` is only the default, so the image also runs the other commands, for example `compile` and `verify-bundle`.
ENTRYPOINT ["/usr/local/bin/geo-guard"]
CMD ["run"]
