/**
 * Studio on a phone: a page to read, follow and check a system.
 *
 * A board with thirty blocks cannot be read on a small screen, and a finger cannot draw it. So the same project is one column here: each field with
 * its blocks, and between two fields the line with its checks, in the order in which a case meets them. A walkthrough and a test light up their place
 * in this column. Drawing stays on larger screens, and the page says so.
 */
import { panels, states } from "./dock.js";
import { count, find, h, render } from "./dom.js";
import { card, followStory, testsSay } from "./follow.js";
import { LEAN, REF, fieldAt } from "./geometry.js";
import { icon, mark, PLACES } from "./icons.js";
import { owner, rulesAndLimits } from "./overview.js";
import { blockOf, checksOn, kindOf, linesInOrder, show, small, store } from "./store.js";

const calm = matchMedia("(prefers-reduced-motion: reduce)");
let page = "system", seen = null;
const now = () => store.follow?.stops[store.follow.at];

/** One block or check. Closed, it says what it does. Open, it shows its rules, its limits and where a case goes next. */
function entry(block) {
  const kind = kindOf(block), open = store.selected[0] === block.id, stop = now();
  const lit = stop && (stop.block === block.id || stop.checks?.includes(block.id)), flaw = store.check?.problems.find((item) => item.block === block.id);
  const next = store.project.wires.filter((wire) => wire.from === block.id).map((wire) => blockOf(wire.to)?.title).filter(Boolean);
  const rules = PLACES.filter((place) => block.rules[place.id].length);
  return h("li", { "data-key": block.id, "data-id": block.id, "data-accent": kind.accent, class: ["ph-block", lit && "is-lit", stop && !stop.whole && !lit && "is-dim", stop?.end === "through" && lit && "is-hit"].filter(Boolean).join(" ") },
    h("button", { type: "button", class: "ph-name", "aria-expanded": String(open), onclick: () => show({ selected: open ? [] : [block.id], wire: null, line: null }) },
      h("span", { class: `chip chip-${kind.shape}` }, icon(kind.icon ?? "gate", 20)),
      h("span", null, h("b", null, block.title), h("small", null, block.note || kind.plain), flaw && h("em", { class: `is-${flaw.level}` }, flaw.text), block.off.length > 0 && h("em", { class: "is-fix" }, "One control is switched off.")),
      icon(open ? "up" : "down", 18)),
    open && h("div", { class: "ph-more" },
      rules.map((place) => h("section", { "data-key": place.id }, h("h4", null, mark(place.id, 20), place.name), h("ul", null, block.rules[place.id].map((rule) => h("li", null, rule))))),
      block.limits.length > 0 && h("dl", null, block.limits.map((limit) => h("div", null, h("dt", null, limit.name), h("dd", null, `${Number(limit.value).toLocaleString("en")} ${limit.unit}`)))),
      next.length > 0 && h("p", null, "Next in the system: ", h("b", null, next.join(", ")), "."),
      !rules.length && !block.limits.length && !next.length && h("p", null, "This is an end point. It has no rules of its own.")));
}

/** Left to right on the board is top to bottom here: first by column, then by height. */
const column = (block) => Math.round((block.x - LEAN * (REF - block.y)) / 90);
function system() {
  const { project, check } = store, lines = linesInOrder(), ai = (block) => kindOf(block).shape === "agent";
  const field = (name, index) => {
    const blocks = project.blocks.filter((block) => !block.line && fieldAt(lines, block.x, block.y) === index).sort((a, b) => column(a) - column(b) || a.y - b.y);
    return h("li", { "data-key": `f${index}`, class: `ph-field${blocks.some(ai) ? " is-ai" : ""}` }, h("h2", null, name), blocks.length ? h("ul", null, blocks.map(entry)) : h("p", { class: "lead" }, "Nothing is here yet."));
  };
  const line = (item) => {
    const checks = checksOn(item.id);
    return h("li", { "data-key": item.id, "data-line": item.id, class: `ph-line${now()?.line === item.id ? " is-lit" : ""}` }, h("h2", null, item.name), h("p", null, checks.length ? `Everything must pass ${count(checks.length, "check")} here.` : "No check stands here, so everything goes on unchecked."), h("ul", null, checks.map(entry)));
  };
  return h("div", { "data-key": "system" },
    h("header", { class: "ph-head" }, h("h1", null, project.name), h("p", null, project.purpose),
      h("p", { class: "ph-state" }, mark(states().tests.sign, 24), h("span", null, testsSay(check?.tests ?? []))),
      h("button", { type: "button", class: "btn is-main is-large", onclick: () => followStory() }, icon("play", 18), "Follow one case")),
    h("ol", { class: "ph-map" }, project.fields.map((name, index) => [field(name, index), lines[index] && line(lines[index])])),
    h("p", { class: "ph-note" }, "This view is for review. To add, move or connect blocks, open the project on a larger screen."));
}
const pages = {
  system: { name: "System", make: system },
  tests: { name: "Tests", make: () => h("div", { class: "ph-page", "data-key": "tests" }, h("h1", null, "Design tests"), panels.tests()) },
  problems: { name: "Problems", make: () => h("div", { class: "ph-page", "data-key": "problems" }, h("h1", null, "Problems"), panels.problems()) },
  rules: { name: "Rules", make: () => h("div", { class: "ph-page sheet", "data-key": "rules" }, h("h1", null, "Rules and limits"), owner(), rulesAndLimits(), panels.ask()) },
};

export function drawPhone() {
  const host = find("#phone"), { follow, look } = store;
  host.hidden = !small.matches;
  if (host.hidden || !store.project) return;
  const was = page;
  // The rest of Studio asks for a step or for a block. Here that means one of the four pages.
  if (follow || look) page = "system";
  else if (store.step === "overview" || store.step === "rules") { page = "rules"; store.step = "ai"; }
  store.look = null;
  const say = states();
  render(host,
    h("nav", { class: "ph-tabs", "aria-label": "Parts of the review" }, Object.entries(pages).map(([id, { name }]) => h("button", { type: "button", "data-key": id, "aria-current": page === id ? "page" : null, onclick: () => { page = id; show({ follow: null }); scrollTo(0, 0); } }, say[id] && say[id].sign !== "ahead" && mark(say[id].sign, 16), name))),
    pages[page].make(),
    follow && h("div", { class: "ph-card", "data-key": "card", role: "status" }, card()));
  if (was !== page) scrollTo(0, 0);
  // Brings the lit place into the middle of the part that the card leaves free.
  const stop = now(), key = follow ? `${follow.kind}:${follow.id ?? ""}:${follow.at}` : look?.id ?? null;
  if (key && key !== seen) {
    const target = look ? host.querySelector(`[data-id="${CSS.escape(look.id)}"]`) : stop.whole ? host.querySelector(stop.done ? ".ph-note" : ".ph-head") : host.querySelector(stop.checks?.length > 1 ? `[data-line="${CSS.escape(stop.line)}"]` : `[data-id="${CSS.escape(stop.block ?? stop.checks[0])}"]`);
    target?.scrollIntoView({ block: "center", behavior: calm.matches ? "auto" : "smooth" });
  }
  seen = key;
}
