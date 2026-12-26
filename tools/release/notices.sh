#!/usr/bin/env bash
# The licences and the parts lists of the downloads, with open-source tools only: cargo-deny (stops at a licence that deny.toml does not
# allow, or that nobody can identify), cargo-about (the texts of the notices) and cargo-cyclonedx (one parts list, an SBOM, for each program).
#
#   tools/release/notices.sh DIR VERSION
#
# Writes LICENSE, NOTICE, THIRD_PARTY_NOTICES.txt and sbom-<program>.cdx.json into DIR. A tool that is missing is installed with cargo into
# $GEO_RELEASE_TOOLS (default ~/.cache/geometer-release-tools), not on the system.
set -euo pipefail

[ $# = 2 ] || { echo "usage: notices.sh DIR VERSION" >&2; exit 2; }
HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
mkdir -p "$1"; OUT="$(cd "$1" && pwd)"; VERSION="$2"
TOOLS="${GEO_RELEASE_TOOLS:-$HOME/.cache/geometer-release-tools}"
export PATH="$TOOLS/bin:$PATH"

need() { # tool, then more arguments for cargo install
  local tool="$1"; shift
  command -v "$tool" >/dev/null 2>&1 && return
  echo "   installing $tool (open source) into $TOOLS"
  CARGO_INCREMENTAL=0 cargo install "$tool" --locked --root "$TOOLS" --target-dir "$TOOLS/target" "$@" >/dev/null
  rm -rf "${TOOLS:?}/target"
}
need cargo-deny
need cargo-about --features cli
need cargo-cyclonedx

cd "$REPO"
cargo deny --config "$HERE/deny.toml" check licenses >/dev/null 2>&1 \
  || { echo "a licence is not allowed or not known. See: cargo deny --config tools/release/deny.toml check licenses" >&2; exit 1; }

cp LICENSE NOTICE "$OUT/"
{
  cat <<TEXT
Geometer $VERSION: third-party notices

Geometer's own programs are open source under the Apache License, Version 2.0 (LICENSE and NOTICE in this folder). They contain the
open-source parts below, and each part keeps its own licence.

Not in this download: the container images that Geometer pulls to run your project (Node, Python, PostgreSQL, Redis and others; the list is
adapters/images.toml), and Docker or another container runtime, which you install under its own terms.

################################################################################
Rust libraries in geo, geo-guard and geo-verify
################################################################################
TEXT
  cargo about generate --workspace -c "$HERE/about.toml" "$HERE/about.hbs" 2>/dev/null
  cat <<TEXT

################################################################################
The font DM Sans, in Geometer Studio (part of geo)
################################################################################
TEXT
  cat apps/cli/src/studio/fonts/OFL.txt
} > "$OUT/THIRD_PARTY_NOTICES.txt"

# cargo-cyclonedx writes its file beside every member of the workspace, so the name is one that nothing else in the repository has.
sbom() { # program, folder of its crate
  cargo cyclonedx --manifest-path "$2/Cargo.toml" --format json --spec-version 1.5 --override-filename geometer-release-sbom >/dev/null 2>&1
  sed "s|$REPO|/src|g" "$2/geometer-release-sbom.json" > "$OUT/sbom-$1.cdx.json"   # without the folder names of this computer
}
sbom geo apps/cli
sbom geo-guard adapters/boundaries/guard
sbom geo-verify crates/geo-verify
find . -name geometer-release-sbom.json -not -path "./target/*" -delete
echo "   notices: $(wc -c < "$OUT/THIRD_PARTY_NOTICES.txt" | tr -d ' ') bytes; parts lists: $(ls "$OUT" | grep -c '^sbom-')"
