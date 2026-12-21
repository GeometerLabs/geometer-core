#!/bin/sh
# A C compiler for the gateway's static musl targets when no cross toolchain is configured.
# The gateway links rustls with the ring provider (R11, ADR-0022), and ring compiles a little C
# and assembly; `zig cc` cross-compiles it from any host with no sysroot. crates/geo-gateway-embed's
# build script points CC_<triple> here only when the caller has not set one and `zig` is on PATH.
# cc-rs passes `--target=<arch>-unknown-linux-musl`; zig wants `<arch>-linux-musl`.
target=""
n=$#
while [ "$n" -gt 0 ]; do
    a="$1"
    shift
    case "$a" in
        --target=*) target="${a#--target=}" ;;
        *) set -- "$@" "$a" ;;
    esac
    n=$((n - 1))
done
[ -n "$target" ] || target="$(uname -m)-unknown-linux-musl"
exec zig cc -target "$(printf '%s' "$target" | sed 's/-unknown-linux-musl/-linux-musl/')" "$@"
