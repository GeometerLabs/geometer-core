# ADR-0047: One design language with geometer.dev, and guided workflows in the Desktop app

**Superseded in part by [ADR-0065](0065-remove-workspace-app-releases-for-builders.md) (9 November 2026):** the Desktop app and the web workspace this design language styled were removed.

Status: accepted, 17 October 2026; its navigation, motion and "logs stay open" parts are superseded by
[ADR-0048](0048-earned-autonomy-workspace.md) (23 October 2026). Tokens, accessibility and plain wording stand.
- **Owner's direction (17 October).** "Look at public-web repo and https://geometer.dev/ to get some design or
  animation insights for the desktop app we will have. It should be intuitive and simple for customers", and "Good
  interactive workflows that can simplify the work is good."
- **Design brief.** [docs/design/desktop.md](../design/desktop.md).
- **Implementation.** `apps/web/src/styles/`, `apps/web/src/ui.tsx`, `apps/web/src/App.tsx`, the Welcome, Docker,
  Containers, Model and History screens, styling changes to the project, check, problem and rules screens, and the
  window defaults in `apps/desktop/src/main.rs`.
- **Notes and limits.** [Explanation §47](../Explanation.md#47-desktop-design-language-and-guided-workflows) and
  [Deferred D50](../Deferred.md#d50--desktop-design-phase-2-and-limits).

## Context

The workspace already followed the 7 September UX design system: plain words, one dominant action, status in words,
axe checks. It looked like an earlier draft of the brand, though:
- Newsreader titles;
- a near-black top bar and near-black primary buttons;
- 12 px cards.

Since then the public site (geometer.dev, the public-web repository) has moved to DM Sans throughout, a green primary
action, square status badges and an "execution trace" that explains cause and effect one step at a time.

A first-time audit of the workspace found these problems (the brief's §9 lists them all):
- a focus box on every heading;
- horizontal page scroll in narrow windows, including the Desktop minimum size;
- 11 navigation links of equal weight;
- a Welcome page with no order;
- a live check page where nothing joined "reply lost on purpose" to "Problem found".

Five other streams were editing screens in parallel, so this work had to change the look broadly while changing few
lines in their files.

## Decision

1. **The site's materials, the tool's density.**
   - **Same as the site.** The same palette (cream, paper, ink, green, mint and night), DM Sans with weight 500 and
     negative tracking for headings, DM Mono for paths, commands, times and counters, and square status badges.
   - **Denser than the site.** Smaller headings, 8 px panels and no gradients. Shadows are used only on floating
     layers.
   - **Changes from the old workspace.** The primary action is green, not near-black. The top bar is paper, not a
     night band. Newsreader is removed, so the notices list only fonts that ship.
2. **One structural device, the trace.** Anything that happens in order is drawn the same way: a marker on a thin
   line, with tone carried by the marker and a word. This covers:
   - reading the project;
   - the live check's story;
   - a problem's events;
   - Docker setup;
   - the first-check path.
3. **Motion only explains, and always honours reduced motion.**
   - **Allowed.** A new event entering the trace, the line from a run to the problem it caused turning red, a
     guided step opening, and a breathing "now" marker while the host says work is running. Each lasts at most
     320 ms.
   - **Not allowed.** Load-time entrances, hover lifts and loops.
   - **Implementation.** CSS keyframes and a `useReducedMotion` hook. There is no animation library.
4. **Guided workflows as shared components.**
   - **`GuidedFlow`** (a plain `StepList` since 27 October: no keyboard model, nothing collapses) shows numbered steps, each with "what will happen" text. It is keyboard navigable, and focus
     moves to the next step when one finishes.
   - **`StepRail`** is a compact path, and **`Trace`** draws ordered events.
   - **First check** is built: the guided Welcome, a "Your first check" path outside `<main>`, the live trace, and a
     result summary (found, not checked, how to repeat it).
   - **Docker setup** is built as three steps.
   - **Rules, fix and check again, keeping a check, and the model choice** are restyled.
   - **Guard** is designed only.
5. **Grouped navigation.** The project links fall into three groups:
   - "Check" (Overview, Checks, Problems found, Rules, History);
   - "After release" (Guard, Prove);
   - "Tools" (Terminal).

   "This computer" (Model settings, Containers) sits at the bottom, and "All projects" moves to the top bar. Every
   link keeps its name, so tests and muscle memory still work.
6. **Honesty stays visible.**
   - No percentage, and no total that the host does not know ("Run 3 of 6" appears only if a real total exists).
   - The result summary always lists what was not checked.
   - "How to repeat it" names only real actions: each problem's Replay button, and `geo ci`.
7. **Desktop window.** The window opens at 1280 × 840, centred, with a minimum of 760 × 560 so the narrow layout is
   used rather than clipped. It has the normal macOS title bar: the workspace page is a remote origin to Tauri with no
   IPC, so an overlay title bar would leave no way to drag the window. The background is the canvas colour, so no
   white flash shows before the page loads.

## Consequences

- Other streams' screens pick up the new tokens, buttons, cards and pills through the shared CSS without edits.
  Their screen-specific restyles are listed in the brief's §7 and in Deferred D50.
- These test contracts are kept:
  - the heading order on the problem page;
  - one `.button-large` on the project page;
  - no "problems found" or "safe" in `<main>` on an empty project;
  - the log outside `<details>`;
  - every link and test id.

  The first-check path lives outside `<main>` partly for this reason.
- Jargon that comes from the host's readiness and story text ("module", "Services:", "scripted stand-in") is not
  changed here. It is listed for the Explore stream.
- The guided flows were written and checked by the implementer (vitest, axe in jsdom and in Chromium, reduced
  motion). No first-time person has used them yet, so they are not evidence of self-serve onboarding (R10 and R12
  still say so).

## Reconsider when

- The public site changes its palette, type or primary action again.
- A usability session with a first-time person shows the guided Welcome or the first-check path is skipped or
  misread.
- The host can report a run total, which allows "Run 3 of 6" narration.
- Tauri gives the remote-origin window a safe way to drag an overlay title bar.
