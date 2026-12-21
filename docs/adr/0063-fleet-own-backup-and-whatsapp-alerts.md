# ADR-0063: Fleet's own database backup, and WhatsApp alerts as template messages

Status: **accepted (8 November 2026); built and tested against fakes on this machine. Nothing was run against Google or Meta,
and nothing in `deploy/infrastructure` was planned or applied.** No qualification case was run and
`qualification/status.toml` is unchanged. Items left open are in [Deferred](../Deferred.md), D84.

## Context

- Fleet's SQLite (`fleet.db`: partners, plans, balances, invoices, leases, badges) lived only on its VM's data disk. A lost disk
  lost the money records (Deferred D79, item 6). The agents bundle already backs up shops' records; fleet's own had nothing.
- Fleet will run IPv6-only behind Cloudflare (D79, 8 November). Zoho's SMTP has no IPv6 address, so mail cannot leave the VM.
  Meta's WhatsApp Cloud API (`graph.facebook.com`) and Google Cloud Storage both have IPv6, and partners are WhatsApp-first.

## Decision

**Backup.**

1. A nightly copy by SQLite's online backup (`node:sqlite` `backup`), checked with `integrity_check`, counted per table, gzipped,
   **age-encrypted** and put in a Cloud Storage bucket with two objects: the encrypted file and a manifest (hash, schema version,
   rows per table: counts only).
2. **Encryption is age (X25519), written with `node:crypto` and no dependency** (a port of the bundle's, now taking several
   recipients). Reasons: one format the owner can open with the standard `age` tool on any machine; the code already exists and is
   tested; no new dependency in a service that has none.
3. **The copy is encrypted to two recipients: a key whose identity is a secret file on the VM (Secret Manager, `fleet-backup-identity`),
   and the owner's offline key.** The weekly drill must decrypt, so the bundle's "secret key never on the server" cannot hold here
   (the bundle's drill restores from Litestream, not from the encrypted snapshots). What encryption protects is the copy in the bucket
   (a leaked grant, a bucket mistake, a Google-side exposure). The VM already holds the plaintext database, so a key on the VM gives
   up nothing the VM has not got; the offline key means a rebuild never depends on the VM.
4. **No key file, ever.** The bucket is reached with the VM's own metadata-server token (the code fleet already uses for Firestore).
   The VM's account may **create and read** objects (`objectCreator`, `objectViewer`) and nothing else: it cannot delete or replace
   (each put says "only if it does not exist"). The bucket's **lifecycle rule** deletes copies after 31 days (30 kept), so fleet
   deletes nothing and a taken-over fleet cannot erase its backups.
5. **A weekly drill** restores the newest copy into `data_dir/backup-work` (the container's root is read-only), checks its hash
   against the manifest, decrypts, opens it read-only (never through `openStore`, which would migrate it), runs `integrity_check`,
   and compares schema version and rows per table with the manifest.
6. **Fleet's own alerts** (copy failed, copy late over 36 hours, drill failed, drill overdue over 8 days; the two limits are the
   existing `snapshot_stale_after_s` and `drill_stale_after_s`) are not incidents: an incident belongs to a deployment, and a
   stand-in deployment would raise `heartbeat_missing` against itself and touch live days. They are notices with no incident, sent
   to the notifiers, once, again after 24 hours while true, and once on recovery. What was said is in the `settings` table, as is the last run,
   so a restart neither repeats nor skips a run.

**WhatsApp.**

7. A notifier sends **utility template messages**, because alerts leave outside the 24-hour window. **Three templates, not one per
   rule and not one bare `{{1}}`:** `geometer_alert_opened` (where, what happened, the one thing to try), `geometer_alert_recovered`,
   `geometer_licence_notice`. A body that is only a slot is refused by Meta; one template per rule is twenty approvals and a new
   approval for every wording change. Fixed frame plus short slots is approved once and the wording lives in code.
8. **The slots come from a short `brief`, never from `Notice.text`**: one sentence each from counts, ids and the rule, so no customer
   data and no free text (a waiver's note is left out). The long text has newlines and shell commands, which a slot may not hold.
9. A partner may have an optional **WhatsApp number**. An alert about a shop goes to its partner's number; one about a whole server to
   every partner on it who has one. **WhatsApp when it is set, otherwise the existing notifiers**: mail steps aside for that notice.
   Geometer's own numbers (`copy_to`) are sent every notice, and fleet's own alerts reach only them.
10. The phone number id and access token are secret files; the Graph API version is a setting.

## Consequences

- Fleet's data has a restore: `backup restore latest <file>`, and the runbook's "fleet's data disk too" row now says so. The bucket
  costs pennies (US free-tier region).
- **If WhatsApp gives up on a partner's alert, that alert is not also mailed** (the mail delivery was marked done). Retries can
  re-send to a number that already got it when another number failed. Both are in D84.
- Anyone with the VM can read its backups; that was already true of its database.
- Languages other than English wait for a native review; the config refuses another `language` until then.
- Changing encryption later means a new recipient list: old copies stay readable by the keys they were made for.
