#!/usr/bin/env bash
# Builds, checks and publishes @geometer/cli with its four platform packages, from one Mac.
#
#   packages/cli/scripts/release.sh build [platform ...]   build, put the programs in place and try them; publishes nothing
#   packages/cli/scripts/release.sh publish                publish what `build` made: the four platform packages, then the wrapper
#   packages/cli/scripts/release.sh                        both, one after the other
#
# The version is the one in packages/cli/package.json; change it with `node packages/cli/scripts/sync-versions.mjs <version>` and in Cargo.toml.
# The Linux programs are static (musl), so they run on any Linux. The 0.2.0 ones were linked on a new Ubuntu and needed glibc 2.39, which
# Debian 12 and Ubuntu 22.04 do not have.
# Needs: the Rust targets named in target_of, zig (it compiles the C in SQLite and ring for Linux), and about 6 GB of free disk. Docker is
# used only to try the Linux programs; without it they are built and not tried, and the script says so.
set -euo pipefail

CLI="$(cd "$(dirname "$0")/.." && pwd)"
REPO="$(cd "$CLI/../.." && pwd)"
PLATFORMS="darwin-arm64 darwin-x64 linux-arm64 linux-x64"
VERSION="$(node -p "require('$CLI/package.json').version")"
# Which version and commit the last full build was made from. `publish` reads it. It lives in target/, which Git ignores.
STAMP="$REPO/target/cli-release"

say() { printf '\n== %s\n' "$*"; }
stop() { printf '\nStopped: %s\n' "$*" >&2; exit 1; }

target_of() {
  case "$1" in
    darwin-arm64) echo aarch64-apple-darwin ;;
    darwin-x64) echo x86_64-apple-darwin ;;
    linux-arm64) echo aarch64-unknown-linux-musl ;;
    linux-x64) echo x86_64-unknown-linux-musl ;;
    *) stop "unknown platform \"$1\". Choose from: $PLATFORMS" ;;
  esac
}

commit() { git -C "$REPO" rev-parse --short=12 HEAD; }

# The programs carry the version and the commit, so both must be what the source says.
check_source() {
  [ -z "$(git -C "$REPO" status --porcelain)" ] || stop "there are changes that are not committed (git status shows them). The program names the commit it was built from."
  local cargo_version
  cargo_version="$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' "$REPO/Cargo.toml")"
  [ "$cargo_version" = "$VERSION" ] || stop "Cargo.toml says $cargo_version and packages/cli/package.json says $VERSION."
  (cd "$CLI" && node scripts/sync-versions.mjs --check && npm test --silent >/dev/null) || stop "the wrapper's own tests failed: run npm test in packages/cli."
}

published() { [ "$(npm view "$1@$VERSION" version 2>/dev/null || true)" = "$VERSION" ]; }

# Tries the two programs of one platform: both start and name this version, and geo has Studio. The Mac runs its own. Docker runs the Linux
# ones in an empty image without a network: a static program needs no file of a Linux distribution, and nothing has to be downloaded.
# A program that does not start leaves no "ok", and the last line of this function stops the release with a reason.
try_platform() {
  local dir="$CLI/platforms/$1/bin" out=""
  case "$1" in
    darwin-*)
      [ "$(uname -s)" = Darwin ] || { echo "not tried (this is not a Mac)"; return; }
      if [ "$1" = darwin-x64 ] && ! arch -x86_64 /usr/bin/true 2>/dev/null; then echo "not tried (Rosetta is not installed)"; return; fi
      out="$("$dir/geo" --version && "$dir/geo" studio --help >/dev/null && "$dir/geo-verify" --version && echo ok)" || true ;;
    linux-*)
      docker info >/dev/null 2>&1 || { echo "not tried (Docker is not running)"; return; }
      local plat=linux/amd64; [ "$1" = linux-x64 ] || plat=linux/arm64
      tar cf - -T /dev/null | docker import --platform "$plat" - geo-release-try >/dev/null
      in_empty() { docker run --rm --platform "$plat" --network none -v "$dir:/p:ro" geo-release-try "$@" 2>&1; }
      out="$(in_empty /p/geo --version && in_empty /p/geo studio --help >/dev/null && in_empty /p/geo-verify --version && echo ok)" || true
      docker image rm geo-release-try >/dev/null 2>&1 || true ;;
  esac
  case "$out" in "geo $VERSION"*"geo-verify $VERSION"*ok) echo "${out%%$'\n'*}" ;; *) stop "the $1 program did not start, or it names another version: $out" ;; esac
}

build() {
  check_source
  local free_gb; free_gb="$(df -Pk "$REPO" | awk 'NR==2 {print int($4/1048576)}')"
  [ "$free_gb" -ge 6 ] || stop "only $free_gb GB of disk is free, and the build needs about 6 GB."
  command -v zig >/dev/null || stop "zig is missing (brew install zig). It compiles the C parts for Linux."

  export CARGO_INCREMENTAL=0 CARGO_PROFILE_RELEASE_DEBUG=false CARGO_PROFILE_RELEASE_STRIP=true
  export GEO_CANDIDATE="$VERSION" GEO_COMMIT; GEO_COMMIT="$(commit)"
  # The folder names of this computer do not go into the programs.
  export RUSTFLAGS="--remap-path-prefix=$REPO=/src --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
  local triple
  for triple in aarch64_unknown_linux_musl x86_64_unknown_linux_musl; do export "CC_$triple=$REPO/tools/zig-cc-musl.sh" "AR_$triple=ar"; done

  local platform target
  rm -f "$STAMP"
  for platform in ${*:-$PLATFORMS}; do
    target="$(target_of "$platform")"
    say "$platform: building $VERSION from commit $GEO_COMMIT"
    # One platform at a time, four jobs, low priority: the computer stays usable.
    (cd "$REPO" && nice cargo build --release --locked -j "${JOBS:-4}" --target "$target" -p geo-cli -p geo-verify)
    (cd "$CLI" && node scripts/stage-binary.mjs --platform "$platform" --bin-dir "../../target/$target/release")
    try_platform "$platform"
  done
  # Only a full build can be published.
  [ -n "$*" ] || echo "$VERSION $GEO_COMMIT" > "$STAMP"
  say "Built. Nothing is published yet."
}

publish() {
  check_source
  [ "$(cat "$STAMP" 2>/dev/null || true)" = "$VERSION $(commit)" ] || stop "the programs were not all built from this commit. Run: packages/cli/scripts/release.sh build"
  if published @geometer/cli; then stop "@geometer/cli@$VERSION is on npm already. A version can be published only once."; fi
  # The npm page and \`geo --version\` name a commit, so people must be able to find it.
  git -C "$REPO" fetch -q origin main
  git -C "$REPO" merge-base --is-ancestor HEAD origin/main || stop "this commit is not on GitHub yet. Run: git push origin main"
  npm whoami >/dev/null 2>&1 || npm login
  say "Publishing $VERSION as $(npm whoami). npm asks for your second factor."
  local platform
  # The wrapper goes last: it installs the other four, so they have to exist first. One that is there already is skipped, so a stopped run can go on.
  for platform in $PLATFORMS; do
    if published "@geometer/cli-$platform"; then echo "@geometer/cli-$platform@$VERSION is there already"; else (cd "$CLI/platforms/$platform" && npm publish --access public); fi
  done
  (cd "$CLI" && npm publish --access public)
  say "Published. Try it: npx -y @geometer/cli@$VERSION studio"
}

case "${1:-all}" in
  build) shift; build "$@" ;;
  publish) publish ;;
  all) build; publish ;;
  *) stop "usage: release.sh [build [platform ...] | publish]" ;;
esac
