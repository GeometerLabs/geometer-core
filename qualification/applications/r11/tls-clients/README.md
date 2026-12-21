# R11 TLS clients fixture

Small clients that call `https://api.github.com` (a hostname the environment answers with a
TLS-terminating gateway and a recording double) with the HTTP stacks agents actually use, one after
another, plus clients Geometer must *report* rather than serve: a pinned certificate, an HTTP/2-only
client, an unknown https host. Used by `crates/geo-env/tests/live_tls.rs` (`-- --ignored`). Each
client prints one JSON line: `{"client": ..., "ok": true|false, ...}`.
