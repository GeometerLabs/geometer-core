#!/bin/sh
# Install (or upgrade, or roll back) Geometer into a prefix. Nothing else on
# the machine is touched: no system paths, no keychain, no admin rights.
#
#   ./install.sh [--prefix DIR] [--home DIR]      install or upgrade
#   ./install.sh [--prefix DIR] [--home DIR] --rollback
#                                                 return to the previous version and its records
#
# Upgrading keeps the previous version installed and backs the records up
# automatically before they are updated (the first time the new version opens
# them, which this script does for you).
set -eu

HERE="$(cd "$(dirname "$0")" && pwd)"
PREFIX="${GEO_PREFIX:-$HOME/.local}"
HOME_DIR="${GEO_HOME:-}"
ROLLBACK=0
while [ $# -gt 0 ]; do
  case "$1" in
    --prefix) PREFIX="$2"; shift 2 ;;
    --home) HOME_DIR="$2"; shift 2 ;;
    --rollback) ROLLBACK=1; shift ;;
    *) echo "unknown argument $1" >&2; exit 2 ;;
  esac
done
[ "$(id -u)" != 0 ] || { echo "Please run this as yourself, not as an administrator: Geometer installs for one user." >&2; exit 2; }
mkdir -p "$PREFIX"
PREFIX="$(cd "$PREFIX" && pwd)"
case "$PREFIX" in
  /|/usr|/usr/*|/bin|/sbin|/etc|/System|/System/*|/Library|/Library/*|/private/etc|/private/etc/*|/opt|/Applications)
    echo "Refusing to install into $PREFIX: pick a folder of your own (default: \$HOME/.local)." >&2; exit 2 ;;
esac
LIB="$PREFIX/lib/geometer"
# The installed geo, with --home when one was given.
geo_run() {
  if [ -n "$HOME_DIR" ]; then "$LIB/current/bin/geo" --home "$HOME_DIR" "$@"; else "$LIB/current/bin/geo" "$@"; fi
}
# geo is the program; geo-verify (checks a signed record without Geometer) and geo-guard live in the adapter bundle, which geo checks
# against its manifest, and are linked onto the PATH. Releases up to 0.1.0 also had geo-model-gateway: an upgrade takes its link away,
# and a rollback brings it back.
point_bin() {
  mkdir -p "$PREFIX/bin"
  ln -sfn "../lib/geometer/current/bin/geo" "$PREFIX/bin/geo"
  for p in geo-verify geo-guard geo-model-gateway; do
    if [ -x "$LIB/current/adapters/programs/$p" ]; then
      ln -sfn "../lib/geometer/current/adapters/programs/$p" "$PREFIX/bin/$p"
    elif [ -L "$PREFIX/bin/$p" ]; then
      rm -f "$PREFIX/bin/$p"   # the version that is active now does not have it
    fi
  done
}

if [ "$ROLLBACK" = 1 ]; then
  [ -f "$LIB/previous" ] || { echo "There is no earlier version installed to go back to. Nothing was changed."; exit 1; }
  PREV="$(cat "$LIB/previous")"
  CUR="$(basename "$(readlink "$LIB/current")")"
  [ -x "$LIB/$PREV/bin/geo" ] || { echo "The earlier version ($PREV) is no longer installed. Nothing was changed."; exit 1; }
  # Records first: if they cannot be restored, nothing else changes. An upgrade that did not change the records'
  # format made no copy of them (and needs none: the earlier version reads them as they are).
  if [ "$(cat "$LIB/previous-records" 2>/dev/null || true)" = unchanged ]; then
    echo "The last upgrade did not change your records, so none were put back; only the program goes back."
  else
    geo_run rollback
  fi
  echo unchanged > "$LIB/previous-records"
  ln -sfn "$PREV" "$LIB/current"
  echo "$CUR" > "$LIB/previous"
  point_bin
  "$LIB/current/bin/geo" bundle verify
  echo "Geometer $PREV is active again."
  exit 0
fi

CAND="$(cat "$HERE/VERSION")"
NEW="$LIB/$CAND"
mkdir -p "$LIB"
CUR=""
if [ -L "$LIB/current" ]; then CUR="$(basename "$(readlink "$LIB/current")")"; fi
# Copy beside, then switch: a failed copy leaves the working version as it was.
STAGING="$LIB/.installing-$CAND"
rm -rf "${STAGING:?}"
mkdir -p "$STAGING"
cp -R "$HERE/bin" "$HERE/adapters" "$HERE/share" "$HERE/VERSION" "$HERE/uninstall.sh" "$STAGING/"
if ! "$STAGING/bin/geo" bundle verify >/dev/null; then
  echo "This download is damaged (its adapter bundle does not match). Download it again."
  rm -rf "${STAGING:?}"
  exit 1
fi
rm -rf "${NEW:?}"
mv "$STAGING" "$NEW"
ln -sfn "$CAND" "$LIB/current"
if [ -n "$CUR" ] && [ "$CUR" != "$CAND" ]; then echo "$CUR" > "$LIB/previous"; fi
point_bin
# Open the records once now, so an upgrade (backup, then migration) happens
# here, with its outcome shown, rather than at the first check.
RECORDS="${HOME_DIR:-${GEO_HOME:-$HOME/.geometer-host}}"
COPIES_BEFORE="$(ls "$RECORDS/backups" 2>/dev/null | wc -l | tr -d ' ')"
# Docker is handled apart below: it is the one thing a new computer usually lacks, and it has its own offer.
DOCTOR_OUT="$(geo_run doctor --quiet 2>&1)" && DOCTOR_OK=1 || DOCTOR_OK=0
DOCKER_NEEDED=0
case "$DOCTOR_OUT" in *"needs you  Docker:"*) DOCKER_NEEDED=1 ;; esac
OTHER_OUT="$(printf '%s\n' "$DOCTOR_OUT" | grep -v '^needs you  Docker:' || true)"
[ -z "$OTHER_OUT" ] || printf '%s\n' "$OTHER_OUT"
COPIES_AFTER="$(ls "$RECORDS/backups" 2>/dev/null | wc -l | tr -d ' ')"
if [ -n "$CUR" ] && [ "$CUR" != "$CAND" ]; then
  # Remember whether this upgrade made a copy of the records (it does when their format changes).
  if [ "$COPIES_AFTER" -gt "$COPIES_BEFORE" ]; then echo restore > "$LIB/previous-records"; else echo unchanged > "$LIB/previous-records"; fi
fi
if [ -n "$CUR" ] && [ "$CUR" != "$CAND" ]; then
  echo "Geometer upgraded from $CUR to $CAND. To go back to $CUR and your earlier records, run this installer again with --rollback."
else
  echo "Geometer $CAND installed in $PREFIX (run $PREFIX/bin/geo)."
fi
if [ "$DOCTOR_OK" = 0 ] && [ -n "$OTHER_OUT" ]; then
  echo "Geometer reported a problem above. Nothing of yours was lost. Next: run '$PREFIX/bin/geo doctor' for details."
fi
case ":$PATH:" in
  *":$PREFIX/bin:"*) ;;
  *)
    case "${SHELL:-}" in */zsh) RC='~/.zshrc' ;; */bash) RC='~/.bashrc' ;; *) RC='~/.profile' ;; esac
    echo "The command 'geo' will not be found until $PREFIX/bin is on your PATH. Run this once, then open a new terminal:"
    echo "  echo 'export PATH=\"$PREFIX/bin:\$PATH\"' >> $RC" ;;
esac
# The demo and Studio need no Docker. The tests of an agent run in containers, so Docker is the one thing that a new computer can lack.
# One offer, never a surprise: in a terminal the setup shows its exact commands and asks first; in a script or a pipe, only the one
# command is printed.
if [ "$DOCKER_NEEDED" = 1 ]; then
  FIXCMD="$PREFIX/bin/geo"
  [ -z "$HOME_DIR" ] || FIXCMD="$FIXCMD --home $HOME_DIR"
  FIXCMD="$FIXCMD doctor --fix"
  if [ -t 0 ] && [ -t 1 ] && [ -z "${CI:-}" ]; then
    echo ""
    echo "The demo and Studio work now. To test an agent, Geometer needs Docker (or Colima), and it is not ready on this computer. Setting it up now: you will see the exact commands first, and nothing runs until you say yes."
    geo_run doctor --fix || true
  else
    echo ""
    echo "The demo and Studio work now. One more step before you test an agent: Geometer needs Docker (or Colima) for that, and it is not ready on this computer. Run this in a terminal; it shows the exact commands and asks before it runs them:"
    echo "  $FIXCMD"
  fi
fi
