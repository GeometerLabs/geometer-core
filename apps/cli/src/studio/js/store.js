/**
 * The one place that holds the project and what the person is looking at. Every part of the page reads from here and draws again when it changes.
 *
 * A change goes through `edit`: it keeps the version before it (for undo), draws, and asks the server to check the design. The server is the
 * only one that knows the rules of the checks, so the page and the program can never disagree about them.
 */
import { api } from "./api.js";
import { idFrom } from "./dom.js";
import { GATE_WIDTH, LEAN, REF, WIDTH, fieldAt, lineX } from "./geometry.js";

/** On a phone the page is for reading and checking (phone.js): thirty blocks cannot be drawn with a finger. */
export const small = matchMedia("(max-width: 760px)");
const kept = (name) => { try { return localStorage.getItem(name); } catch { return null; } };

export const store = {
  catalog: null, kinds: new Map(), controls: new Map(),
  /** What the server said about the folder, the models and the waiting steps. */
  server: null,
  project: null, check: null,
  step: "ai", selected: [], wire: null, line: null,
  lens: "names", dock: null, menu: null, start: false,
  /** Whether the left side with the blocks is open. A person can fold it away to give the board more room, and Studio remembers that. */
  library: (kept("studio-library") ?? (innerWidth > 1060 ? "open" : "folded")) === "open",
  /** One request to the board: bring this block into view, and come nearer when it is too small to read. */
  look: null,
  /** A test or the story that is being shown on the board: see follow.js. */
  follow: null,
  saved: true, busy: "", message: null, question: null,
};

const listeners = new Set();
export const listen = (draw) => listeners.add(draw);
let waiting = false;
/** Draws once for all changes of the same moment. */
export function draw() {
  if (waiting) return;
  waiting = true;
  queueMicrotask(() => { waiting = false; for (const listener of listeners) listener(store); });
}
export function show(changes) { Object.assign(store, changes); draw(); }

const past = [], future = [];
export const history = { get undo() { return past.length > 0; }, get redo() { return future.length > 0; } };

let run = 0, timer;
/** Asks the server to check the design. Only the newest answer counts. */
async function recheck() {
  const mine = ++run;
  try {
    const check = await api.check(store.project);
    if (mine === run) show({ check, message: store.message?.from === "check" ? null : store.message });
  } catch (error) {
    if (mine === run) show({ message: { tone: "no", text: error.message, from: "check" } });
  }
}

/**
 * Changes the project. `change` gets a copy that it may write to. `same` joins a row of small changes (typing, moving with the arrow keys)
 * into one step of undo.
 */
let last = null;
export function edit(change, same = null) {
  const next = structuredClone(store.project);
  change(next);
  if (!same || same !== last) past.push(store.project);
  if (past.length > 100) past.shift();
  last = same;
  future.length = 0;
  show({ project: next, saved: false });
  clearTimeout(timer);
  timer = setTimeout(recheck, 90);
}
function step(from, to) {
  if (!from.length) return;
  to.push(store.project);
  last = null;
  const project = from.pop();
  const alive = new Set(project.blocks.map((block) => block.id));
  show({ project, saved: false, follow: null, selected: store.selected.filter((id) => alive.has(id)), wire: null, line: project.lines.some((l) => l.id === store.line) ? store.line : null });
  recheck();
}
export const undo = () => step(past, future);
export const redo = () => step(future, past);

/** Opens a block from anywhere on the page, so that its details show and its name can be read on the board. */
export const openBlock = (id, more = {}) => show({ selected: [id], wire: null, line: null, look: { id, near: true }, ...more });
export function openLibrary(open) {
  try { localStorage.setItem("studio-library", open ? "open" : "folded"); } catch { /* A browser may forbid storage. Then it is open again next time. */ }
  show({ library: open });
}

/** Takes a whole new project from the server (opened, new, or read from the folder). */
export function take(server, extra = {}) {
  past.length = 0; future.length = 0; last = null;
  show({ server, project: server.check.project, check: server.check, saved: server.saved, selected: [], wire: null, line: null, follow: null, menu: null, message: null, ...extra });
}
export async function begin() {
  const [catalog, server] = await Promise.all([api.catalog(), api.state()]);
  store.catalog = catalog;
  store.kinds = new Map(catalog.blocks.map((kind) => [kind.kind, kind]));
  store.controls = new Map(catalog.controls.map((control) => [control.id, control.name]));
  const fresh = server.opened === "none" || server.opened === "broken";
  take(server, { start: fresh, step: fresh ? "rules" : "ai", message: server.open_error ? { tone: "no", text: server.open_error } : null });
}
export async function open(request, step = "ai") {
  show({ busy: "open" });
  try { take(await api.open(request), { start: false, step, busy: "" }); return true; }
  catch (error) { show({ busy: "", message: { tone: "no", text: error.message } }); return false; }
}
export async function save() {
  show({ busy: "save" });
  const project = store.project;
  try {
    const server = await api.save(project);
    // The person may have changed something while the files were written.
    show({ server, check: store.project === project ? server.check : store.check, saved: store.project === project, busy: "", message: { tone: "ok", text: `Saved ${server.files.project.split("/").pop()} and ${server.files.charter.split("/").pop()} in ${server.project_dir}` } });
  } catch (error) { show({ busy: "", message: { tone: "no", text: error.message } }); }
}

// ---- Reading the project ----

export const kindOf = (block) => store.kinds.get(block.kind) ?? { shape: "tool", accent: "ink", icon: "dot", group: "work", plain: "", title: block.kind };
export const blockOf = (id, project = store.project) => project.blocks.find((block) => block.id === id);
export const widthOf = (block) => (kindOf(block).shape === "gate" ? GATE_WIDTH : WIDTH);
/** The checks that stand on a line, from the top down: the order in which a reader meets them. */
export const checksOn = (id, project = store.project) => project.blocks.filter((block) => block.line === id).sort((a, b) => a.y - b.y);
export const linesInOrder = (project = store.project) => [...project.lines].sort((a, b) => a.x - b.x);
/** The lines between two blocks, in the order in which a wire meets them. A block that stands on a line belongs to both of its sides. */
export function linesBetween(a, b, project = store.project) {
  const lines = linesInOrder(project).filter((line) => {
    if (a.line === line.id || b.line === line.id) return false;
    return (a.x < lineX(line, a.y)) !== (b.x < lineX(line, b.y));
  });
  return a.x <= b.x ? lines : lines.reverse();
}

// ---- Changing the project ----

/** A complete block of one kind, with its own copy of the rules and limits, so that a project file can be read without Studio. */
function blockFrom(kind, project, at) {
  const plain = store.kinds.get(kind);
  const taken = new Set(project.blocks.map((block) => block.id));
  return {
    id: idFrom(kind.split(".").slice(1).join("-"), taken), kind, title: plain.title, note: plain.plain, x: Math.round(at.x), y: Math.round(at.y), line: null,
    rules: structuredClone({ ahead: [], waits: [], stopped: [], ...plain.rules }), limits: structuredClone(plain.limits ?? []),
    choices: Object.fromEntries((plain.choices ?? []).map((choice) => [choice.id, choice.value])), off: [],
  };
}
/** The free height on a line or in a column that is nearest to the wanted one, so that a new block never lands on another one. */
function freeHeight(blocks, near, y, step = 110) {
  for (let i = 0; i < 40; i += 1) {
    const at = y + (i % 2 ? 1 : -1) * Math.ceil(i / 2) * step;
    if (blocks.every((block) => Math.abs(block.y - at) >= step - 10 || !near(block))) return at;
  }
  return y;
}
export function standOn(block, line) { block.line = line.id; block.x = Math.round(lineX(line, block.y)); }

/** The line where a check of this kind does its work: private data before the first AI, claims and steps after it. */
export function lineFor(kind, project = store.project) {
  const lines = linesInOrder(project);
  if (!lines.length) return null;
  const first = store.kinds.get(kind)?.adds ?? [];
  const agents = project.blocks.filter((block) => kindOf(block).shape === "agent");
  const middle = agents.length ? agents.reduce((sum, block) => sum + block.x, 0) / agents.length : 0;
  const before = lines.filter((line) => line.x < middle), after = lines.filter((line) => line.x >= middle);
  if (first.some((control) => ["read-only", "right-account", "fair-share", "closed-room"].includes(control))) return lines[0];
  if (first.some((control) => ["hide", "one-client", "where"].includes(control))) return before.at(-1) ?? lines[0];
  return after[0] ?? lines.at(-1);
}

/**
 * Puts a new block on the board and selects it. Without a place, a check goes to the line where it works, and everything else goes to the field
 * where the blocks of its group already are.
 */
export function add(kind, at = null, { line = null, from = null, to = null } = {}) {
  const plain = store.kinds.get(kind);
  let made;
  edit((project) => {
    const gate = plain.shape === "gate";
    const target = gate ? project.lines.find((item) => item.id === line) ?? (at ? null : lineFor(kind, project)) : null;
    let place = at;
    if (!place && target) {
      const y = freeHeight(project.blocks, (block) => block.line === target.id, 400);
      place = { x: lineX(target, y), y };
    } else if (!place) {
      const same = project.blocks.filter((block) => kindOf(block).group === plain.group);
      const agents = project.blocks.filter((block) => kindOf(block).shape === "agent");
      const pool = same.length ? same : agents.length ? agents : project.blocks;
      const base = pool.length ? pool[pool.length - 1] : { x: 400, y: 300 };
      const y = freeHeight(project.blocks, (block) => Math.abs(block.x - (base.x + LEAN * (base.y - block.y))) < WIDTH, base.y + 110);
      place = { x: base.x + LEAN * (base.y - y), y };
    }
    made = blockFrom(kind, project, place);
    if (target) standOn(made, target);
    project.blocks.push(made);
    if (from) project.wires.push({ from, to: made.id, carries: "" });
    if (to) project.wires.push({ from: made.id, to, carries: "" });
  });
  show({ selected: [made.id], wire: null, line: null, menu: null, follow: null, look: { id: made.id, near: false } });
  return made.id;
}
/** What closes the hole that a test found: a check that is switched off is switched on again, otherwise a new check is added. */
export function repairOf(test, kind, line = null) {
  const controls = store.catalog.tests.find((item) => item.id === test)?.stopped_by ?? [];
  const off = store.project.blocks.find((block) => block.off?.some((control) => controls.includes(control)));
  if (!off) return { name: `Add “${store.kinds.get(kind).title}”`, run: () => add(kind, null, { line }) };
  return { name: `Switch on “${off.title}”`, run: () => {
    edit((project) => { const block = blockOf(off.id, project); block.off = block.off.filter((control) => !controls.includes(control)); });
    openBlock(off.id, { follow: null });
  } };
}

export function connect(from, to) {
  if (from === to || store.project.wires.some((wire) => wire.from === from && wire.to === to)) return;
  edit((project) => project.wires.push({ from, to, carries: "" }));
  show({ wire: { from, to }, selected: [], line: null });
}
export function removeSelected() {
  const { selected, wire, line } = store;
  if (selected.length) edit((project) => {
    project.blocks = project.blocks.filter((block) => !selected.includes(block.id));
    project.wires = project.wires.filter((item) => !selected.includes(item.from) && !selected.includes(item.to));
    project.story = (project.story ?? []).filter((id) => !selected.includes(id));
  });
  else if (wire) edit((project) => { project.wires = project.wires.filter((item) => item.from !== wire.from || item.to !== wire.to); });
  else if (line) removeLine(line);
  show({ selected: [], wire: null, line: null, follow: null });
}
export function duplicate() {
  const copies = [];
  edit((project) => {
    for (const id of store.selected) {
      const copy = structuredClone(blockOf(id, project));
      copy.id = idFrom(copy.id.replace(/-\d+$/, ""), new Set(project.blocks.map((block) => block.id)));
      copy.y += 96; copy.x -= Math.round(96 * LEAN);
      project.blocks.push(copy); copies.push(copy.id);
    }
  });
  show({ selected: copies });
}
/** A new line in the widest free place, with one new field on its right. */
export function addLine() {
  let id;
  edit((project) => {
    const xs = [...new Set(project.blocks.filter((block) => !block.line).map((block) => Math.round((block.x - LEAN * (REF - block.y)) / 10) * 10))].sort((a, b) => a - b);
    const taken = project.lines.map((line) => line.x);
    let best = { gap: 0, x: (xs.at(-1) ?? 300) + 150 };
    for (let i = 1; i < xs.length; i += 1) {
      const gap = xs[i] - xs[i - 1], x = (xs[i] + xs[i - 1]) / 2;
      if (gap > best.gap && taken.every((line) => line < xs[i - 1] || line > xs[i])) best = { gap, x };
    }
    id = idFrom("line", new Set(project.lines.map((line) => line.id)));
    project.lines.push({ id, name: "New line", x: Math.round(best.x) });
    project.lines.sort((a, b) => a.x - b.x);
    project.fields.splice(project.lines.findIndex((line) => line.id === id) + 1, 0, "New field");
  });
  show({ line: id, selected: [], wire: null });
}
/** Takes a line away. Its checks stay on the board, but they stand on no line, and Studio says so. */
function removeLine(id) {
  edit((project) => {
    const at = linesInOrder(project).findIndex((line) => line.id === id);
    project.lines = linesInOrder(project).filter((line) => line.id !== id);
    project.fields.splice(at + 1, 1);
    for (const block of project.blocks) if (block.line === id) block.line = null;
  });
}
export { fieldAt };
