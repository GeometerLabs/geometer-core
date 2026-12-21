# ADR-0022: TLS tool endpoints: a per-environment test CA and a TLS-terminating gateway

Status: accepted, 29 September 2026 (R11 cell chosen from onboarding failures). Implemented in
`crates/geo-tls` (new), `adapters/boundaries/gateway/src/{tls.rs,hgw.rs,main.rs}`,
`crates/geo-env/src/{tls.rs,tools.rs,runtime.rs,agents.rs}`, `crates/geo-gateway-embed/build.rs` +
`tools/zig-cc-musl.sh`, `adapters/discovery/infer/src/{endpoints.rs,compose.rs,contracts.rs}` and the
explore report in `crates/geo-host/src/explore.rs`. Evidence: the `R11-*` cases in
[r11.toml](../../qualification/cases/r11.toml). Builds on
[ADR-0006](0006-tool-world-and-recorded-models.md) (the tool world),
[ADR-0013](0013-live-exploration-through-controlled-gateways.md) (controlled gateways) and
[ADR-0018](0018-zero-configuration-onboarding.md) (inference). Plan:
[§7 item 6](../../../docs/engine/plan.md).

## Context

Four enrolled agents could not be onboarded because they call `https://` endpoints that no setting
changes: Octokit's and PyGithub's library default `https://api.github.com`
(villesau/ai-codereviewer, cirolini/genai-code-review), the constant `https://mcp.stripe.com`
(stripe/agent-toolkit), and an Action that refuses an `http` model URL ("must use HTTPS",
wardsvelds2l/pr-summary). Every tool double so far spoke plain HTTP on an internal network, so
inference reported these hosts as unresolved and stopped. The project must not be modified, and no
question may be added for the user.

## Decision

**A gateway terminates TLS for the hostnames the code calls; the environment's own CA is trusted
inside the application containers, and nowhere else.**

1. **One CA per environment** ([geo-tls](../../crates/geo-tls/src/lib.rs), rcgen with the `ring`
   provider, ECDSA P-256).
   - Created at provisioning, only when a binding is a TLS endpoint; its common name carries the
     instance id, so no two environments share a CA.
   - Valid 24 hours, starting one hour in the past (a Docker VM's clock drifts from the host's; a
     "not yet valid" certificate looks exactly like pinning).
   - **Name constrained** (critical) to exactly the hostnames the environment serves, path length 0.
     A client that trusts it accepts no certificate for any other name; OpenSSL, Node and webpki
     enforce this (unit test `verifiers_enforce_the_name_constraint_even_if_the_key_signs_another_name`).
   - The key is written to `<home>/tls/<instance>/ca.key` (0600, directory 0700) and removed at
     teardown, including failed provisioning. It exists so a later process can issue a leaf; nothing
     else reads it.
2. **Leaf certificates per gateway.** One leaf covers all hostnames of one tool or model (SAN DNS
   names, serverAuth, subject and authority key identifiers, the CA's lifetime at most). The leaf and
   its key reach the gateway by `docker create` + `docker cp` + `docker start`: not through
   arguments or the environment, which `docker inspect` shows. The CA key is never given to a
   gateway.
3. **The gateway is the existing HTTP gateway.** [hgw.rs](../../adapters/boundaries/gateway/src/hgw.rs)
   became generic over the client connection (`Stream`), so a TLS connection runs the same
   observation, footprints, faults, controlled-mode holds and doubles as a plain one. The
   rejected alternative was a TLS terminator that proxies to the plain listener on loopback: it makes
   a write to a vanished client succeed (a lost reply would be recorded as delivered) and it loses the
   peer address the actor map depends on. The R4 lost-ack live test is the regression guard.
4. **A binding on port 443 is a TLS endpoint** (`tls = true` in `tools.toml`/`[[model]]`, which means
   port 443). No schema change to `ToolBinding`/`ModelBinding` was needed. Other ports with TLS are
   refused at parse time.
5. **Trust injection, containers only** ([geo-env tls.rs](../../crates/geo-env/src/tls.rs)). Only
   application containers, at creation (never at image build, so cached images never carry a stale CA):
   - the CA certificate is copied over `/etc/ssl/certs/ca-certificates.crt` and
     `/etc/pki/tls/certs/ca-bundle.crt` (the trial network has no egress, so public roots would never
     be used), to `/usr/local/share/ca-certificates/geometer-test-ca.crt` and to `/geo-tls/ca.crt`;
   - `NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE`, `REQUESTS_CA_BUNDLE`, `CURL_CA_BUNDLE`, `GIT_SSL_CAINFO`,
     `AWS_CA_BUNDLE` and `DENO_CERT` name that file.
   No macOS keychain, `security` command or host file is touched; the live test hashes the keychains'
   certificate lists, user and admin trust settings and `/etc/ssl/cert.pem` before and after.
6. **Resolution and the closed policy are unchanged.** The provider hostnames are network aliases of
   the gateway on the internal trial network; nothing is forwarded to a real upstream (doubles and the
   scripted model answer), and every other name is NXDOMAIN from the logging resolver.
7. **What cannot be served is reported, never worked around** (gateway `/__geo/tls`, the explore
   report's `tls` section). ALPN offers `http/1.1` only.
   - A client that rejects the certificate (pinning, its own trust store): `client_rejected_certificate`
     (TLS alert), or `closed_after_handshake` when it leaves without a request.
   - HTTP/2-only clients: `h2_only`. Mutual TLS: the gateway asks for an optional client certificate;
     a presented one is `mutual_tls_presented` and the connection is refused, unverified.
   - A server name with no certificate: `unserved_server_name`, and no certificate is offered.
   A bare TCP connect (a health probe) is not a finding.
   Statically, inference does the same from source: pinning markers, client certificates and HTTP/2/gRPC
   keep the host *unresolved* with the reason; a URL with a port other than 443 does too.
8. **Zero-configuration inference** ([endpoints.rs](../../adapters/discovery/infer/src/endpoints.rs)) turns
   what it used to report as "unresolved https" into TLS endpoints, with the source and confidence of
   each fact: an https setting (`environment_variable`, certain), a client library used without a base
   URL (Octokit, PyGithub, OpenAI, Stripe clients: `source_code`, likely) and an API-looking https
   constant (`source_code`, likely). A project that lists more than two such constants is treated as a
   provider catalogue and none is bound (tiny-agents and pr-agent list backends they never call). A
   Node Action whose source insists on https (`must use HTTPS`) keeps its https input default instead
   of the usual rewrite to `http://model.example`. No new question is asked.

## Consequences

- **Build.** The gateway now links rustls with `ring`, which compiles C for the static musl target.
  The old `rust-lld`-only build needed no cross toolchain. The embed build script uses the caller's
  `CC_<triple>`; otherwise `zig cc` through [tools/zig-cc-musl.sh](../../tools/zig-cc-musl.sh) (aarch64 and
  x86_64 musl both verified), and fails with an explicit message when neither exists. `zig` is
  therefore a build prerequisite of `geo` (release scripts, clean-build check) until a pure-Rust provider
  is acceptable; it is not a runtime prerequisite.
- **Clients.** Node (fetch/undici, `https`, Octokit) and Python (urllib, `http.client` with strict
  X.509, requests, httpx) are served with no client configuration
  ([live_tls.rs](../../crates/geo-env/tests/live_tls.rs)). The JVM keystore is not populated (Deferred D25).
- **Timing.** The CA file is copied before the container starts, so there is no window without trust; the
  post-start step of an earlier design (running `update-ca-certificates`) was dropped for that reason.
- **Fidelity.** A double behind TLS is as faithful as the same double over HTTP; the TLS layer, ALPN
  behaviour and certificate validation are the test CA's, not the provider's.
- **Safety.** A leaked CA certificate is useless (name-constrained, one environment, 24 hours) and the
  key is on the host only. A container that ignores the bundle and connects elsewhere has no route.

## Alternatives rejected

- Adding the CA to a host trust store (macOS keychain): affects every process of the user; forbidden.
- A CA per host with per-environment leaves: a long-lived key and a shared trust root.
- `update-ca-certificates` after start: races the application's first request.
- Rewriting the agent's endpoint through configuration or patching the library: cannot work for a library
  default and violates "the project is never modified".
- Terminating TLS on the host or in a sidecar image (pulling nginx/haproxy): loses per-call observation
  and delivery fidelity, adds an image pull and a network dependency.

## Reconsideration triggers

A pure-Rust crypto provider mature enough to drop zig; a client class that needs HTTP/2 or JVM trust
(Deferred D25); providers whose TLS behaviour (certificate transparency, OCSP) matters to the claim.
