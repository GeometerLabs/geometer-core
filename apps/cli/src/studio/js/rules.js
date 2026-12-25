/** Step 1. The rules for the whole project, drawn as the line itself: before it, on it, after it. */
import { api } from "./api.js";
import { h } from "./dom.js";
import { icon, mark, PLACES } from "./icons.js";
import { ruleList } from "./inspect.js";
import { edit, kindOf, openBlock, show, store } from "./store.js";

const FIELD = { ahead: "allow", waits: "require_human", stopped: "forbid" };
const UNKNOWN = [["hold_for_human", "Ask for approval"], ["reconcile_first", "Check the system of record first"], ["deny", "Block the action"], ["escalate_and_freeze", "Stop everything and alert the owner"]];
const charter = (act, same) => edit((project) => act(project.charter), same);
const text = (label, help, value, write, more = {}) => h("label", { class: "stack" }, h("b", null, label), h("small", null, help), more.rows
  ? h("textarea", { class: "field", rows: more.rows, value, maxlength: 400, onchange: (event) => write(event.target.value.trim()) })
  : h("input", { class: "field", value, maxlength: 120, onchange: (event) => write(event.target.value.trim()) }));

/** The rules that blocks bring, with the block they come from. They are changed on the block, so that each rule has one home. */
const fromBlocks = (place) => store.project.blocks.flatMap((block) => block.rules[place].map((rule) => ({ rule, block }))).filter((item, index, all) => all.findIndex((other) => other.rule.toLowerCase() === item.rule.toLowerCase()) === index);

/** A leaning edge moves with the height of the fields. So long lists of rules get straight edges, and the text stays clear of them. */
const isTall = (rules) => rules.reduce((height, rule) => height + Math.ceil(rule.length / 26) * 21 + 14, 0) > 190;

let yaml = null;
async function useYaml() {
  try { const check = await api.charter(store.project, yaml); yaml = null; edit((project) => { project.charter = check.project.charter; }); show({ message: { tone: "ok", text: "Your changes to the file are in the project now." } }); }
  catch (error) { show({ message: { tone: "no", text: error.message } }); }
}

export function rulesPage() {
  const { project, check } = store, base = project.charter;
  const more = PLACES.map((place) => ({ place, rules: fromBlocks(place.id) })), many = more.reduce((sum, item) => sum + item.rules.length, 0);
  return h("div", { class: "sheet", "data-key": "rules" },
    h("div", { class: "sheet-two" },
      h("section", null, h("h2", null, "Purpose"),
        text("Name of the project", "Short, so that everyone knows which system you mean.", project.name, (value) => value && edit((next) => { next.name = value; next.charter.title = value; })),
        text("What does it do?", "One or two sentences that a new colleague understands.", project.purpose, (value) => edit((next) => { next.purpose = value; if (value) next.charter.action.description = value; }), { rows: 3 })),
      h("section", null, h("h2", null, "Approval"),
        text("The owner", "A role, not a name. Roles stay when people change.", base.owner.role, (value) => charter((next) => { next.owner.role = value; })),
        text("Where approvals are requested", "The tool or queue where a request for approval arrives.", base.owner.approval_system, (value) => charter((next) => { next.owner.approval_system = value; })),
        text("System of record", "The system that you trust when two systems disagree.", base.action.system_of_record, (value) => charter((next) => { next.action.system_of_record = value; })))),
    h("section", { class: "line-rules" }, h("h2", null, "Draw the line"), h("p", { class: "lead" }, "These rules apply to the whole project. A single check has its own rules, and you see them here too."),
      h("div", { class: PLACES.some((place) => isTall(base.autonomy[FIELD[place.id]])) ? "trio is-tall" : "trio" }, PLACES.map((place) => h("div", { class: `trio-${place.id}`, "data-key": place.id },
        ruleList(base.autonomy[FIELD[place.id]], place, (next) => charter((c) => { c.autonomy[FIELD[place.id]] = next; }), h("p", { class: "hint" }, place.hint))))),
      many > 0 && h("details", { class: "more-rules" }, h("summary", null, `${many} more rules come from the checks and the AI on the board`), h("div", null, more.map(({ place, rules }) => h("ul", { "data-key": place.id }, rules.map(({ rule, block }) => h("li", null, mark(place.id, 16), h("div", null, rule, h("button", { type: "button", class: "link", onclick: () => openBlock(block.id, { step: kindOf(block).group === "memory" ? "memory" : "ai" }) }, block.title)))))))) ),
    h("section", null, h("h2", null, "When the outcome is unknown"), h("p", { class: "lead" }, "Sometimes an action works, but the reply is lost. What must the AI do then?"),
      h("div", { class: "choice" }, UNKNOWN.map(([id, name]) => h("label", null, h("input", { type: "radio", name: "unknown", checked: base.autonomy.on_unknown_outcome === id, onchange: () => charter((next) => { next.autonomy.on_unknown_outcome = id; }) }), h("span", null, name))))),
    h("details", { class: "tech" }, h("summary", null, "For your technical team: the file"),
      h("p", null, check?.charter_error ? `This file is not complete yet. ${check.charter_error}` : "This is geometer.charter.yaml, made from the rules above and from the board. You can edit it here."),
      h("textarea", { class: "field code", rows: 18, spellcheck: "false", "aria-label": "geometer.charter.yaml", value: yaml ?? check?.charter_yaml ?? "", oninput: (event) => { yaml = event.target.value; } }),
      h("div", { class: "insp-row" }, h("button", { type: "button", class: "btn is-main", onclick: useYaml }, "Use my changes"), h("button", { type: "button", class: "btn", onclick: () => { yaml = null; document.activeElement?.blur(); show({}); } }, "Undo my changes"),
        h("button", { type: "button", class: "btn", onclick: async () => { await navigator.clipboard.writeText(yaml ?? check?.charter_yaml ?? ""); show({ message: { tone: "ok", text: "The file is copied." } }); } }, icon("copy", 16), "Copy")),
      h("p", { class: "path" }, check?.charter_digest)));
}
