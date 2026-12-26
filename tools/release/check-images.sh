#!/usr/bin/env bash
# Tries the two container images of a release before anybody can pull them: the exact ones that .github/workflows/images.yml built and signed.
#
#   tools/release/check-images.sh IMAGES DIR [PREVIOUS]
#
# IMAGES is the unpacked result of the workflow (geo-guard/ and geo/ in the OCI layout, and digests.txt). DIR is the folder that
# `packages/cli/scripts/release.sh downloads DIR` made. PREVIOUS is the geo-guard image of an earlier release that is on this computer: with it,
# the new Guard also starts on the records of the old one.
#
# Both kinds of Linux are tried, the other one under emulation. Needs Docker and crane. It leaves the images on this computer as
# geo-guard:<version>-<arch> and geo:<version>-<arch>, and removes everything else.
set -uo pipefail

[ -f "${1:-}/digests.txt" ] && [ -f "${2:-}/release/release.json" ] || { echo "usage: check-images.sh IMAGES DIR [PREVIOUS]" >&2; exit 2; }
IMAGES="$(cd "$1" && pwd)"; DIR="$(cd "$2" && pwd)"; PREVIOUS="${3:-}"
REPO="$(cd "$(dirname "$0")/../.." && pwd)"
V="$(node -p "require('$DIR/release/release.json').version")"
W="$(mktemp -d)"; ID="geo-try-$$"; REGISTRY=""
trap 'docker rm -f "$ID" >/dev/null 2>&1; docker volume rm -f "$ID" >/dev/null 2>&1; docker image rm -f "$ID" >/dev/null 2>&1; [ -z "$REGISTRY" ] || kill "$REGISTRY"; rm -rf "${W:?}"' EXIT
bad=0
ok() { echo "  ok      $1"; }
no() { echo "  FAILED  $1"; bad=1; }
# check <what it shows> <command…>: the command must succeed. Its output is shown only when it does not.
check() { what="$1"; shift; if "$@" > "$W/log" 2>&1; then ok "$what"; else no "$what"; sed 's/^/          /' "$W/log" | tail -15; fi; }

# Docker loads an image for one kind of computer, so the images go through a registry that runs on this computer only.
PORT=$((20000 + RANDOM % 20000)); HERE="127.0.0.1:$PORT"
crane registry serve --address "$HERE" >/dev/null 2>&1 & REGISTRY=$!
for _ in $(seq 50); do curl -fso /dev/null "http://$HERE/v2/" && break; sleep 0.2; done
load() { # image, arch: loads it as <image>:<version>-<arch>
  crane pull --platform "linux/$2" --format tarball "$HERE/$1:$V" "$W/$1.tar" && docker load -qi "$W/$1.tar" && docker tag "$HERE/$1:$V" "$1:$V-$2" && docker image rm "$HERE/$1:$V"
}
for image in geo-guard geo; do
  check "$image can be read" crane push "$IMAGES/$image" "$HERE/$image:$V"
  want="$(sed -n "s/^$image //p" "$IMAGES/digests.txt")"
  check "its digest is the one that was signed: $want" test "$(crane digest "$HERE/$image:$V")" = "$want"
done

# A shop's Guard with one rule. The licence folder is empty, as it is before a server is paired.
mkdir -p "$W/etc" "$W/etc-without" "$W/secrets" "$W/work"; chmod 777 "$W/work"
cat > "$W/work/spec.json" <<'SPEC'
{"schema":1,"tenant":"sample-shop","tool":"payments","name":"sample-shop-payments","version":1,"reviewed_by":"release-check","approval_ttl_seconds":3600,
 "routes":[{"method":"POST","path":"/v1/payments/{payment_id}/refund","operation":"refund"},{"method":"GET","path":"/v1/payments/{id}","operation":"read_payment"}],
 "rules":[{"id":"refund-limit","kind":"argument_bound","operation":"refund","field":"amount","min":"1","max":"200000","units":{"amount":"paise"}}]}
SPEC
TOKEN="release-check-$$"
config() { # digest of the bundle
  cat <<TOML
schema = 2
profile = "production"
listen = "0.0.0.0:8080"
admin_listen = "127.0.0.1:8082"
health_listen = "0.0.0.0:8081"
deployment = "sample-shop-payments"
tenant = "sample-shop"
tool = "payments"
mode = "enforce"
upstream = "payments.example:443"
state = "/var/lib/geo-guard/state.db"
bundle = "/etc/geo-guard/bundle.json"
bundle_digest = "$1"
unlisted_tools = "deny"

[[admins]]
id = "ops"
token_sha256 = "$(printf %s "$TOKEN" | shasum -a 256 | cut -d' ' -f1)"

[[agents]]
id = "runtime"
token_sha256 = "0000000000000000000000000000000000000000000000000000000000000000"
tenant = "sample-shop"

[upstream_headers]
Authorization = "\${file:/run/secrets/payments}"

[upstream_tls]
TOML
}
licence='
[licence]
lease_file = "/run/geometer/licence/lease"
seen_file = "/run/geometer/licence/seen.json"
extensions_dir = "/run/geometer/licence/extensions"
deployment = "release-check"
shop = "sample-shop"
wind_down_refuses = []
stopped_refuses = []
'
printf 'Basic c2FtcGxlOnNhbXBsZQ==\n' > "$W/secrets/payments"
# The key id that Guard shows for each key in docker/licence-keys.txt.
KIDS="$(sed -n 's/^\([0-9a-f]\{64\}\).*/\1/p' "$REPO/docker/licence-keys.txt" | while read -r key; do printf %s "$key" | xxd -r -p | shasum -a 256 | cut -c1-16; done)"

# start <image> <arch> <configuration>: Guard as the servers run it, with its records in a volume.
start() {
  docker rm -f "$ID" >/dev/null 2>&1
  docker run -d --name "$ID" --platform "linux/$2" --read-only --cap-drop ALL --security-opt no-new-privileges:true \
    -v "$3:/etc/geo-guard:ro" -v "$W/secrets:/run/secrets:ro" -v "$ID:/var/lib/geo-guard" "$1" >/dev/null
}
ready() { for _ in $(seq 60); do docker exec "$ID" /usr/local/bin/geo-guard health 127.0.0.1:8081/readyz >/dev/null 2>&1 && return; sleep 0.5; done; docker logs "$ID"; return 1; }
stops() { docker stop -t 10 "$ID" && test "$(docker inspect -f '{{.State.ExitCode}}' "$ID")" = 0; }
refuses() { for _ in $(seq 60); do [ "$(docker inspect -f '{{.State.Running}}' "$ID")" = false ] && break; sleep 0.5; done; docker logs "$ID" 2>&1 | tee /dev/stderr | grep -q 'only under Geometer.s licence'; }
answers_admin() { docker run --rm --network "container:$ID" alpine:3.22 wget -qO- --header "Authorization: Bearer $TOKEN" http://127.0.0.1:8082/admin/licence > "$W/licence.json" \
  && KIDS="$KIDS" node -e 'const l = JSON.parse(require("fs").readFileSync(process.argv[1])); console.log(l);
     process.exit(l.build === "production" && l.keys.map((k) => k.kid).join("\n") === process.env.KIDS && !l.keys.some((k) => k.test_key) ? 0 : 1)' "$W/licence.json"; }

for arch in arm64 amd64; do
  image="geo-guard:$V-$arch"
  echo "== geo-guard for linux/$arch"
  check "it loads" load geo-guard "$arch"
  check "it names version $V" sh -c "docker run --rm --platform linux/$arch $image --version | grep -qx 'geo-guard $V'"
  check "its user is 65532" test "$(docker image inspect -f '{{.Config.User}}' "$image")" = 65532:65532
  check "it has no shell" sh -c "! docker run --rm --platform linux/$arch --entrypoint /bin/sh $image -c true"
  check "the licences are there" sh -c "c=\$(docker create --platform linux/$arch $image) && docker cp \$c:/usr/share/doc/geo-guard - | tar -t > '$W/doc'; docker rm \$c >/dev/null; for f in LICENSE NOTICE THIRD_PARTY_NOTICES.txt sbom-geo-guard.cdx.json; do grep -q \$f '$W/doc' || exit 1; done"
  check "it makes a policy bundle" sh -c "docker run --rm --platform linux/$arch --user $(id -u):$(id -g) -v '$W/work:/work' $image compile --spec /work/spec.json --out /work/bundle.json > '$W/compiled'"
  digest="$(sed -n 's/.*"digest": *"\(sha256:[0-9a-f]*\)".*/\1/p' "$W/compiled" | head -1)"
  for d in etc etc-without; do cp "$W/work/bundle.json" "$W/$d/"; config "$digest" > "$W/$d/guard.toml"; done
  echo "$licence" >> "$W/etc/guard.toml"
  docker volume rm -f "$ID" >/dev/null 2>&1
  start "$image" "$arch" "$W/etc-without"; check "it does not run a shop without a licence block" refuses
  docker rm -f "$ID" >/dev/null 2>&1; docker volume rm -f "$ID" >/dev/null 2>&1
  if [ -n "$PREVIOUS" ] && [ "$(docker image inspect -f '{{.Architecture}}' "$PREVIOUS" 2>/dev/null)" = "$arch" ]; then
    start "$PREVIOUS" "$arch" "$W/etc"; check "$PREVIOUS runs" ready; check "and stops" stops
  fi
  start "$image" "$arch" "$W/etc"; check "it runs a shop with one${PREVIOUS:+, on the records that are there}" ready
  check "it checks licences with the keys of docker/licence-keys.txt only" answers_admin
  docker kill "$ID" >/dev/null; docker start "$ID" >/dev/null; check "it starts again after a kill" ready
  check "docker stop ends it cleanly" stops

  image="geo:$V-$arch"
  echo "== geo for linux/$arch"
  check "it loads" load geo "$arch"
  for p in geo geo-verify geo-guard; do check "$p names version $V" sh -c "docker run --rm --platform linux/$arch --entrypoint $p $image --version | grep -q '^$p $V'"; done
  check "the files beside geo are the right ones" docker run --rm --platform "linux/$arch" "$image" bundle verify
  check "it has docker, compose, buildx and git" docker run --rm --platform "linux/$arch" --entrypoint sh "$image" -c 'docker --version && docker compose version && docker buildx version && git --version'
  check "it reaches the Docker of this computer" docker run --rm --platform "linux/$arch" -v /var/run/docker.sock:/var/run/docker.sock --entrypoint docker "$image" info
  check "the demo runs" docker run --rm --platform "linux/$arch" -w /tmp "$image" demo
done

# A call that waits for approval, a kill and a restart, with real traffic. The published Guard runs a shop only under a licence, and there is none
# here, so this one image is made from the same Dockerfile with the geo-guard of the downloads.
case "$(uname -m)" in arm64|aarch64) arch=arm64 cpu=aarch64 ;; *) arch=amd64 cpu=x86_64 ;; esac
echo "== geo-guard with traffic, linux/$arch"
mkdir -p "$W/context/$arch" "$W/context/state"
tar -xzf "$DIR/release/geo-$V-linux-$cpu.tar.gz" -C "$W/context" --strip-components 1
cp "$W/context/adapters/programs/geo-guard" "$W/context/$arch/"
check "the Dockerfile builds with the geo-guard of the downloads" docker build --platform "linux/$arch" --build-arg "VERSION=$V" -t "$ID" -f "$REPO/docker/geo-guard.Dockerfile" "$W/context"
check "it holds a call, survives a kill and stops" sh -c "cd '$REPO' && GEO_GUARD_IMAGE=$ID CARGO_INCREMENTAL=0 cargo test -q -j 4 -p geo-guard --test container -- --ignored"

[ "$bad" = 0 ] && echo "All checks passed." || echo "Something failed: do not push these images."
exit "$bad"
