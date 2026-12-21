# ADR-0071: A local partner opens the panel on Geometer's partner server with a one-use ticket fleet signs with the licence key

Status: **accepted and built on branch `partner-join-14nov` (14 November 2026), the owner's decision 53** (workspace
[implementation plan](../../../docs/plans/implementation-plan.md), decision 53; [release-flow-gaps.md](../../../docs/plans/release-flow-gaps.md),
batch 1): "Joining is open to anyone … the panel on Geometer's partner server opens with the same sign-in." Nothing is deployed and nothing ran
against a real Firebase, fleet or partner server.

Code: fleet `apps/fleet/src/panel-ticket.ts` (`mintPanelTicket`, `signPanelTicket`), `src/auth-api.ts` (`POST /v1/me/panel-ticket`),
`src/partner-programme.ts` (who may have one), `src/config.ts` (`partners.panel`); test `test/partner-join.test.ts` and the fixed vector
`test/fixtures/panel-ticket-vector.json`. The agents repository (branch `partner-join-14nov`): `bundle/panel/fleet-signin.ts` (`checkTicket`,
`createTicketLedger`, `readFleetIdentity`), `bundle/panel/server.ts` (`/signin/...`), `bundle/panel/accounts.ts` (`fromFleet`, `linkFleet`); test
`bundle/panel/test/fleet-signin.test.ts`, which checks fleet's vector byte for byte.

## Context

- A person signs in on geometer.dev with Firebase (phone or Google) and swaps the Firebase ID token for fleet's own token (RS256, audience
  `geometer-account`, 24 hours; [B43](../../apps/fleet/README.md)). Until now the panel on Geometer's partner server knew nothing of that sign-in: a
  partner got in only through an invitation link the owner made on the server's command line, and had no way back from a forgotten passphrase.
- The panel is plain HTML with no script, and on the partner server it holds people's accounts in an encrypted store. It never calls fleet, and it does
  not hold the deployment key (only the ops container does).
- What a paired server and fleet already share: the public half of fleet's **licence key** (Ed25519), pinned in `geometer.json` `licence.keys` at
  `init` and used by the bundle and Guard to check leases ([ADR-0059](0059-fleet-licence-lease-and-service-counts.md),
  [ADR-0062](0062-guard-licence-lease.md)). The panel container mounts `geometer.json` read-only.

## Decisions

1. **A separate, short-lived ticket; never the account token.** Fleet's account token is a bearer for fleet's own API, lasts a day and is kept by a
   browser page; it is never sent to or accepted by the panel. Fleet mints a ticket for one partner and one server on request (`POST /v1/me/panel-ticket`,
   with the account token), only for a partner, read from the records, who is not paused.
2. **Signed with the licence key, in the lease's shape, with its own prefix.** `gp1.<kid>.<payload>.<sig>`: kid is the first 8 bytes of SHA-256 over
   the raw public key (16 hex), the payload is canonical JSON in base64url with no padding, and the signature is Ed25519 over the ASCII bytes
   `gp1.<kid>.<payload>`. The prefix is inside the signed bytes, so a ticket can never pass as a lease (`gl1`) or an extension (`gx1`), nor either as a
   ticket. Guard and the lease checkers are not changed: they refuse any prefix but their own. Reusing the key means no new secret on fleet or on the
   server, and the server checks offline.
3. **The payload holds ids and numbers only**: `v` 1, `kind` `"panel"`, `aud` the partner server's deployment id in fleet (`partners.panel.deployment`),
   `sub` the partner id, `jti` 128 random bits, `iat` and `exp` (`partners.panel.ticket_seconds`, 300 by default, at most 900). No name or contact: the
   panel asks the name on the first visit, and the role is always `partner`.
4. **The panel's checks**: the shape; a kid among the pinned keys; the signature over the exact bytes; then the payload: `kind`, `aud` equal to this
   server's id in fleet (`fleet.deploymentId`, else `id`), `iat` not more than a minute ahead, `exp` not more than a minute past, and no ticket that
   claims to live longer than 15 minutes. **One use**: the `jti` is spent on the first successful sign-in and remembered, hashed, in the panel's
   encrypted store until the ticket would have run out.
5. **The browser flow keeps the panel's rules.** The account page opens `<panel>/signin/<ticket>` (a GET that spends nothing, so a link preview cannot
   burn it); its button is a same-origin POST carrying the panel's own CSRF token, which spends the ticket and sets the panel's usual session cookie
   (SameSite=Strict, so it is set and sent on same-origin requests only). The panel's log blanks the path, Caddy keeps no access log, and pages send no
   referrer.
6. **One panel account per fleet partner id**, made on the first visit, role `partner`, with no passphrase. The role model is unchanged: a partner sees
   only the shops whose `owner.json` (or a handover's `assignment.json`) names their account. An invited partner moves over with `geometer panel
   link-partner <handle> <partner-id>`, which keeps the account and its shops, removes the passphrase and ends its sessions.
7. **Only on Geometer's partner server, only for partners.** In `own` mode the route is a 404, and a builder's server keeps invitations and
   passphrases. A shop owner never signs in this way: owners keep their own view's setup QR and passkey.

## Consequences

- A partner who is paused in fleet gets no new ticket; a panel session opened before the pause lasts until it ends (at most 12 hours) unless whoever
  runs the server ends it (`geometer panel signout <handle>`). The panel learning of pauses sooner (fleet's heartbeat answer listing them) is deferred
  ([D96](../Deferred.md)).
- The licence key now also opens partners' panel accounts. Its theft already meant forged leases; it is guarded the same way (a file on fleet, never
  printed), and rotating it means pinning the new public half on the partner server, as for leases.
- A shop a partner sets up on the partner server still needs the owner's `shop plan` in fleet before its lease lists it ([D96](../Deferred.md)).

## Source and evidence

`apps/fleet/test/partner-join.test.ts` (the ticket's claims, its signature with the published RFC 8032 key, five minutes, refusals for a person who has
not joined, a builder and a paused partner, nothing in the log) and the fixed vector; the agents repository's `bundle/panel/test/fleet-signin.test.ts`
(the vector, every refusal, one use, one account per partner id, own mode refusing it, the move of an invited partner). Not run: a deployed fleet and
partner server, a real Firebase sign-in, a phone.

## Reconsideration triggers

- The panel needs to call fleet anyway (then a code exchange with the deployment key could replace the ticket).
- More than one partner server: the ticket's `aud` already names one; fleet's `partners.panel` would become a list.
- The licence key is rotated: check the partner server pinned the new half before the old one goes.
