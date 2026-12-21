# ADR-0048: The earned-autonomy workspace — trust file, authority levels and the certificate at the centre

**Superseded in part by [ADR-0065](0065-remove-workspace-app-releases-for-builders.md) (9 November 2026):** the workspace's rooms, trust file and certificate central were removed; the host's trust, authority and certificate logic stays behind `geo status`, `geo assessment` and the local API (Deferred D86 item 2: granting a level has no command).

Status: accepted (implemented), 23 October 2026. Phases 1 and 2 of the plan and the local parts of phase 3 are
built; the hosted parts are deferred (see "Implementation" and "Amendments made during the build" below).

- **Owner's direction (23 October).** "Earn your agents the right to act." Implement the earned autonomy UX plan;
  make it visually beautiful, clean, trustworthy and intuitive, with 3D only where it helps; easy enough for an
  executive that it is easy for an engineer; keep the terminal and testing details (network calls, Docker runs, CPU)
  in a hidden view anyone can expand. "There can be more abstraction … as long as engine and functionalities are
  working fine UX and supporting changes may be done freely."
- **Product direction.** Workspace [docs/old_archive/plans/earned-autonomy-ux.md](../../../docs/old_archive/plans/earned-autonomy-ux.md)
  and company doctrine v3.4.
- **Supersedes.** The navigation, motion and "logs always open" parts of [ADR-0047](0047-desktop-design-language.md).
  Its tokens, accessibility baseline, plain wording and the execution trace stay.

## Context

The workspace was organised around the engine (Explore, Guard, Prove): 11 navigation destinations, the assessment
report as the last item, and no screen for what an agent may do. The new positioning sells the unlocked outcome:
evidence that lets a team ship an agent, sell it and widen what it may do, with people granting each step. The plan
rates today's app about 4/10 for an engineer finding a bug and 7/10 for the trust job, because launch owners,
reviewers, customers' reviewers and executives have no path.

## Decisions

1. **Information architecture.** Home lists projects, each with its agents as cards. A project is a *trust file*
   with five rooms: **Overview** (the agent cards), **Authority** (the autonomy map), **Proving ground** (situation
   map, checks as missions, problems with the replay theatre, rules, history, practice levels), **Live** (Guard) and
   **Certificate** (the certificate studio and the record). **This computer** (model, Docker) stays at the bottom of
   the navigation. Old hash routes (`#/p/{id}/checks/…`, `problems/…`, `rules`, `history`, `guard`, `prove`,
   `reports`, `terminal`) keep working and open inside their room.
2. **Lenses.** A "View as" switch (Build, Launch, Review; Leadership once grants exist) reorders the same evidence
   for each reader. It is a reading aid, not access control: the local app has no accounts, so names typed into it
   are recorded as typed, never as verified identities.
3. **Under the hood.** Raw telemetry moves into a drawer outside `<main>`, closed by default and one click away from
   every screen: what Geometer is doing on this computer (its own process, the processes and containers it started,
   CPU as cores and memory, the network activity it can see, labelled by who made it), the live log and the
   terminal. It polls only while open and never shows environment variables or secrets. It says what it cannot see
   (image pulls happen in the Docker daemon; agent containers' traffic is shown as container I/O). Scope, unknowns,
   what was not checked, failed replays and unsupported parts stay in the main view; only raw telemetry is hidden.
   This replaces ADR-0047's "logs stay open on the page" for raw telemetry only.
4. **Autonomy levels, per tool operation.** Guard enforces per tool, so authority is granted per operation (for
   example `payments.refund`) and covers every agent that calls that tool through Guard; the Authority room says so.

   | Level | Name | Guard configuration |
   | --- | --- | --- |
   | 0 | Not started | No Guard for the tool, or the operation is outside its routes |
   | 1 | Shadow only | The tool's Guard watches: it records what it would have done |
   | 2 | Ask every time | Guard enforces; every call of the operation needs an approval (a call-bound approval with threshold 0) |
   | 3 | Ask above a limit | Guard enforces; calls above the limit need an approval (call-bound approval at the limit) |
   | 4 | Act, checked afterwards | Guard enforces a spend cap at the limit; the host samples allowed calls into a "check afterwards" queue (Guard has no sampling of its own) |
   | 5 | Act alone within limits | Guard enforces a spend cap at the limit; no sampling |

   Grant-derived configuration (reviewed activations by the named granter, limits) lives under the host's
   `guard/<project>/authority/`, never in the project's `.geometer/` files, and is applied with the existing
   setup, promote and rollout functions. Without a Guard for the tool, a grant is recorded as "granted, not
   enforced" and the trust file says so.
5. **Grants are evidence.** A grant is a new contract kind, `AuthorityGrant` (Rust, TypeScript, Python, with contract
   tests), stored by the host and added to the Prove record: action, level, limit, owner as typed, granted and
   expiry times, note, the conditions as the granter saw them (and how many were unmet), and the Guard bundle it
   produced. A grant made with unmet conditions is allowed and recorded as such. Leadership ceilings are recorded the
   same way; no evidence lifts a ceiling.
6. **Expiry reverts.** Every grant has an expiry chosen by the granter. At expiry the operation returns to the level
   of the previous active grant (or level 1, shadow, when Guard is set up, otherwise 0), with a notice from seven
   days before. This executes the granter's own recorded instruction; it is not an automated judgement.
7. **Step-down on a breach is automatic; trends are not.** Doctrine §3 says a trend alert never changes authority on
   its own. A *breach* is different: a confirmed break of a rule governing the operation in production (a Prove
   incident for that rule), or a kept check for that rule reproducing after the grant. A breach lowers the operation
   one level at once, records why, and only a new grant raises it again. Everything that needs judgement is shown to
   a person instead.
8. **The situation map** has one row per effectful tool operation and one column per fault class the engine
   offers: normal, lost reply, lost request, partial effect, lost acknowledgement, crash and restart. (Duplicate
   delivery is not a live fault class, Deferred D31; ordering is explored by the search, not a fault class.) Cells
   come from stored explore reports and findings: tried with the rule held, a rule broke, not tried yet, or does not
   apply. Each cell is a coarse summary and says so; the map is never reduced to a percentage.
9. **"Drop a fault"** has two labelled forms: *exact* (a recorded finding's forced schedule with one fault choice
   changed, then replayed: "this exact call") and *bounded* (an exploration restricted to one fault class at one
   tool: "tried at this tool"). Neither writes into `.geometer/`.
10. **Backtests report their gaps.** A proposed limit is replayed over recorded Guard decisions; calls without a
    recorded amount are counted and named, never silently skipped.
11. **The approval card** offers approve once, approve up to an amount for a time (Guard's existing time-limited
    exception), and deny with a reason. It says "reason sent to the agent" only when Guard returns it; otherwise
    "reason recorded". Editing a call's arguments is deferred unless Guard can dispatch edited arguments.
12. **The certificate studio**: draft (unsigned, never exported as a certificate), issue (the existing assessment
    report), share (the existing export plus an `index.html` reader page and a word fingerprint of the digest), and
    track (applicability compares the issued subject revision with the current one and offers a recheck). Grants
    and typed names stay out of a certificate unless someone chooses to include them.
13. **Visual language.** The instrument: enamel (cream), paper, ink, signal green for actions only, blued steel for
    "held under test", brass hairlines for engraving, coral for a broken rule, amber for unknown. The three
    certificate axes are *gauges* (never merged, never a padlock). Each agent gets an emblem, a small polyhedron
    drawn in dependency-free SVG from its identity, which turns only while dragged. The certificate tilts with the
    pointer. 3D never carries meaning on its own and is static with reduced motion.
14. **Motion amendment.** Kept: motion only from a person's action or a real state change, no entrances on load, no
    loops except the "now" marker while work runs, at most 320 ms, reduced motion honoured. Added: *played
    sequences* (the replay theatre and clips) may run longer at the person's pace, with pause, scrub and step
    controls; scrubbing back is navigation and never shows an effect being undone. State reveals (fog lifting on the
    map, a level changing) animate once within 320 ms. No celebration of a pass.

## Consequences

- The host gains routes for the trust summary, launch boards, authority, backtests, scoped approvals, targeted
  situations, clips, activity and the certificate draft (appendix). Existing routes keep their shapes.
- The browser, design-screen and screen-level qualification cases (R10, R13, R15, R16, R19) must be re-run with
  updated expectations.
- Phase 3 of the plan is built only where it is local: the zoomable fleet view and a dated export for auditors. The
  hosted trust page, shared sign-offs, reviewer comments and questionnaire answers stay deferred (Deferred D51).

## Implementation

Built on branch `earned-autonomy-ui`. What the host and the workspace do is in
[Explanation §48](../Explanation.md#48-earned-autonomy-workspace-adr-0048); what is not built or not shown is in
[Deferred D51](../Deferred.md#d51--earned-autonomy-workspace-limits-adr-0048). The appendix below is the contract as
proposed; where the build added fields (for example `attention` and `generated_ms` on the authority view, `notes` on
the trust view, `absent` on the audit export, `GET`/`POST …/confirmations`, `GET`/`POST /api/practice`) they are
described in the Explanation, not here.

## Amendments made during the build

1. **Decision 7: an automatic step-down never goes below level 2.** The table in decision 4 would have taken level 2
   to level 1 on a breach. Level 1 only watches, so that would remove the "ask every time" approval and loosen what
   Guard checks at the moment something went wrong. A breach at level 2 therefore lowers nothing and adds a line to the
   authority view's `attention` list ("… is already at its most supervised level, so nothing was lowered; a person
   should look."). A breach at level 3 or above still lowers one level. A step-down also never switches Guard's mode
   back to watching, and a person's own promote is kept.
2. **Decision 4: the baseline.** In the authority model a routed Guard that is set up is the baseline, level 1
   ("watch"); `enforced` says whether a level's configuration is in force on the running Guard and is false while
   Guard is stopped.
3. **Decision 11: deny reasons are recorded, not delivered.** Guard's approval request has no reason field, so
   `reason_delivered` is always false and the workspace says "reason recorded". Editing a call's arguments is not built.
4. **Decision 12: preview.** `report.html?view=1` serves the report inline with `frame-ancestors 'self'` and
   `X-Frame-Options: SAMEORIGIN`, still sandboxed and script-free, so the studio's "Preview as a reviewer" can frame it.
   Clips keep `X-Frame-Options: DENY`.
5. **Audit export.** The date cuts certificates and Guard's summary. Prove's evidence and the authority records
   (`authority/records.json`, and `authority/levels.json` when anything is recorded) are exported whole.
6. **Hosted parts are deferred.** The hosted trust page, shared sign-offs, reviewer comments and questionnaire answers
   are not built (Deferred D51), as the Consequences section already said they would not be.
7. **Authority reads write.** Expiry, step-downs and sampling are applied lazily when authority is read, so reading
   the trust summary can write (Deferred D51).

## Appendix: host routes and shapes

All routes are same-origin, cookie-authenticated, JSON in and out, like the existing ones. Times are milliseconds
since the epoch. Words are plain sentences meant for people; ids are stable.

### `GET /api/projects/{id}/trust` → `TrustView`

```ts
interface TrustView {
  project: { id: string; name: string; root: string; revision: string | null };
  generated_ms: number;
  agents: TrustAgent[];            // at least one; kind "project" when no agent could be identified
  actions: TrustAction[];          // effectful tool operations from the tool contracts
  gauges: TrustGauges;             // the latest check, report and applicability, never merged
  next: NextStep;                  // the single next step
  situations: SituationMap | null; // null before any exploration
  counts: { checks: number; open_problems: number; kept_checks: number; reports: number };
}
interface TrustAgent {
  id: string; name: string; kind: "agent" | "project";
  tasks: string[]; tools: string[]; open_problems: number; last_checked_ms: number | null;
}
interface TrustAction {
  id: string;                      // "payments.refund"
  tool: string; operation: string; plain: string;  // plain: "Refund (payments)"
  amount_field: string | null; agents: string[];
  rules: { id: string; plain: string; state: string }[];
  guard: { set_up: boolean; mode: "none" | "watching" | "enforcing"; words: string };
  level: { current: 0 | 1 | 2 | 3 | 4 | 5; limit: string | null; enforced: boolean;
           grant: GrantSummary | null; review_due: boolean };
  ceiling: { max_level: number; limit: string | null; set_by: string; at_ms: number } | null;
  next_level: { level: number; conditions: Condition[]; ready: boolean } | null;
}
interface GrantSummary { id: string; level: number; limit: string | null; owner: string;
                         granted_ms: number; expires_ms: number; conditions_unmet: number }
interface Condition {
  id: string; template: string; plain: string;
  state: "met" | "missing" | "unknown" | "not_enough_evidence" | "waived";
  evidence: string | null;         // plain words, with counts and budget where relevant
  link: string | null;             // a workspace hash route to the evidence
  waived?: { by: string; reason: string; at_ms: number };
}
interface TrustGauges {
  assessment:    { state: "none" | "found_problems" | "held" | "incomplete"; words: string; check: string | null; at_ms: number | null };
  integrity:     { state: "none" | "draft" | "signed" | "invalid"; words: string; report: string | null; at_ms: number | null };
  applicability: { state: "none" | "current" | "changed" | "unknown"; words: string; issued_for: string | null; current: string | null };
}
interface NextStep { kind: string; words: string; label: string; link: string; why?: string }
interface SituationMap {
  columns: { id: "normal" | "lost_reply" | "lost_request" | "partial_effect" | "ack_loss" | "crash"; plain: string }[];
  rows: { id: string; tool: string; operation: string; plain: string; cells: SituationCell[] }[];
  beyond: string[];                // what the map does not model, in words
  from_check: string | null; at_ms: number | null;
}
interface SituationCell {
  column: string; state: "held" | "broke" | "untried" | "not_applicable";
  runs: number; problem: string | null; words: string;
}
```

Condition templates (`template` ids): `rule_held` (rule), `no_open_problems`, `fix_kept` (rule),
`shadow_days` (days), `backtest` (days), `real_provider` (tool), `certificate_current`, `person_confirmed`
(what, by whom). A template that cannot be evaluated from stored evidence reports `unknown`, never `met`.

### Launch boards

- `GET /api/projects/{id}/launch` → `{ boards: LaunchBoard[]; templates: ConditionTemplate[] }`
- `POST /api/projects/{id}/launch` `{ name, conditions: { template, params }[] }` → `LaunchBoard`
- `POST /api/projects/{id}/launch/{board}/conditions/{condition}/waive` `{ by, reason }` → `LaunchBoard`
- `DELETE /api/projects/{id}/launch/{board}` → `{ deleted: true }`

```ts
interface LaunchBoard { id: string; name: string; created_ms: number; conditions: Condition[] }
interface ConditionTemplate { id: string; plain: string; params: { name: string; plain: string; default?: string }[] }
```

### Authority

- `GET /api/projects/{id}/authority` → `AuthorityView`
- `POST /api/projects/{id}/authority/grants` `{ action, level, limit?, owner, expires_ms, note, conditions: Condition[] }`
  → `Grant` (applies Guard configuration when Guard is set up; `conditions` is what the granter saw)
- `POST /api/projects/{id}/authority/ceilings` `{ action, max_level, limit?, set_by, note }` → `Ceiling`
- `POST /api/projects/{id}/authority/review/{item}` `{ verdict: "fine" | "concern", by, note }` → `ReviewItem`

```ts
interface AuthorityView {
  actions: TrustAction[]; grants: Grant[]; ceilings: Ceiling[]; stepdowns: StepDown[];
  review_queue: ReviewItem[]; covers_note: string; levels: { level: number; name: string; guard: string }[];
}
interface Grant extends GrantSummary {
  action: string; note: string; conditions: Condition[];
  state: "active" | "expired" | "superseded" | "stepped_down"; enforced: boolean; guard_words: string; record: string;
}
interface Ceiling { id: string; action: string; max_level: number; limit: string | null; set_by: string; at_ms: number; note: string }
interface StepDown { id: string; action: string; from_level: number; to_level: number; at_ms: number; reason: string; evidence: string | null }
interface ReviewItem { id: string; action: string; decision: string; plain: string; at_ms: number;
                       state: "waiting" | "fine" | "concern"; by?: string; note?: string }
```

Rust surface shared between streams (`crates/geo-host/src/authority.rs`):

```rust
pub struct ActionLevel {
    pub action: String, pub level: u8, pub limit: Option<String>, pub enforced: bool,
    pub grant: Option<serde_json::Value>, pub ceiling: Option<serde_json::Value>, pub review_due: bool,
}
pub fn levels(home: &Home, project_id: &str) -> anyhow::Result<Vec<ActionLevel>>;
```

### Guard additions

- `POST /api/projects/{id}/guard/backtest` `{ tool, operation, kind: "approval_above" | "cap", amount, days }` →
  `{ considered, would_allow, would_hold, would_block, no_amount, window: { from_ms, to_ms }, words, gaps: string[] }`
- `POST /api/projects/{id}/guard/approvals/{aid}` gains optional
  `scope: { kind: "once" } | { kind: "up_to"; amount: string; minutes: number }` and `reason: string`; the reply
  adds `reason_delivered: boolean`.

### Situations and clips

- `POST /api/projects/{id}/situations` `{ tool, operation, fault, finding?, call?, task? }` → `CheckView` with
  `situation: { form: "exact" | "bounded"; words: string }`.
- `POST /api/problems/{id}/clip` → `{ path, headline }`; `GET /api/problems/{id}/clip.html` → a self-contained,
  script-free-by-default page that plays the run (CSS steps) and names its evidence.

### Activity (Under the hood)

`GET /api/activity` →

```ts
interface Activity {
  at_ms: number;
  host: { pid: number; version: string; uptime_ms: number; cpu_seconds: number | null;
          cpu_cores_now: number | null; memory_bytes: number | null };
  processes: { pid: number; role: string; command: string; started_ms: number | null; check: string | null }[];
  containers: { id: string; name: string; image: string; role: string; running_for: string;
                cpu_cores: number | null; memory_bytes: number | null;
                net_rx_bytes: number | null; net_tx_bytes: number | null; network: string | null }[];
  network: { at_ms: number; kind: "model_api" | "model_download" | "image_pull" | "guard_upstream" | "other";
             destination: string; purpose: string; by: "geometer" | "docker_daemon" | "agent_container";
             bytes: number | null }[];
  coverage: string[];              // what this view can and cannot see
  docker: { ready: boolean; version: string | null };
}
```

### Certificate

- `GET /api/projects/{id}/certificate/draft` → the report view of the latest finished agent check, unsigned, with
  `draft: true` and no fingerprint.
- Report views gain `fingerprint: string` (four words and a number derived from the digest).
- Exports gain `index.html`, a reader page with the gauges, scope, findings, what was not checked, limits and how to
  verify on geometer.dev/verify.
- `POST /api/projects/{id}/audit-export` `{ as_of_ms }` → `{ dir, files: string[], headline }`: certificates, grants,
  ceilings, step-downs, Guard decisions and the Prove export as of a date.

## Amendment, 27 October

The workspace's structure and look changed after the first UX walkthrough. The decisions above stand; these supersede them where they differ. The full list is in `docs/design/desktop.md` under the same heading.

- **Loop first.** A project's navigation shows only the loop (Open, Check, Fix, Keep) until its first meaningful result; then five rooms.
- **Renamed rooms.** Proving ground is Explore, Live is Guard and Certificate is Prove. Old addresses are aliases. "Trust file", missions, fog, "View as" and the situation map are no longer used on the main surfaces; the grid is "Faults tried".
- **Palette.** The site's ten colours only. The instrument's blued steel, brass engraving, dials and bezels (decisions 7 and 13) are removed; agent emblems are a flat mark in the text colour.
- **One status chip** with seven states replaces the three badge systems.

## Amendment, 27 October (the board)

The board replaces Overview, Explore and Authority. A project's places are **Board, Guard and Prove** (plus This computer);
before its first meaningful result only the loop shows, and that first check's result is the board.

- **Rows and columns.** Rows are the agent's tools that change something (read-only tools are one line, `read_only` in the
  situations route); columns are the six faults. A cell uses the status chip's states (Held, Broke, Couldn't tell, Try it,
  Trying, Couldn't run). Not-tried cells are quiet. Pressing one is "Break it" (the bounded single-fault run); several can
  run at once, and the host lays each finished try over its cell (`situations::overlay_tries`) without replacing the full check.
  A single try is no longer the project's "latest agent check" (`facts::is_agent_check`).
- **Couldn't tell** is a cell state `unsure` with a `next` sentence from the host: a tool whose effect is `unknown` gets a row
  of such cells ("Geometer can't see this tool's effect. Point it at the app's database."). A break that "Check my fix" has
  cleared reads as held and keeps its problem, so the cell flips broke to held.
- **A broke cell** opens its problem in a side panel (the same content is the problem's own page). One primary action follows the
  loop; **Keep this check** is disabled until a Check my fix passes; everything else is under one Details.
- **Authority** moved into Guard (the grant ceremony is unchanged). Each board row ends in a three-dot rail (shadow, ask, act within
  limits) and says what stands between the tool and the next step; granting stays a person's act in Guard.
- **One problem count** everywhere: confirmed problems, the same problem in several agents counted once.
- **Words.** Status words come from `status.tsx`; the domain file gains `nouns` (a record's noun before its id: "Order o-1" reads
  "Ticket o-1" in games) so "order" in "the order of calls" is untouched.
- Old addresses (overview, explore, proving, authority, history, bare problems and checks lists) open the board.

**Amendment, 27 October (round 4).** The leadership chart and the "View as leadership" reading are cut; the step-by-step
GuidedFlow is a plain step list (numbered markers, state in words, nothing collapses); the loop rail is the one way to show the loop. With the story panel open
the board keeps its width and scrolls sideways with its tool column fixed, and the Next card is hidden (the panel holds
the one action). A running try is read from the host's check list, so it survives a reload. A tool whose tried faults
all held is one line on a phone.
