/**
 * The left side: what this step is for, what is still to do, and the blocks that belong to it. It folds away to one narrow button, because the board
 * needs the room more often than the list. Also the small list that opens on the board ("add a block here"), because it offers the same blocks.
 */
import { clamp, find, h, render } from "./dom.js";
import { icon, mark } from "./icons.js";
import { aim, dropAt } from "./board.js";
import { followStory } from "./follow.js";
import { add, blockOf, edit, kindOf, lineFor, openBlock, openLibrary, save, show, store } from "./store.js";

export const STEPS = [
  { id: "rules", name: "Rules", title: "Write the rules", say: "Describe what the system does and who approves. Then write what goes ahead, what needs approval and what is blocked." },
  { id: "ai", name: "AI and tests", title: "Add and test your AI", say: "Drag blocks onto the board and connect them. Add a check to each line. Studio tests the design after every change." },
  { id: "memory", name: "Memory", title: "Choose what it remembers", say: "Memory helps the AI to treat the same case the same way. It needs limits of its own." },
  { id: "modules", name: "Products and plugins", title: "Add what your system needs", say: "Answer the questions. Each yes adds the right check to the board, on the line where it works." },
  { id: "overview", name: "Overview", title: "Review, then save", say: "All rules and limits of the project in one place. Save them, and share them with the people who build and audit the system." },
];

/** Opens a step. The memory step opens the memory block at once, because that is what the step is about. */
export function goTo(step) {
  const memory = step === "memory" ? store.project.blocks.filter((block) => block.kind === "memory.store").map((block) => block.id).slice(0, 1) : [];
  show({ step, menu: null, follow: null, message: null, selected: memory, wire: null, line: null, dock: step === "rules" || step === "overview" ? null : store.dock });
}

// ---- The list of blocks ----

let search = "";
const words = (kind) => `${kind.title} ${kind.plain} ${kind.tech ?? ""}`.toLowerCase();
const looks = (kind, text) => !text || text.toLowerCase().split(/\s+/).every((word) => words(kind).includes(word));

/** Dragging starts after a few pixels, so that a click still adds the block at the place where it works. */
function grab(event, kind) {
  if (event.button) return;
  const start = { x: event.clientX, y: event.clientY };
  let ghost = null;
  const move = (now) => {
    if (!ghost && Math.hypot(now.clientX - start.x, now.clientY - start.y) < 5) return;
    if (!ghost) { ghost = h("div", { class: `ghost bk-${kind.shape}`, "data-accent": kind.accent }, kind.title); document.body.append(ghost); document.body.toggleAttribute("data-dragging", true); }
    ghost.style.transform = `translate(${now.clientX}px, ${now.clientY}px) translate(-50%, -50%)`;
    aim(kind.kind, now.clientX, now.clientY);
  };
  const end = (now) => {
    removeEventListener("pointermove", move); removeEventListener("pointerup", end); removeEventListener("pointercancel", end);
    document.body.removeAttribute("data-dragging");
    if (!ghost) return;
    ghost.remove();
    if (now.type === "pointerup") dropAt(kind.kind, now.clientX, now.clientY);
    // The click that follows a drag must not add a second block.
    addEventListener("click", (click) => { click.stopPropagation(); click.preventDefault(); }, { capture: true, once: true });
    setTimeout(() => show({}), 0);
  };
  addEventListener("pointermove", move); addEventListener("pointerup", end); addEventListener("pointercancel", end);
}
const item = (kind, act) => h("li", { "data-key": kind.kind }, h("button", { type: "button", class: "pick", "data-accent": kind.accent, title: act ? null : "Drag it onto the board, or click to add it", onpointerdown: act ? null : (event) => grab(event, kind), onclick: act ?? (() => add(kind.kind)) },
  h("span", { class: `chip chip-${kind.shape}` }, icon(kind.icon ?? "gate", 18)), h("span", null, h("b", null, kind.title), h("small", null, kind.plain))));

/** Groups that a person opened. All are closed at the start, so that a person first sees five kinds of blocks and not thirty names. */
const opened = new Set();
function fold(event, id) {
  event.preventDefault();
  if (!opened.delete(id)) opened.add(id);
  show({});
}
function palette(step) {
  const groups = store.catalog.groups.filter((group) => (search ? true : group.step === step));
  return h("section", { class: "palette" },
    h("h2", { class: "h-m" }, "Blocks"),
    h("input", { type: "search", class: "field", placeholder: "Find a block", "aria-label": "Find a block", value: search, oninput: (event) => { search = event.target.value; show({}); } }),
    groups.map((group) => {
      const kinds = store.catalog.blocks.filter((kind) => kind.group === group.id && looks(kind, search));
      return kinds.length > 0 && h("details", { "data-key": group.id, open: Boolean(search) || opened.has(group.id), class: "group" }, h("summary", { onclick: (event) => fold(event, group.id) }, h("b", null, group.title), h("small", null, group.plain), icon("down", 18)), h("ul", null, kinds.map((kind) => item(kind))));
    }));
}

/** The list that opens on the board: at the mouse, after a wire was dropped on empty paper, or at the plus of a line. */
let menuText = "", menuOf = null;
export function drawMenu() {
  const host = find("#menu"), { menu } = store;
  if (!menu) { menuOf = null; menuText = ""; render(host); return; }
  const fresh = menuOf !== menu;
  menuOf = menu;
  if (fresh) menuText = "";
  const from = menu.from && blockOf(menu.from), line = menu.line && store.project.lines.find((item) => item.id === menu.line);
  // After a source comes work or an AI, after an AI comes a result, and on a line comes a check. The rest is one search away.
  const wanted = line ? ["check", "trust", "commerce", "markets", "plugin"] : from ? { source: ["work", "ai"], tool: ["work", "ai", "result"], store: ["ai", "result"], agent: ["ai", "result"], person: ["trust", "result"] }[kindOf(from).shape] ?? null : null;
  const kinds = store.catalog.blocks.filter((kind) => looks(kind, menuText) && (line ? kind.shape === "gate" : !from || kind.shape !== "gate") && (menuText || !wanted || wanted.includes(kind.group)));
  // The best name first: "report" means the block Report, not the Reporting clock.
  const rank = (kind) => { const name = kind.title.toLowerCase(), text = menuText.toLowerCase().trim(); return name === text ? 0 : name.startsWith(`${text} `) ? 1 : name.startsWith(text) ? 2 : name.includes(text) ? 3 : 4; };
  if (menuText.trim()) kinds.sort((a, b) => rank(a) - rank(b));
  if (line && !menuText) kinds.sort((a, b) => Number(lineFor(b.kind)?.id === line.id) - Number(lineFor(a.kind)?.id === line.id));
  const choose = (kind) => add(kind.kind, menu.at ?? null, { line: menu.line, from: menu.from });
  render(host, h("div", { class: "menu", style: { left: `${clamp(menu.x, 8, innerWidth - 328)}px`, top: `${clamp(menu.y, 8, innerHeight - 388)}px` } },
    h("p", { class: "menu-title" }, line ? `Add a check to “${line.name}”` : from ? `What comes after “${from.title}”?` : "Add a block"),
    h("input", { type: "search", class: "field", placeholder: "Find a block", "aria-label": "Find a block", value: menuText, oninput: (event) => { menuText = event.target.value; show({}); }, onkeydown: (event) => { if (event.key === "Enter" && kinds[0]) choose(kinds[0]); if (event.key === "ArrowDown") { event.preventDefault(); host.querySelector(".pick")?.focus(); } } }),
    h("ul", { onkeydown: walk }, kinds.length ? kinds.map((kind) => item(kind, () => choose(kind))) : h("li", { class: "empty" }, "No block has this name. Try another word, or use “Your own step”."))));
  if (fresh) host.querySelector("input").focus();
}
function walk(event) {
  if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
  event.preventDefault();
  const all = [...event.currentTarget.querySelectorAll(".pick")];
  all[clamp(all.indexOf(document.activeElement) + (event.key === "ArrowDown" ? 1 : -1), 0, all.length - 1)]?.focus();
}

// ---- Questions that lead to a block ----

const hasBlock = (question) => question.adds.some((kind) => store.project.blocks.some((block) => block.kind === kind));
function answer(question, yes) {
  edit((project) => { project.answers[question.id] = yes; });
  if (yes) { for (const kind of question.adds) if (!store.project.blocks.some((block) => block.kind === kind)) add(kind); }
  // A no takes back only what the question itself put there, and undo brings it back.
  else edit((project) => {
    const gone = new Set(project.blocks.filter((block) => question.adds.includes(block.kind)).map((block) => block.id));
    project.blocks = project.blocks.filter((block) => !gone.has(block.id));
    project.wires = project.wires.filter((wire) => !gone.has(wire.from) && !gone.has(wire.to));
    project.story = (project.story ?? []).filter((id) => !gone.has(id));
  }, "answer");
  if (!yes) show({ selected: [] });
}
const questions = (step) => h("section", { class: "questions" }, store.catalog.questions.filter((question) => question.step === step).map((question) => {
  const given = store.project.answers?.[question.id];
  const block = store.project.blocks.find((item) => question.adds.includes(item.kind));
  return h("fieldset", { "data-key": question.id, class: "question" }, h("legend", null, question.question), h("p", null, question.help),
    h("div", { class: "choice" }, [[true, "Yes"], [false, "No"]].map(([value, name]) => h("label", null, h("input", { type: "radio", name: `q-${question.id}`, checked: given === value, onchange: () => answer(question, value) }), h("span", null, name)))),
    given && hasBlock(question) && block && h("button", { type: "button", class: "link", onclick: () => openBlock(block.id) }, `Open “${block.title}”`),
    given && !hasBlock(question) && h("button", { type: "button", class: "btn", onclick: () => add(question.adds[0]) }, `Add “${store.kinds.get(question.adds[0]).title}” to the board`));
}));

// ---- The step itself ----

const todo = (step) => {
  const list = store.check?.steps.find((item) => item.id === step)?.todo ?? [];
  // A finished step needs one line. The points come back as soon as one of them is open again.
  if (list.length && list.every((entry) => entry.done)) return h("p", { class: "todo-done" }, mark("ahead", 20), "This step is complete.");
  return list.length > 0 && h("ul", { class: "todo" }, list.map((entry) => h("li", { "data-key": entry.id, class: entry.done ? "is-done" : "" }, mark(entry.done ? "ahead" : "todo", 18), entry.text)));
};
export function drawGuide() {
  if (!store.project) return;
  const at = STEPS.findIndex((step) => step.id === store.step), step = STEPS[at], next = STEPS[at + 1];
  const onBoard = step.id !== "rules" && step.id !== "overview";
  // A walkthrough has the whole window. Without it, a person decides how much room the list gets.
  find("#app").dataset.guide = store.follow ? "away" : onBoard && !store.library ? "folded" : "open";
  if (onBoard && !store.library) { render(find("#guide"), h("button", { type: "button", class: "unfold", "data-key": "unfold", "aria-expanded": "false", onclick: () => openLibrary(true) }, icon("unfold", 20), h("span", null, step.id === "ai" ? "Blocks" : step.name))); return; }
  const parts = {
    rules: () => h("div", { class: "aside" }, h("h2", { class: "h-m" }, "Where these rules go"), h("p", null, "Studio writes them to one file, geometer.charter.yaml. Your team, your coding assistant and Guard all read the same file.")),
    ai: () => palette("ai"),
    memory: () => [questions("memory"), store.project.blocks.some((block) => block.kind === "memory.store") && h("p", { class: "aside" }, "Drag a connection from the memory to each AI that may use it.")],
    modules: () => [questions("modules"), palette("modules")],
    overview: () => files(),
  }[step.id];
  render(find("#guide"),
    h("div", { "data-key": `step-${step.id}`, class: "guide-in" },
      onBoard && h("button", { type: "button", class: "btn is-round is-small guide-fold", "data-key": "fold", "aria-label": "Fold this side away", title: "Fold away, for a larger board", onclick: () => openLibrary(false) }, icon("fold", 18)),
      h(step.id === "overview" ? "h2" : "h1", { class: "h-l" }, step.title), h("p", { class: "lead" }, step.say), step.id !== "memory" && step.id !== "modules" && todo(step.id), parts(),
      h("div", { class: "guide-next" }, next ? h("button", { type: "button", class: "btn is-main", onclick: () => goTo(next.id) }, `Next step, ${next.name}`) : h("button", { type: "button", class: "btn is-main", onclick: save, disabled: store.busy === "save" }, store.saved ? "Save again" : "Save the project"))));
}
function files() {
  const { files: written, project_dir: folder } = store.server;
  const link = (href, name, say) => h("li", null, h("a", { href, target: "_blank", rel: "noopener" }, name), h("small", null, say));
  return [
    h("section", { class: "aside" }, h("h2", { class: "h-m" }, "Files"), h("p", null, store.saved && written.project ? "Saved in this folder." : "Studio will write two files to this folder."), h("p", { class: "path" }, folder),
      h("ul", { class: "files" }, h("li", null, h("b", null, "geometer.project.json"), h("small", null, "The board, to open again")), h("li", null, h("b", null, "geometer.charter.yaml"), h("small", null, "The rules, for your code and for Guard")))),
    h("section", { class: "aside" }, h("h2", { class: "h-m" }, "Pages to print"), h("ul", { class: "files" },
      link("/api/v1/report/review.html", "Rules on one page", "For the person who approves them"),
      link("/api/v1/report/bench.html", "Models compared", "Needs tests with two models"))),
    h("section", { class: "aside" }, h("h2", { class: "h-m" }, "Show it to someone"), h("button", { type: "button", class: "link", onclick: () => followStory({ tour: true }) }, "Follow one case on the board")),
  ];
}
