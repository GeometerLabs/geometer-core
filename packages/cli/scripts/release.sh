#!/usr/bin/env bash
# Builds, checks and publishes @geometer/cli with its four platform packages, and makes the files of the one-line installer, from one Mac.
#
#   packages/cli/scripts/release.sh build [platform ...]   build, put the programs in place and try them; publishes nothing
#   packages/cli/scripts/release.sh publish                publish what `build` made: the four platform packages, then the wrapper
#   packages/cli/scripts/release.sh                        both, one after the other
#   packages/cli/scripts/release.sh downloads DIR          put what `build` made into the files of the GitHub release; publishes nothing
#   packages/cli/scripts/release.sh images DIR             make what the two container images are built from; .github/workflows/images.yml runs it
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

# The programs carry the version and the commit, so both must be what the source says. $1 is the part of the repository that counts.
check_source() {
  [ -z "$(git -C "$REPO" status --porcelain -- "${1:-.}")" ] || stop "there are changes that are not committed (git status shows them). The program names the commit it was built from."
  local cargo_version
  cargo_version="$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' "$REPO/Cargo.toml")"
  [ "$cargo_version" = "$VERSION" ] || stop "Cargo.toml says $cargo_version and packages/cli/package.json says $VERSION."
  (cd "$CLI" && node scripts/sync-versions.mjs --check && npm test --silent >/dev/null) || stop "the wrapper's own tests failed: run npm test in packages/cli."
}

# Whether nothing that goes into the programs changed since a commit. Tests are left out: no program holds one.
same_programs() {
  git -C "$REPO" diff --quiet "$1" HEAD -- Cargo.toml Cargo.lock rust-toolchain.toml toolchains.lock adapters apps contracts crates recipes \
    docs/user/snippets qualification/applications tools/zig-cc-musl.sh ':(exclude,glob)**/tests/**'
}

# Whether the GitHub release of this version exists.
released() { git ls-remote --exit-code https://github.com/GeometerLabs/geometer "refs/tags/v$VERSION" >/dev/null 2>&1; }

# Sets `built` to the commit of the last full build, and stops when the programs of now would be different ones. With "or-released", they may
# be different once the GitHub release exists: npm then gets the programs that are in it, whatever is on main by now.
last_build() {
  local built_version=""; built=""; [ ! -f "$STAMP" ] || read -r built_version built < "$STAMP"
  [ "$built_version" = "$VERSION" ] && { same_programs "$built" || { [ "${1:-}" = or-released ] && released; }; } \
    || stop "the programs were not built from this source. Run: packages/cli/scripts/release.sh build"
}

published() { [ "$(npm view "$1@$VERSION" version 2>/dev/null || true)" = "$VERSION" ]; }

# Runs a Linux program from a folder, in an image with nothing in it and without a network: a static program needs no file of a Linux
# distribution, and nothing has to be downloaded. The program sees the folder as /p.
in_empty() { # platform, folder, program, its arguments
  local plat=linux/amd64 folder="$2" result=0; [ "$1" = linux-x64 ] || plat=linux/arm64; shift 2
  tar cf - -T /dev/null | docker import --platform "$plat" - geo-release-try >/dev/null
  docker run --rm --platform "$plat" --network none -v "$folder:/p" -w /p geo-release-try "$@" 2>&1 || result=$?
  docker image rm geo-release-try >/dev/null 2>&1 || true
  return "$result"
}

# Tries the two programs of one platform: both start and name this version, and geo has Studio. The Mac runs its own, and Docker runs the
# Linux ones. A program that does not start leaves no "ok", and the last line of this function stops the release with a reason.
try_platform() {
  local dir="$CLI/platforms/$1/bin" out=""
  case "$1" in
    darwin-*)
      [ "$(uname -s)" = Darwin ] || { echo "not tried (this is not a Mac)"; return; }
      if [ "$1" = darwin-x64 ] && ! arch -x86_64 /usr/bin/true 2>/dev/null; then echo "not tried (Rosetta is not installed)"; return; fi
      out="$("$dir/geo" --version && "$dir/geo" studio --help >/dev/null && "$dir/geo-verify" --version && echo ok)" || true ;;
    linux-*)
      docker info >/dev/null 2>&1 || { echo "not tried (Docker is not running)"; return; }
      out="$(in_empty "$1" "$dir" /p/geo --version && in_empty "$1" "$dir" /p/geo studio --help >/dev/null && in_empty "$1" "$dir" /p/geo-verify --version && echo ok)" || true ;;
  esac
  case "$out" in "geo $VERSION"*"geo-verify $VERSION"*ok) echo "${out%%$'\n'*}" ;; *) stop "the $1 program did not start, or it names another version: $out" ;; esac
}

# Checks what a build needs, and sets how it is done. $1 is the commit that the programs name.
build_settings() {
  local free_gb; free_gb="$(df -Pk "$REPO" | awk 'NR==2 {print int($4/1048576)}')"
  [ "$free_gb" -ge 6 ] || stop "only $free_gb GB of disk is free, and the build needs about 6 GB."
  command -v zig >/dev/null || stop "zig is missing (brew install zig). It compiles the C parts for Linux."

  export CARGO_INCREMENTAL=0 CARGO_PROFILE_RELEASE_DEBUG=false CARGO_PROFILE_RELEASE_STRIP=true
  export GEO_CANDIDATE="$VERSION" GEO_COMMIT="$1"
  # The folder names of this computer do not go into the programs.
  export RUSTFLAGS="--remap-path-prefix=$REPO=/src --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
  local triple
  for triple in aarch64_unknown_linux_musl x86_64_unknown_linux_musl; do export "CC_$triple=$REPO/tools/zig-cc-musl.sh" "AR_$triple=ar"; done
}

# Stops when a program names a folder of this computer: people would see the name of its user. RUSTFLAGS above and crates/geo-gateway-embed/build.rs
# take the names out, and this is the check that they did.
no_folder_names() {
  local program found
  for program in "$@"; do
    found="$(LC_ALL=C grep -aoE -m1 "($HOME|$REPO)/[ -~]{0,80}" "$program" | head -1 || true)"
    [ -z "$found" ] || stop "$program names a folder of this computer: $found"
  done
}

# Builds for one platform with low priority and four jobs, so that the computer stays usable. The rest of the arguments name the programs.
compile() { local target; target="$(target_of "$1")"; shift; (cd "$REPO" && nice cargo build --release --locked -j "${JOBS:-4}" --target "$target" "$@"); }

build() {
  check_source
  build_settings "$(commit)"
  local platform
  rm -f "$STAMP"
  say "Licences of the open-source parts"
  "$REPO/tools/release/notices.sh" "$REPO/target/cli-notices" "$VERSION"
  for platform in ${*:-$PLATFORMS}; do
    say "$platform: building $VERSION from commit $GEO_COMMIT"
    compile "$platform" -p geo-cli -p geo-verify
    (cd "$CLI" && node scripts/stage-binary.mjs --platform "$platform" --bin-dir "../../target/$(target_of "$platform")/release" --notices "$REPO/target/cli-notices")
    no_folder_names "$CLI/platforms/$platform/bin/"*
    try_platform "$platform"
  done
  # Only a full build can be published.
  [ -n "$*" ] || echo "$VERSION $GEO_COMMIT" > "$STAMP"
  say "Built. Nothing is published yet."
}

publish() {
  check_source packages/cli
  local built; last_build or-released
  if published @geometer/cli; then stop "@geometer/cli@$VERSION is on npm already. A version can be published only once."; fi
  # The npm page and \`geo --version\` name a commit, so people must be able to find it.
  git -C "$REPO" fetch -q origin main
  git -C "$REPO" merge-base --is-ancestor "$built" origin/main || stop "the commit $built is not on GitHub yet. Run: git push origin main"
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

# The files of the one-line installer. They hold the same geo and geo-verify as the npm packages, byte for byte, so both ways to install give
# the same programs. A download also holds geo-guard, which is not on npm, the bundle of files that geo checks when it starts, and the licences.
#   DIR/release        geo-<version>-<computer>.tar.gz for each kind of computer, SHA256SUMS and release.json: the files of the GitHub release
#   DIR/site/install.sh   the one-line installer with this version written in: public/install.sh of the website
#   DIR/work           the folders that were packed; you can delete them after the release
downloads() {
  [ -n "${1:-}" ] || stop "usage: release.sh downloads DIR"
  # A geo-guard with the production keys refuses to run a developer's Guard (ADR-0070). Only the Guard image has them.
  [ -z "${GEO_GUARD_LICENCE_KEYS:-}" ] || stop "GEO_GUARD_LICENCE_KEYS is set, and the geo-guard of the downloads holds no licence key. Unset it."
  docker info >/dev/null 2>&1 || stop "Docker is not running. It runs the Linux programs, because each geo writes its own bundle."
  check_source
  local built; last_build
  mkdir -p "$1"
  local out; out="$(cd "$1" && pwd)"
  [ ! -e "$out/release" ] || stop "$out/release exists already. Move it away, or name another folder."
  mkdir "$out/release" "$out/site"; rm -rf "$out/work"; mkdir "$out/work"
  build_settings "$built"

  say "Licences and parts lists"
  "$REPO/tools/release/notices.sh" "$out/work/share" "$VERSION"

  local pair platform name stage
  for pair in darwin-arm64=macos-arm64 linux-x64=linux-x86_64 linux-arm64=linux-aarch64; do
    platform="${pair%%=*}"; name="geo-$VERSION-${pair#*=}"; stage="$out/work/$name"
    say "$name"
    compile "$platform" -p geo-guard
    no_folder_names "$REPO/target/$(target_of "$platform")/release/geo-guard"
    mkdir -p "$stage/bin" "$stage/new"
    cp "$CLI/platforms/$platform/bin/geo" "$stage/bin/"
    cp "$CLI/platforms/$platform/bin/geo-verify" "$REPO/target/$(target_of "$platform")/release/geo-guard" "$REPO/recipes/images.toml" "$stage/new/"
    # geo carries the files of its bundle and lists each one with its SHA-256, so only the geo of that computer can write it.
    set -- bin/geo bundle emit adapters --images new/images.toml --program geo-guard=new/geo-guard --program geo-verify=new/geo-verify
    case "$platform" in
      darwin-*) (cd "$stage" && "$@") ;;
      linux-*) in_empty "$platform" "$stage" "$@" ;;
    esac
    rm -r "$stage/new"
    cp -R "$out/work/share" "$REPO/tools/release/install.sh" "$REPO/tools/release/uninstall.sh" "$stage/"
    echo "$VERSION" > "$stage/VERSION"
    # The archive names no user of this computer, and it has no Mac attributes that make Linux print a warning.
    (cd "$out/work" && COPYFILE_DISABLE=1 tar --no-xattrs --uid 0 --gid 0 --uname root --gname root -czf "$out/release/$name.tar.gz" "$name")
  done

  cd "$out/release"
  shasum -a 256 geo-*.tar.gz > SHA256SUMS
  # What the download page reads (public-web/scripts/add-release.mjs).
  VERSION="$VERSION" COMMIT="$built" node -e '
    const { readFileSync, statSync, writeFileSync } = require("node:fs");
    const files = readFileSync("SHA256SUMS", "utf8").trim().split("\n").map((line) => {
      const [sha256, file] = line.split(/\s+/);
      const platform = file.replace(`geo-${process.env.VERSION}-`, "").replace(".tar.gz", "");
      return { file, platform, kind: "terminal build", sha256, bytes: statSync(file).size, signed: false, notarized: false };
    });
    writeFileSync("release.json", JSON.stringify({ version: process.env.VERSION, commit: process.env.COMMIT, files }, null, 2) + "\n");
  '
  sed "s/@GEO_VERSION@/$VERSION/" "$REPO/tools/release/get.sh" > "$out/site/install.sh"
  say "Ready, and not published. Try the files: tools/release/check-install.sh $out"
}

# What the two container images are built from (docker/geo.Dockerfile, docker/geo-guard.Dockerfile), out of the Linux files in DIR/release:
#   DIR/images/geo         those files, unpacked
#   DIR/images/geo-guard   their licences, and a geo-guard that is built again with the public key of Geometer's licences (ADR-0070)
images() {
  [ -s "${1:-}/release/release.json" ] || stop "usage: release.sh images DIR, the DIR of 'downloads'"
  local out; out="$(cd "$1" && pwd)/images"
  [ ! -e "$out" ] || stop "$out exists already. Move it away."
  check_source
  local released; released="$(node -p "const r = require('$out/../release/release.json'); r.version === '$VERSION' ? r.commit : ''")"
  [ -n "$released" ] && same_programs "$released" || stop "the files in $1/release were not built from this source."
  build_settings "$(commit)"
  export GEO_GUARD_LICENCE_KEYS="$REPO/docker/licence-keys.txt"
  local kind arch cpu platform
  mkdir -p "$out/geo-guard/state"
  for kind in amd64=x86_64=linux-x64 arm64=aarch64=linux-arm64; do
    arch="${kind%%=*}"; platform="${kind##*=}"; cpu="${kind#*=}"; cpu="${cpu%=*}"
    say "$arch"
    mkdir -p "$out/geo/linux-$arch" "$out/geo-guard/$arch"
    tar -xzf "$out/../release/geo-$VERSION-linux-$cpu.tar.gz" -C "$out/geo/linux-$arch" --strip-components 1 --exclude '*/install.sh' --exclude '*/uninstall.sh'
    compile "$platform" -p geo-guard
    no_folder_names "$REPO/target/$(target_of "$platform")/release/geo-guard"
    cp "$REPO/target/$(target_of "$platform")/release/geo-guard" "$out/geo-guard/$arch/"
  done
  cp -R "$out/geo/linux-amd64/share" "$out/geo-guard/share"
  say "Ready: $out"
}

case "${1:-all}" in
  build) shift; build "$@" ;;
  publish) publish ;;
  downloads) shift; downloads "$@" ;;
  images) shift; images "$@" ;;
  all) build; publish ;;
  *) stop "usage: release.sh [build [platform ...] | publish | downloads DIR | images DIR]" ;;
esac
