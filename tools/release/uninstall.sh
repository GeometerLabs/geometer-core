#!/bin/sh
# Remove Geometer from a prefix. Your records (checks, findings, kept checks)
# stay where they are unless you add --purge-records.
#
#   uninstall.sh [--prefix DIR] [--home DIR] [--purge-records]
set -eu
PREFIX="${GEO_PREFIX:-$HOME/.local}"
HOME_DIR="${GEO_HOME:-$HOME/.geometer-host}"
PURGE=0
while [ $# -gt 0 ]; do
  case "$1" in
    --prefix) PREFIX="$2"; shift 2 ;;
    --home) HOME_DIR="$2"; shift 2 ;;
    --purge-records) PURGE=1; shift ;;
    *) echo "unknown argument $1" >&2; exit 2 ;;
  esac
done
case "$PREFIX" in ""|/|/usr|/usr/*|/bin|/sbin|/System|/System/*|/Library|/Library/*|/Applications) echo "Refusing to work in $PREFIX." >&2; exit 2 ;; esac
LIB="$PREFIX/lib/geometer"
[ -d "$LIB" ] || { echo "Geometer is not installed in $PREFIX."; exit 0; }
# A check's worker keeps running after the result while it saves the problems' replays, with its
# environment up and the records locked. Stop this install's workers first, so the cleanup below can
# remove what they used (a worker whose result is out exits at once on a stop signal).
WORKERS="$(ps -axo pid=,command= 2>/dev/null | grep -F -e "$PREFIX/bin/geo app worker" -e "$LIB/" | grep -F "app worker" | awk '{print $1}' || true)"
if [ -n "$WORKERS" ]; then
  for pid in $WORKERS; do kill -TERM "$pid" 2>/dev/null || true; done
  i=0
  while [ $i -lt 20 ]; do
    alive=0
    for pid in $WORKERS; do kill -0 "$pid" 2>/dev/null && alive=1; done
    [ "$alive" = 1 ] || break
    sleep 0.5; i=$((i + 1))
  done
  echo "Stopped Geometer's background work (a check was still saving its replays)."
fi
# Ownership cleanup first: containers, networks and images Geometer created
# (identified by its ownership labels; nothing else is touched).
if [ -x "$LIB/current/bin/geo" ] && [ -d "$HOME_DIR" ]; then
  "$LIB/current/bin/geo" --home "$HOME_DIR" gc || echo "(could not clean up containers: is Docker running? Run 'geo gc' later if any remain.)"
fi
# A Guard started from this install is its own process and outlives geo; once the install is gone
# nothing could manage it (approve, stop, kill switch), so stop it now, and say so.
STOPPED=0
for pf in "$HOME_DIR"/guard/*/*/guard.pid; do
  [ -f "$pf" ] || continue
  pid="$(cat "$pf" 2>/dev/null || true)"
  case "$pid" in ""|*[!0-9]*) continue ;; esac
  # Only a process that really is geo-guard (the pid may have been reused).
  # (/proc where there is one: Linux, including Alpine's minimal ps that has no -p.)
  if { if [ -r "/proc/$pid/cmdline" ]; then tr '\0' ' ' < "/proc/$pid/cmdline"; else ps -p "$pid" -o command= 2>/dev/null; fi; } | grep -q "geo-guard"; then
    kill -TERM "$pid" 2>/dev/null && STOPPED=$((STOPPED + 1))
  fi
done
[ "$STOPPED" = 0 ] || echo "Stopped $STOPPED running Guard process(es): with Geometer removed, nothing could manage them. Agents pointed at Guard will no longer be watched."
rm -rf "${LIB:?}"
for p in geo geo-verify geo-guard geo-model-gateway; do
  if [ -L "$PREFIX/bin/$p" ]; then rm -f "$PREFIX/bin/$p"; fi
done
if [ "$PURGE" = 1 ]; then
  rm -rf "${HOME_DIR:?}"
  echo "Geometer and its records ($HOME_DIR) were removed."
else
  echo "Geometer was removed. Your records are still in $HOME_DIR (add --purge-records to delete them)."
fi
