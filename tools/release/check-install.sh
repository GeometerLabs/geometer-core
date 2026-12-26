#!/usr/bin/env bash
# Tries the files of the one-line installer before anybody can download them: on this Mac, and in containers for the two kinds of Linux.
#
#   tools/release/check-install.sh DIR [PREVIOUS]
#
# DIR is the folder that `packages/cli/scripts/release.sh downloads DIR` made. PREVIOUS is a folder with the files of an earlier release
# (geo-<version>-*.tar.gz and SHA256SUMS). With it, the upgrade from that release and the way back are tried too.
#
# The files are served on this Mac only. Every install goes into a new temporary folder. A container needs curl or wget in its image, and an
# image that is not on this Mac is not downloaded: name another one in ARM_IMAGE (Linux arm64) or X86_IMAGE (Linux x86_64).
set -euo pipefail

[ -d "${1:-}/release" ] || { echo "usage: check-install.sh DIR [PREVIOUS]" >&2; exit 2; }
DIR="$(cd "$1" && pwd)"
VERSION="$(sed -n 's/^DEFAULT_VERSION="\(.*\)"$/\1/p' "$DIR/site/install.sh")"
OLD=""; [ -z "${2:-}" ] || OLD="$(ls "$2" | sed -n 's/^geo-\(.*\)-macos-arm64.tar.gz$/\1/p')"

W="$(mktemp -d)"
trap 'kill "$SERVER" 2>/dev/null || true; rm -rf "${W:?}"' EXIT
mkdir -p "$W/site/bad"
cp "$DIR/site/install.sh" "$W/site/"
ln -s "$DIR/release" "$W/site/new"
[ -z "$OLD" ] || ln -s "$(cd "$2" && pwd)" "$W/site/old"
# The same files with one byte more than SHA256SUMS says.
cp "$DIR/release/SHA256SUMS" "$W/site/bad/"
for f in "$DIR"/release/geo-*.tar.gz; do { cat "$f"; printf x; } > "$W/site/bad/${f##*/}"; done
PORT=$((20000 + RANDOM % 20000))
python3 -m http.server "$PORT" --bind 127.0.0.1 --directory "$W/site" >/dev/null 2>&1 & SERVER=$!

# What each computer does. It is plain sh, because it also runs in a small Linux image.
cat > "$W/try.sh" <<'TRY'
set -u
SITE="$1" VERSION="$2" OLD="$3"
T="$(mktemp -d)"; cd "$T"; bad=0
ok() { echo "  ok      $1"; }
no() { echo "  FAILED  $1"; bad=1; }
# check <what it shows> <command…>: the command must succeed. Its output is shown only when it does not.
check() { what="$1"; shift; if "$@" > log 2>&1; then ok "$what"; else no "$what"; sed 's/^/          /' log | tail -15; fi; }
refused() { what="$1"; shift; if "$@" > log 2>&1; then no "$what"; else ok "$what: $(tail -1 log | cut -c1-110)"; fi; }
if command -v curl >/dev/null; then curl -fsSL "$SITE/install.sh" -o install.sh; else wget -qO install.sh "$SITE/install.sh"; fi
# get <files of> <version> <folder> [more options]: runs the one-line installer.
get() { from="$1" v="$2" into="$3"; shift 3; GEO_BASE_URL="$SITE/$from" GEO_VERSION="$v" sh install.sh --prefix "$T/$into" --home "$T/$into-records" "$@"; }
answers() { "$T/$1/bin/geo" --version | grep -q "^geo $2 " || "$T/$1/bin/geo" --version | grep -q "^geo $2\$"; }

check "a new install" get new "$VERSION" a
for p in geo geo-guard geo-verify; do check "$p names version $VERSION" sh -c "'$T/a/bin/$p' --version | grep -q '^$p $VERSION'"; done
check "the files beside geo are the right ones" "$T/a/bin/geo" bundle verify
check "the demo runs without a network, a key or Docker" "$T/a/bin/geo" demo
check "Studio is in the program" "$T/a/bin/geo" studio --help
check "the licences are there" test -s "$T/a/lib/geometer/current/share/LICENSE" -a -s "$T/a/lib/geometer/current/share/THIRD_PARTY_NOTICES.txt"
refused "no way back after a first install" get new "$VERSION" a --rollback
refused "a changed download is not installed" get bad "$VERSION" b
check "and it left nothing" test ! -e "$T/b"
refused "a release that does not exist is not installed" get new 9.9.9 b
if [ -n "$OLD" ]; then
  check "an install of the earlier release $OLD" get old "$OLD" c
  check "geo names version $OLD" answers c "$OLD"
  check "the upgrade to $VERSION" get new "$VERSION" c
  check "geo names version $VERSION" answers c "$VERSION"
  check "no program of $OLD is left on the PATH" sh -c "for p in '$T'/c/bin/*; do \"\$p\" --version | grep -q ' $VERSION' || exit 1; done"
  check "the way back to $OLD" get new "$VERSION" c --rollback
  check "geo names version $OLD again" answers c "$OLD"
  check "the upgrade a second time" get new "$VERSION" c
  check "geo names version $VERSION" answers c "$VERSION"
fi
check "the uninstall" sh "$T/a/lib/geometer/current/uninstall.sh" --prefix "$T/a" --home "$T/a-records"
check "it takes the programs away and keeps the records" test ! -e "$T/a/bin/geo" -a -d "$T/a-records"
cd /; rm -rf "$T"
exit "$bad"
TRY

# container <image> <platform>: as an ordinary user, because the installer refuses to run as root.
container() {
  docker image inspect "$1" >/dev/null 2>&1 || { echo "  not tried: the image $1 is not on this Mac"; return 1; }
  docker run --rm --pull never --platform "$2" --user 1000:1000 -e HOME=/tmp -v "$W/try.sh:/try.sh:ro" "$1" \
    sh /try.sh "http://host.docker.internal:$PORT" "$VERSION" "$OLD"
}
result=0
echo "== $(uname -sm)"; sh "$W/try.sh" "http://127.0.0.1:$PORT" "$VERSION" "$OLD" || result=1
echo "== Linux arm64 (${ARM_IMAGE:=alpine:3.22})"; container "$ARM_IMAGE" linux/arm64 || result=1
echo "== Linux x86_64 (${X86_IMAGE:=rust:1-bookworm})"; container "$X86_IMAGE" linux/amd64 || result=1
[ "$result" = 0 ] && echo "All checks passed." || echo "Something failed: do not publish these files."
exit "$result"
