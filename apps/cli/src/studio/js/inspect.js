/** The right side: everything about the chosen block, wire or line, and the place to change it. */
import { find, h, render } from "./dom.js";
import { icon, mark, PLACES } from "./icons.js";
import { followTest } from "./follow.js";
import { blockOf, checksOn, connect, duplicate, edit, kindOf, linesBetween, linesInOrder, openBlock, removeSelected, repairOf, show, store } from "./store.js";

const close = () => show({ selected: [], wire: null, line: null });
/** The name at the top, which a person can change. A long name takes a second row, so that it is never cut off. */
const nameField = (label, value, write) => h("textarea", { class: "field is-title", "aria-label": label, value, rows: value.length > 21 ? 2 : 1, maxlength: 80,
  onkeydown: (event) => { if (event.key === "Enter") { event.preventDefault(); event.target.blur(); } },
  onchange: (event) => { const name = event.target.value.replace(/\s+/g, " ").trim(); if (name) write(name); else event.target.value = value; } });
const head = (title, say, hidden) => h("div", { class: "insp-head" }, h("div", null, hidden && h("h2", { class: "sr" }, hidden), title, say && h("p", null, say)), h("button", { type: "button", class: "btn is-round", "aria-label": "Close", title: "Close", onclick: close }, icon("close", 18)));
const change = (id, act, same) => edit((project) => act(blockOf(id, project)), same);

/** One place with its rules. Enter in the last field adds a rule, and an empty rule goes away. Used here and in the Rules step. */
export function ruleList(rules, place, write, extra = null) {
  return h("section", { class: `rules is-${place.id}`, "data-key": place.id },
    h("h3", { class: "h-s" }, mark(place.id, 20), place.name),
    extra,
    h("ul", null, rules.map((text, index) => h("li", { "data-key": `${place.id}-${index}` },
      h("textarea", { class: "rule", rows: 1, "aria-label": `${place.name}, rule ${index + 1}`, value: text, maxlength: 400, onchange: (event) => { const next = [...rules], typed = event.target.value.trim().replace(/\s+/g, " "); if (typed) next[index] = typed; else next.splice(index, 1); write(next); }, onkeydown: (event) => { if (event.key === "Enter") { event.preventDefault(); event.target.blur(); } } }),
      h("button", { type: "button", class: "btn is-round is-small", "aria-label": `Remove the rule: ${text}`, title: "Remove", onclick: () => write(rules.filter((_, i) => i !== index)) }, icon("close", 14))))),
    h("input", { class: "field rule-new", placeholder: "Add a rule", "aria-label": `Add a rule: ${place.name}`, maxlength: 400, value: "", onkeydown: (event) => { if (event.key === "Enter" && event.target.value.trim()) { const text = event.target.value.trim(); event.target.value = ""; write([...rules, text]); } }, onchange: (event) => { const text = event.target.value.trim(); if (text) { event.target.value = ""; write([...rules, text]); } } }));
}

export function limitField(block, limit) {
  const id = `limit-${block.id}-${limit.id}`;
  return h("div", { class: "limit", "data-key": limit.id }, h("label", { for: id }, limit.name), h("span", null,
    h("input", { id, class: "field", type: "number", value: String(limit.value), min: limit.min, max: limit.max, step: "any", onchange: (event) => {
      const value = Number(event.target.value);
      if (event.target.value === "" || !Number.isFinite(value) || limit.min != null && value < limit.min || limit.max != null && value > limit.max) {
        show({ message: { tone: "no", text: `“${limit.name}” must be between ${limit.min?.toLocaleString("en")} and ${limit.max?.toLocaleString("en")} ${limit.unit}.` } });
        event.target.value = String(limit.value); return;
      }
      change(block.id, (next) => { next.limits.find((item) => item.id === limit.id).value = value; });
    } }), limit.unit));
}

function model(block) {
  const known = [...new Set([...(store.server.model_summaries ?? []).map((item) => `${item.provider}:${item.model}`), ...store.project.blocks.map((item) => item.choices?.model).filter(Boolean)])].filter((name) => !name.startsWith("deterministic"));
  return h("section", { class: "insp-part" }, h("h3", { class: "h-s" }, "Model"),
    h("input", { class: "field", list: "models", "aria-label": "Model", placeholder: "Not chosen yet", value: block.choices.model ?? "", onchange: (event) => { const value = event.target.value.trim(); change(block.id, (next) => { next.choices.model = value; }); } }),
    h("datalist", { id: "models" }, known.map((name) => h("option", { value: name }))),
    h("button", { type: "button", class: "link", onclick: () => show({ dock: "models" }) }, "Compare models on your own cases"));
}

function ofBlock(block) {
  const kind = kindOf(block), { project, check } = store;
  const problems = check?.problems.filter((problem) => problem.block === block.id) ?? [];
  const line = project.lines.find((item) => item.id === block.line);
  const tests = check?.tests.filter((test) => test.at === block.id || test.status === "through" && test.path.at(-1) === block.id) ?? [];
  const ins = project.wires.filter((wire) => wire.to === block.id), outs = project.wires.filter((wire) => wire.from === block.id);
  const others = project.blocks.filter((item) => item.id !== block.id && !outs.some((wire) => wire.to === item.id) && kindOf(item).shape !== "gate");
  const choices = (kind.choices ?? []).filter((choice) => choice.id !== "model");
  return [
    head(nameField("Name of this block", block.title, (value) => change(block.id, (next) => { next.title = value; })), null, `Details of ${block.title}`),
    h("textarea", { class: "field", rows: 3, "aria-label": "What this block does", value: block.note, maxlength: 400, onchange: (event) => change(block.id, (next) => { next.note = event.target.value.trim(); }) }),
    problems.map((problem) => problemRow(problem)),
    kind.shape === "gate" && h("p", { class: "insp-line" }, line ? ["This check stands on the line ", h("b", null, `“${line.name}”`), ". It applies to everything that crosses the line."] : "This check stands on no line. Drag it to a line, and it applies to everything that crosses.",
      !line && project.lines.length > 0 && h("span", { class: "insp-row" }, linesInOrder().map((item) => h("button", { type: "button", class: "btn", onclick: () => change(block.id, (next) => { next.line = item.id; next.x = Math.round(item.x + 0.1584 * (400 - next.y)); }) }, `Put on “${item.name}”`)))),
    kind.shape === "agent" && model(block),
    (kind.adds ?? []).length > 0 && h("section", { class: "insp-part" }, h("h3", { class: "h-s" }, "What it controls"), h("p", null, "Switch one off to see which risk is then open."),
      h("ul", { class: "switches" }, kind.adds.map((control) => h("li", null, h("label", null, h("input", { type: "checkbox", role: "switch", checked: !block.off.includes(control), onchange: (event) => change(block.id, (next) => { next.off = event.target.checked ? next.off.filter((item) => item !== control) : [...next.off, control]; }) }), h("span", null, store.controls.get(control))))))),
    (kind.shape === "gate" || kind.shape === "agent" || PLACES.some((place) => block.rules[place.id].length) || kind.group === "memory") && h("section", { class: "insp-part" }, PLACES.map((place) => ruleList(block.rules[place.id], place, (next) => change(block.id, (item) => { item.rules[place.id] = next; })))),
    block.limits.length > 0 && h("section", { class: "insp-part" }, h("h3", { class: "h-s" }, "Limits"), block.limits.map((limit) => limitField(block, limit))),
    choices.map((choice) => h("section", { class: "insp-part" }, h("h3", { class: "h-s" }, choice.name), h("div", { class: "choice" }, choice.options.map((option) => h("label", null, h("input", { type: "radio", name: `c-${block.id}-${choice.id}`, checked: block.choices[choice.id] === option.value, onchange: () => change(block.id, (next) => { next.choices[choice.id] = option.value; }) }), h("span", null, option.label)))))),
    tests.length > 0 && h("section", { class: "insp-part" }, h("h3", { class: "h-s" }, "Design tests that reach it"), h("ul", { class: "tests-small" }, tests.map((test) => h("li", null, h("button", { type: "button", class: "link", onclick: () => followTest(test.id) }, mark(test.status === "through" ? "through" : "ahead", 18), test.title))))),
    kind.shape !== "gate" && h("section", { class: "insp-part" }, h("h3", { class: "h-s" }, "Connections"),
      h("ul", { class: "links" }, [...ins.map((wire) => [wire, blockOf(wire.from), "from"]), ...outs.map((wire) => [wire, blockOf(wire.to), "to"])].map(([wire, other, way]) => other && h("li", null, h("button", { type: "button", class: "link", onclick: () => show({ wire: { from: wire.from, to: wire.to }, selected: [] }) }, `${way === "from" ? "From" : "To"} ${other.title}`), h("button", { type: "button", class: "btn is-round is-small", "aria-label": `Remove the connection ${way} ${other.title}`, title: "Remove", onclick: () => edit((next) => { next.wires = next.wires.filter((item) => item.from !== wire.from || item.to !== wire.to); }) }, icon("close", 14))))),
      h("select", { class: "field", "aria-label": "Connect to another block", value: "", onchange: (event) => { if (event.target.value) connect(block.id, event.target.value); } }, h("option", { value: "" }, "Connect to another block"), others.map((item) => h("option", { value: item.id }, item.title)))),
    kind.tech && h("section", { class: "insp-part is-tech" }, h("h3", { class: "h-s" }, "For your technical team"), h("p", null, kind.tech), kind.docs && h("a", { href: kind.docs, target: "_blank", rel: "noopener" }, "Read the docs")),
    h("div", { class: "insp-end" }, h("button", { type: "button", class: "btn", onclick: duplicate }, "Copy this block"), h("button", { type: "button", class: "btn is-no", onclick: removeSelected }, "Delete")),
  ];
}

function ofWire({ from, to }) {
  const wire = store.project.wires.find((item) => item.from === from && item.to === to), a = blockOf(from), b = blockOf(to);
  if (!wire || !a || !b) return null;
  const lines = linesBetween(a, b);
  return [
    head(h("h2", { class: "h-m" }, "A connection"), `From “${a.title}” to “${b.title}”.`),
    h("section", { class: "insp-part" }, h("h3", { class: "h-s" }, "What it carries"), h("input", { class: "field", "aria-label": "What it carries", placeholder: "For example, new findings", value: wire.carries ?? "", maxlength: 80, onchange: (event) => edit((project) => { project.wires.find((item) => item.from === from && item.to === to).carries = event.target.value.trim(); }) })),
    h("section", { class: "insp-part" }, h("h3", { class: "h-s" }, "Checks on the way"),
      lines.length ? lines.map((line) => h("div", { class: "on-way" }, h("button", { type: "button", class: "link", onclick: () => show({ line: line.id, wire: null }) }, `The line “${line.name}”`), h("ul", null, checksOn(line.id).map((check) => h("li", null, check.title)), !checksOn(line.id).length && h("li", { class: "is-bad" }, "No check stands here")))) : h("p", null, "This connection stays within one field, so it crosses no line.")),
    h("div", { class: "insp-end" }, h("button", { type: "button", class: "btn is-no", onclick: removeSelected }, "Delete the connection")),
  ];
}

function ofLine(id) {
  const line = store.project.lines.find((item) => item.id === id);
  if (!line) return null;
  const at = linesInOrder().findIndex((item) => item.id === id), checks = checksOn(id);
  const crossing = store.project.wires.filter((wire) => { const a = blockOf(wire.from), b = blockOf(wire.to); return a && b && linesBetween(a, b).some((item) => item.id === id); });
  const field = (index, name) => h("label", { class: "stack" }, name, h("input", { class: "field", value: store.project.fields[index], maxlength: 80, onchange: (event) => { const value = event.target.value.trim(); if (value) edit((project) => { project.fields[index] = value; }); } }));
  return [
    head(nameField("Name of this line", line.name, (value) => edit((project) => { project.lines.find((item) => item.id === id).name = value; })), "The checks on this line apply to everything that crosses it.", `Details of the line ${line.name}`),
    store.check?.problems.filter((problem) => problem.line === id && !problem.block).map((problem) => problemRow(problem)),
    h("section", { class: "insp-part" }, h("h3", { class: "h-s" }, "Checks on this line"), h("ul", { class: "links" }, checks.map((check) => h("li", null, h("button", { type: "button", class: "link", onclick: () => openBlock(check.id) }, check.title))), !checks.length && h("li", null, "None yet")),
      h("button", { type: "button", class: "btn", onclick: (event) => { const r = event.currentTarget.getBoundingClientRect(); show({ menu: { x: r.left - 60, y: r.bottom + 6, line: id } }); } }, "Add a check")),
    h("section", { class: "insp-part" }, h("h3", { class: "h-s" }, "What crosses it"), h("ul", { class: "links" }, crossing.map((wire) => h("li", null, h("button", { type: "button", class: "link", onclick: () => show({ wire: { from: wire.from, to: wire.to }, line: null }) }, `${blockOf(wire.from).title} to ${blockOf(wire.to).title}`))), !crossing.length && h("li", null, "Nothing yet"))),
    h("section", { class: "insp-part" }, h("h3", { class: "h-s" }, "The fields beside it"), field(at, "Left"), field(at + 1, "Right")),
    h("div", { class: "insp-end" }, h("button", { type: "button", class: "btn is-no", onclick: removeSelected }, "Delete the line")),
  ];
}

/** A problem with the one thing that solves it. */
export function problemRow(problem) {
  const target = problem.block && blockOf(problem.block);
  const repair = problem.add && repairOf(problem.id.replace("test:", ""), problem.add, problem.line);
  const act = repair ? h("button", { type: "button", class: "btn is-main", onclick: repair.run }, repair.name)
    : problem.id.startsWith("test:") ? h("button", { type: "button", class: "btn", onclick: () => followTest(problem.id.slice(5)) }, "Show it") : null;
  return h("div", { class: `problem is-${problem.level}`, "data-key": problem.id }, h("p", null, problem.text), h("div", null, act,
    problem.id.startsWith("test:") && problem.add && h("button", { type: "button", class: "btn", onclick: () => followTest(problem.id.slice(5)) }, "Show it"),
    target && !store.selected.includes(problem.block) && h("button", { type: "button", class: "btn", onclick: () => openBlock(problem.block, { dock: null }) }, `Open “${target.title}”`)));
}

export function drawInspector() {
  const host = find("#inspect");
  if (!store.project) return;
  const [id] = store.selected, onBoard = store.step !== "rules" && store.step !== "overview";
  const parts = !onBoard || store.follow ? null : store.selected.length > 1 ? [
    head(h("h2", { class: "h-m" }, `${store.selected.length} blocks`), "Drag one of them to move them all."),
    h("div", { class: "insp-end" }, h("button", { type: "button", class: "btn", onclick: duplicate }, "Copy them"), h("button", { type: "button", class: "btn is-no", onclick: removeSelected }, "Delete them")),
  ] : id && blockOf(id) ? ofBlock(blockOf(id)) : store.wire ? ofWire(store.wire) : store.line ? ofLine(store.line) : null;
  host.hidden = !parts;
  render(host, parts && h("div", { "data-key": id ?? (store.wire ? `${store.wire.from}>${store.wire.to}` : store.line) ?? "none", class: "insp-in" }, parts));
}
