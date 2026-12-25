/**
 * The board: fields with leaning lines between them, blocks, wires, and the point that travels along them.
 *
 * Blocks are HTML (text wraps, and a keyboard and a screen reader can use them). Fields, lines and wires are SVG under them. Everything lives in
 * one "world" that is moved and scaled as a whole, so moving the view is cheap. The names of the fields and lines stay at the top of the window.
 */
import { clamp, count, find, h, render, s } from "./dom.js";
import { LEAN, REACH, fieldAt, lineX, meets, wirePath } from "./geometry.js";
import { icon, mark, PLACES } from "./icons.js";
import { card, followStory, go, stop } from "./follow.js";
import { add, addLine, blockOf, checksOn, connect, draw, duplicate, edit, kindOf, linesBetween, linesInOrder, openBlock, removeSelected, show, small, standOn, store, widthOf } from "./store.js";

/** `auto` is true while the whole board is shown: then it fits itself again when the window changes. It ends when the person moves the view. */
const view = { x: 60, y: 60, z: 0.8, auto: true };
/** The height of the names at the top edge, and of the tools at the bottom edge. */
const HEAD = 46;
/** Heights as the browser drew them: a wire needs to know where a block ends. */
const heights = new Map();
/** Positions while something is being dragged. They reach the project once, at the end, so that undo has one step. */
let live = new Map(), liveLine = null;
let gesture = null, wiring = null, fitted = null;
const calm = matchMedia("(prefers-reduced-motion: reduce)");

const board = () => find("#board");
const project = () => store.project;
const at = (block) => live.get(block.id) ?? block;
const box = (block) => ({ ...block, x: at(block).x, y: at(block).y, w: widthOf(block), h: heights.get(block.id) ?? 60 });
const lines = () => linesInOrder().map((line) => (liveLine?.id === line.id ? { ...line, x: liveLine.x } : line));
const toWorld = (x, y) => { const r = board().getBoundingClientRect(); return { x: (x - r.left - view.x) / view.z, y: (y - r.top - view.y) / view.z }; };

// ---- The view ----

function place() {
  find("#world").style.transform = `translate(${view.x}px, ${view.y}px) scale(${view.z})`;
  // Names never get smaller than 13.5 pixels on the screen, and pictures inside blocks make room for them.
  find("#blocks").style.setProperty("--k", String(clamp(0.93 / view.z, 1, 1.65)));
  board().toggleAttribute("data-far", view.z < 0.8);
  heads(); map();
}
function measure() { for (const element of find("#blocks").children) heights.set(element.dataset.id, element.offsetHeight); }
/** The part of the board that nothing covers. The details, the parts below and the words of a walkthrough lie over its edges. */
function room() {
  const r = board().getBoundingClientRect(), panel = find("#inspect").getBoundingClientRect();
  const below = find("#caption .cap")?.offsetHeight ?? 0, dock = find("#dock .dock-body")?.offsetHeight ?? 0;
  // The buttons need one row or two, and they are away while a part below is open.
  const tools = (find("#tools").offsetHeight || 36) + 32;
  return { w: Math.max(260, r.width - panel.width), h: Math.max(140, r.height - HEAD - (below ? below + 28 : tools + dock)) };
}
const bounds = (boxes) => {
  const x = Math.min(...boxes.map((b) => b.x - b.w / 2)), y = Math.min(...boxes.map((b) => b.y - b.h / 2));
  return { x, y, w: Math.max(...boxes.map((b) => b.x + b.w / 2)) - x, h: Math.max(...boxes.map((b) => b.y + b.h / 2)) - y };
};
/** The view that shows an area in the middle of the free part of the board, but never empty paper beside the drawing. */
function onto(area, low, high, pad = 34) {
  const free = room(), all = bounds(project().blocks.map(box)), z = clamp(Math.min((free.w - 2 * pad) / area.w, (free.h - 2 * pad) / area.h), low, high);
  const along = (size, middle, start, length) => {
    const first = size - pad - (start + length) * z, last = pad - start * z;
    // A drawing that is smaller than the free part stands in its middle.
    return first > last ? (first + last) / 2 : clamp(size / 2 - middle * z, first, last);
  };
  return { z, x: along(free.w, area.x + area.w / 2, all.x, all.w), y: HEAD + along(free.h, area.y + area.h / 2, all.y, all.h) };
}
const whole = () => (project().blocks.length ? onto(bounds(project().blocks.map(box)), 0.3, 1.1, 26) : { x: 80, y: 80, z: 0.8 });

let flight = 0;
function land(to) {
  cancelAnimationFrame(flight); flight = 0;
  Object.assign(view, to); place(); measure(); wires();
}
/** Moves the view so that a person can see where it goes. Nearer and further away feel even when the zoom changes by the same share each time. */
function fly(to, length = 620) {
  if (calm.matches || !length || Math.abs(to.x - view.x) + Math.abs(to.y - view.y) < 2 && Math.abs(to.z - view.z) < 0.005) { land(to); return; }
  cancelAnimationFrame(flight);
  const cx = board().clientWidth / 2, cy = board().clientHeight / 2, middle = (v) => ({ x: (cx - v.x) / v.z, y: (cy - v.y) / v.z, z: v.z });
  const a = middle(view), b = middle(to), start = performance.now();
  const move = (now) => {
    const t = Math.min(1, (now - start) / length), e = t < 0.5 ? 4 * t ** 3 : 1 - (2 - 2 * t) ** 3 / 2;
    if (t === 1) { land(to); return; }
    const z = a.z * (b.z / a.z) ** e;
    Object.assign(view, { z, x: cx - (a.x + (b.x - a.x) * e) * z, y: cy - (a.y + (b.y - a.y) * e) * z });
    place();
    flight = requestAnimationFrame(move);
  };
  flight = requestAnimationFrame(move);
}
export function fit(slow = false) {
  view.auto = true; before = null;
  if (slow === true) { fly(whole()); return; }
  // Larger words need more height, so the first fit can be a little off. The second one is right.
  land(whole()); land(whole());
}
/** The person takes the view over: nothing moves it by itself any more. */
const mine = () => { cancelAnimationFrame(flight); flight = 0; view.auto = false; before = null; };
function zoom(factor, x, y) {
  mine();
  const r = board().getBoundingClientRect();
  const px = (x ?? r.left + r.width / 2) - r.left, py = (y ?? r.top + r.height / 2) - r.top;
  const z = clamp(view.z * factor, 0.25, 2.2);
  land({ z, x: px - (px - view.x) * (z / view.z), y: py - (py - view.y) * (z / view.z) });
}
/** Moves the view only so far that a point is not hidden by a panel. */
function reveal(point, pad = 130) {
  const free = room(), x = point.x * view.z + view.x, y = point.y * view.z + view.y, low = HEAD + free.h - 60;
  const dx = x > free.w - pad ? free.w - pad - x : x < pad ? pad - x : 0;
  const dy = y > low ? low - y : y < HEAD + 50 ? HEAD + 50 - y : 0;
  if (dx || dy) { view.auto = false; fly({ x: view.x + dx, y: view.y + dy, z: view.z }, 260); }
}
/** Where the view was before a chosen block made it come nearer. It goes back there when the person lets go of the block. */
let before = null;
function near(block) {
  if (view.z >= 0.9) { reveal(block); return; }
  before ??= { ...view };
  view.auto = false;
  // The blocks that it is connected to belong to the picture, as long as all of them fit.
  const ids = new Set(project().wires.flatMap((wire) => (wire.from === block.id ? [wire.to] : wire.to === block.id ? [wire.from] : [])));
  const around = bounds([block, ...project().blocks.filter((other) => ids.has(other.id))].map(box)), free = room();
  fly(around.w < (free.w - 68) / 0.95 && around.h < (free.h - 68) / 0.95 ? onto(around, 0.95, 1.1) : onto(bounds([box(block)]), 0.95, 1.05));
}
function goBack() {
  if (!before) return;
  const to = before;
  if (to.auto) fit(true); else { before = null; fly({ x: to.x, y: to.y, z: to.z }); }
}

// ---- Fields and lines ----

const FAR = 9000;
/** The colour of a field: where an AI works, or one of the two quiet ones. */
const toneOf = (i, row) => (project().blocks.some((block) => kindOf(block).shape === "agent" && fieldAt(row, at(block).x, at(block).y) === i) ? " is-ai" : i % 2 ? " is-odd" : "");
function ground() {
  const row = lines(), edge = (line, y) => `${lineX(line, y)} ${y}`;
  const nodes = project().fields.map((_, i) => {
    const left = row[i - 1], right = row[i];
    const points = [left ? edge(left, -FAR) : `${-FAR} ${-FAR}`, right ? edge(right, -FAR) : `${FAR} ${-FAR}`, right ? edge(right, FAR) : `${FAR} ${FAR}`, left ? edge(left, FAR) : `${-FAR} ${FAR}`];
    return s("polygon", { "data-key": `f${i}`, class: `field${toneOf(i, row)}`, points: points.join(" ") });
  });
  for (const line of row) {
    const lit = store.follow?.stops[store.follow.at].line === line.id || gesture?.near === line.id || store.line === line.id;
    nodes.push(s("line", { "data-key": `l${line.id}`, class: `line${lit ? " is-lit" : ""}`, x1: lineX(line, -FAR), y1: -FAR, x2: lineX(line, FAR), y2: FAR }));
    nodes.push(s("line", { "data-key": `h${line.id}`, "data-line": line.id, class: "line-grip", x1: lineX(line, -FAR), y1: -FAR, x2: lineX(line, FAR), y2: FAR }));
  }
  render(find("#ground"), ...nodes);
}
/** The names at the top edge: one for each field, and a flag for each line that a person can drag. */
function heads() {
  if (!project()) return;
  const width = board().clientWidth, row = lines();
  const top = (line, y) => lineX(line, (y - view.y) / view.z) * view.z + view.x;
  const nodes = project().fields.map((name, i) => {
    // Half of a flag, from the length of its name, so that a field name never slides under it.
    const half = (line) => (Math.min(165, line.name.length * 7.200 + 22) + (store.follow ? 10 : 32)) / 2;
    const from = Math.max(0, row[i - 1] ? top(row[i - 1], 17) + half(row[i - 1]) : 0), to = Math.min(width, row[i] ? top(row[i], 17) - half(row[i]) : width);
    return h("p", { "data-key": `f${i}`, class: `field-name${toneOf(i, row)}`, hidden: to - from < 74, style: { left: `${from}px`, width: `${Math.max(0, to - from)}px` } }, h("span", null, name));
  });
  for (const line of row) nodes.push(h("div", { "data-key": `l${line.id}`, class: `flag${store.line === line.id ? " is-on" : ""}`, "data-line": line.id, style: { left: `${top(line, 17)}px` } },
    h("button", { type: "button", class: "flag-name", "data-line": line.id, title: "Drag to move the line. Click to see its checks.", onclick: () => pickLine(line.id), onkeydown: (event) => nudgeLine(event, line.id) }, line.name),
    h("button", { type: "button", class: "flag-add", "aria-label": `Add a check to the line ${line.name}`, title: "Add a check to this line", onclick: (event) => { const r = event.currentTarget.getBoundingClientRect(); show({ menu: { x: r.left, y: r.bottom + 6, line: line.id } }); } }, icon("plus", 16))));
  render(find("#heads"), ...nodes);
}
const pickLine = (id) => show({ line: id, selected: [], wire: null, menu: null });
function nudgeLine(event, id) {
  if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
  event.preventDefault(); event.stopPropagation();
  moveLine(id, project().lines.find((line) => line.id === id).x + (event.key === "ArrowLeft" ? -10 : 10), `line-${id}`);
}
/** A line stays between its neighbours, so that the order of the fields never changes. Its checks move with it. */
function between(id, x) {
  const row = linesInOrder(), i = row.findIndex((line) => line.id === id);
  return clamp(Math.round(x), (row[i - 1]?.x ?? -FAR) + 60, (row[i + 1]?.x ?? FAR) - 60);
}
function moveLine(id, x, same = null) {
  edit((next) => {
    const line = next.lines.find((item) => item.id === id);
    line.x = between(id, x);
    for (const block of next.blocks) if (block.line === id) standOn(block, line);
  }, same);
}

// ---- Blocks ----

function countsOf(block) {
  const marks = PLACES.filter((p) => block.rules[p.id].length);
  return marks.length > 0 && h("span", { class: "bk-counts" }, marks.map((p) => h("span", { title: `${p.name}: ${count(block.rules[p.id].length, "rule")}` }, mark(p.id, 15), block.rules[p.id].length)));
}
const short = (limit) => `${Number(limit.value).toLocaleString("en")} ${limit.unit}`;
function blockNode(block) {
  const kind = kindOf(block), stopNow = store.follow?.stops[store.follow.at];
  const lit = stopNow && (stopNow.block === block.id || stopNow.checks?.includes(block.id));
  const passed = store.follow?.stops.slice(0, store.follow.at).some((item) => item.block === block.id || item.checks?.includes(block.id));
  const problem = store.check?.problems.find((item) => item.block === block.id);
  const loose = kind.shape === "gate" && !block.line && !project().wires.some((wire) => wire.from === block.id || wire.to === block.id);
  const { x, y } = at(block), w = widthOf(block);
  const detail = store.lens === "limits" ? (block.limits.length > 0 ? h("span", { class: "bk-limits" }, block.limits.map((limit) => h("span", null, short(limit)))) : null) : store.lens === "rules" || kind.shape === "gate" ? countsOf(block) : null;
  const where = block.line ? `, a check on the line ${project().lines.find((line) => line.id === block.line)?.name}` : "";
  return h("div", {
    "data-key": block.id, "data-id": block.id, "data-accent": kind.accent, tabindex: "0",
    // A group, not a button: it holds the button that starts a connection.
    role: "group", "aria-roledescription": "block",
    class: ["bk", `bk-${kind.shape}`, store.selected.includes(block.id) && "is-on", lit && "is-lit", stopNow && !stopNow.whole && !lit && !passed && "is-dim", loose && "is-loose", block.off?.length && "is-off", lit && stopNow.end === "through" && "is-hit"].filter(Boolean).join(" "),
    "aria-label": `${block.title}${where}${store.selected.includes(block.id) ? ", chosen" : ""}`,
    style: { width: `${w}px`, transform: `translate(${x - w / 2}px, ${y}px) translateY(-50%)` },
  },
  kind.shape !== "gate" && icon(kind.icon ?? "dot", 20),
  h("span", { class: "bk-text" }, h("span", { class: "bk-name" }, block.title), detail, block.off?.length > 0 && h("span", { class: "bk-off" }, "Switched off")),
  problem && !stopNow && h("span", { class: `bk-flag is-${problem.level}`, title: problem.text }, "!"),
  h("button", { type: "button", class: "port", "data-port": block.id, tabindex: store.selected.includes(block.id) ? "0" : "-1", "aria-label": `Connect ${block.title} to another block`, title: "Drag to another block to connect them", onkeydown: (event) => { if (event.key === "Enter" || event.key === " ") { event.preventDefault(); event.stopPropagation(); wiring = { from: block.id, keys: true }; board().toggleAttribute("data-wiring", true); show({ message: { tone: "wait", text: `Now choose the block that comes after “${block.title}”, and press Enter. Escape stops.` } }); } } }));
}

// ---- Wires ----

function wires() {
  if (!project()) return;
  const boxes = project().blocks.map(box), byId = new Map(boxes.map((b) => [b.id, b]));
  const stopNow = store.follow?.stops[store.follow.at];
  const seen = store.follow?.stops.slice(0, store.follow.at + 1).filter((item) => item.wire).map((item) => item.wire.join(">")) ?? [];
  const nodes = [];
  for (const wire of project().wires) {
    const a = byId.get(wire.from), b = byId.get(wire.to);
    if (!a || !b) continue;
    const key = `${wire.from}>${wire.to}`, d = wirePath(a, b, boxes);
    const on = store.wire?.from === wire.from && store.wire?.to === wire.to || store.selected.includes(wire.from) || store.selected.includes(wire.to);
    nodes.push(s("g", { "data-key": key, class: ["wire", on && "is-on", seen.includes(key) && "is-path", stopNow && !stopNow.whole && !seen.includes(key) && "is-dim"].filter(Boolean).join(" ") },
      s("path", { class: "wire-line", d, "marker-end": "url(#tip)" }),
      s("path", { class: "wire-hit", d, "data-wire": key }, s("title", null, `${a.title} to ${b.title}${wire.carries ? `. Carries ${wire.carries.toLowerCase()}` : ""}`))));
  }
  const tip = s("defs", { "data-key": "defs" }, s("marker", { id: "tip", viewBox: "0 0 10 10", refX: 1.500, refY: 5, markerUnits: "userSpaceOnUse", markerWidth: 12, markerHeight: 12, orient: "auto-start-reverse" }, s("path", { d: "M0 0 9 5 0 10Z", class: "tip" })));
  render(find("#wires"), tip, ...nodes);
  crossings(byId);
}
/** A point where a wire crosses a line. A line without a working check shows a red bar there: that is the hole in the design. */
function crossings(byId) {
  const dots = [], shown = { ...project(), blocks: [...byId.values()], lines: lines() };
  for (const wire of project().wires) {
    const a = byId.get(wire.from), b = byId.get(wire.to);
    if (!a || !b) continue;
    const path = find(`#wires [data-key="${CSS.escape(`${wire.from}>${wire.to}`)}"] .wire-line`);
    for (const line of linesBetween(a, b, shown)) {
      const point = path && meets(path, line);
      if (!point) continue;
      const open = !checksOn(line.id).some((check) => (kindOf(check).adds ?? []).some((control) => !check.off?.includes(control)) || check.kind.endsWith(".custom"));
      dots.push(open
        ? s("g", { class: "cross is-open", transform: `translate(${point.x} ${point.y})` }, s("circle", { r: 13 }), s("path", { d: "m-6 6 12-12" }))
        : s("circle", { class: "cross", cx: point.x, cy: point.y, r: 6.500 }));
    }
  }
  render(find("#wires"), ...[...find("#wires").children].filter((node) => !node.classList.contains("crosses")).map((node) => node.cloneNode(true)), s("g", { "data-key": "crosses", class: "crosses" }, ...dots));
}

// ---- The point that travels ----

let shown = null, frame = 0, dwell = 0;
const token = { key: null, at: 0, x: 0, y: 0 };
/**
 * The view for one stop: the block with the one before it, or a whole line with its checks. The first block shows where the case goes next.
 * A test runs over the whole board and the view comes nearer only at its end, because a view that moves at each step is hard to follow.
 */
function viewOf(now) {
  if (now.whole || store.follow.kind === "test" && !now.end) return whole();
  const here = (now.block ? [now.block] : now.checks ?? []).map((id) => blockOf(id)).filter(Boolean).map(box), wire = now.wire ?? store.follow.stops[store.follow.at + 1]?.wire;
  const from = wire && blockOf(now.wire ? wire[0] : wire[1]), free = room();
  if (!here.length) return whole();
  const both = from ? bounds([...here, box(from)]) : null;
  const fits = both && both.w < (free.w - 68) / 0.74 && both.h < (free.h - 68) / 0.74;
  // A line with its checks is taller than one block. It has to fit as a whole, so the view may go further away.
  return onto(fits ? both : bounds(here), now.line ? 0.5 : 0.7, 1.12);
}
const drawn = (key) => find(`#wires [data-key="${CSS.escape(key)}"] .wire-line`);
function travel() {
  const { follow } = store;
  if (!follow) {
    if (!shown) return;
    cancelAnimationFrame(frame); clearTimeout(dwell); frame = dwell = 0; shown = null; token.key = null;
    render(find("#above")); fit(true);
    return;
  }
  const id = `${follow.kind}:${follow.id ?? ""}:${follow.at}`;
  if (shown === id) { if (follow.playing && !frame && !dwell) wait(follow); return; }
  cancelAnimationFrame(frame); clearTimeout(dwell); frame = dwell = 0;
  const begins = shown === null;
  shown = id;
  const now = follow.stops[follow.at], block = now.block && blockOf(now.block), key = now.wire?.join(">");
  view.auto = Boolean(now.whole); before = null;
  // The first card of an example shows the whole board at once. Every other stop is reached on the way.
  if (begins && now.whole) fit(); else fly(viewOf(now), begins ? 760 : 680);
  if (!key || !drawn(key)) {
    const target = block ?? blockOf(now.checks?.[0] ?? "");
    token.key = null;
    if (target && !now.whole) { token.x = target.x; token.y = target.y - box(target).h / 2 - 16; } else token.x = NaN;
    paintToken(now); wait(follow);
    return;
  }
  const line = now.line && lines().find((item) => item.id === now.line);
  const goalOn = (path) => (line ? Math.max(0, (meets(path, line)?.at ?? path.getTotalLength()) - 11) : path.getTotalLength() - (now.end ? 30 : 0));
  const goal = goalOn(drawn(key)), from = token.key === key && token.at <= goal ? token.at : 0;
  token.key = key;
  const start = performance.now(), length = calm.matches ? 0 : 320 + Math.abs(goal - from) * 2.2;
  const move = (time) => {
    const t = length ? Math.min(1, (time - start) / length) : 1, e = t < 0.5 ? 2 * t * t : 1 - (2 - 2 * t) ** 2 / 2;
    // The wires are drawn again when the view lands, so the path is looked up each time.
    const path = drawn(key);
    if (!path) { frame = 0; return; }
    token.at = from + ((t === 1 ? goalOn(path) : goal) - from) * e;
    const p = path.getPointAtLength(token.at);
    token.x = p.x; token.y = p.y;
    paintToken(t === 1 ? now : null);
    frame = t < 1 ? requestAnimationFrame(move) : 0;
    if (t === 1) wait(follow);
  };
  frame = requestAnimationFrame(move);
}
function paintToken(end) {
  if (Number.isNaN(token.x)) { render(find("#above")); return; }
  const sign = end?.end && mark(end.end, 44);
  if (sign) { sign.setAttribute("x", token.x - 22); sign.setAttribute("y", token.y - 22); }
  render(find("#above"), sign ? s("g", { class: "token-end" }, s("circle", { cx: token.x, cy: token.y, r: 27 }), sign) : s("circle", { class: "token", cx: token.x, cy: token.y, r: 11 }));
}
/** Leaves time to read the sentence, then goes on. */
function wait(follow) {
  if (!follow.playing) return;
  clearTimeout(dwell);
  const text = follow.stops[follow.at].say;
  dwell = setTimeout(() => {
    dwell = 0;
    if (store.follow !== follow) return;
    if (follow.at < follow.stops.length - 1) show({ follow: { ...follow, at: follow.at + 1 } }); else show({ follow: { ...follow, playing: false } });
  }, follow.kind === "test" && follow.at && follow.at < follow.stops.length - 1 ? 700 : 1300 + text.length * 38);
}

const caption = () => render(find("#caption"), store.follow && card());

// ---- The small map and the tools ----

let mapBox = null;
function map() {
  const host = find("#map"), all = project()?.blocks.map(box) ?? [];
  const r = board().getBoundingClientRect(), free = { x: -view.x / view.z, y: -view.y / view.z, w: r.width / view.z, h: r.height / view.z };
  const left = Math.min(...all.map((b) => b.x - 100)), right = Math.max(...all.map((b) => b.x + 100)), top = Math.min(...all.map((b) => b.y - 60)), bottom = Math.max(...all.map((b) => b.y + 60));
  const whole = !all.length || store.follow || left > free.x - 60 && right < free.x + free.w + 60 && top > free.y - 90 && bottom < free.y + free.h + 60;
  host.toggleAttribute("data-off", Boolean(whole));
  if (whole) return;
  mapBox = { x: left, y: top, w: right - left, h: bottom - top };
  host.setAttribute("viewBox", `${left} ${top} ${mapBox.w} ${mapBox.h}`);
  render(host, ...lines().map((line) => s("line", { class: "line", x1: lineX(line, top), y1: top, x2: lineX(line, bottom), y2: bottom })),
    ...all.map((b) => s("rect", { class: `map-${kindOf(b).shape}`, x: b.x - b.w / 2, y: b.y - b.h / 2, width: b.w, height: b.h, rx: kindOf(b).shape === "agent" || kindOf(b).shape === "person" ? b.h / 2 : 0 })),
    s("rect", { class: "map-view", x: free.x, y: free.y, width: free.w, height: free.h }));
}
const lenses = [["names", "Names"], ["rules", "Rules"], ["limits", "Limits"]];
function tools() {
  if (store.follow) { render(find("#tools")); return; }
  render(find("#tools"),
    h("div", { class: "tool-group" },
      h("button", { type: "button", class: "btn is-main", onclick: () => followStory() }, icon("play", 16), "Follow one case"),
      h("button", { type: "button", class: "btn", onclick: addLine }, "Add a line")),
    h("fieldset", { class: "choice" }, h("legend", null, "Show"), lenses.map(([id, name]) => h("label", null, h("input", { type: "radio", name: "lens", value: id, checked: store.lens === id, onchange: () => show({ lens: id }) }), h("span", null, name)))),
    h("div", { class: "tool-group" },
      h("button", { type: "button", class: "btn is-round", "aria-label": "Smaller", title: "Smaller (−)", onclick: () => zoom(1 / 1.25) }, icon("minus", 18)),
      h("button", { type: "button", class: "btn is-round", "aria-label": "Larger", title: "Larger (+)", onclick: () => zoom(1.25) }, icon("plus", 18)),
      h("button", { type: "button", class: "btn is-round", "aria-label": "Show the whole board", title: "Show the whole board (F)", onclick: () => fit(true) }, icon("fit", 18))));
}

// ---- Mouse, pen, finger and keys ----

function down(event) {
  if (event.button === 1 || event.button === 0) {
    if (flight) land({ ...view });
    const target = event.target, block = target.closest(".bk"), port = target.closest("[data-port]"), wire = target.closest("[data-wire]"), line = target.closest("[data-line]");
    if (target.closest("#tools, #caption, .flag-add")) return;
    if (store.menu) show({ menu: null });
    const start = { x: event.clientX, y: event.clientY, moved: false, id: event.pointerId };
    if (wiring?.keys && block) { finishWire(block.dataset.id); return; }
    if (port) gesture = { ...start, type: "wire", from: port.dataset.port };
    else if (block) {
      const id = block.dataset.id, many = event.shiftKey || event.metaKey;
      const selected = many ? (store.selected.includes(id) ? store.selected.filter((item) => item !== id) : [...store.selected, id]) : store.selected.includes(id) ? store.selected : [id];
      gesture = { ...start, type: "move", ids: selected.includes(id) ? selected : [], id, many, from: new Map(selected.map((item) => [item, { ...blockOf(item) }])) };
      show({ selected, wire: null, line: null });
    } else if (line) gesture = { ...start, type: "line", line: line.dataset.line, from: project().lines.find((item) => item.id === line.dataset.line).x };
    else if (wire) { const [from, to] = wire.dataset.wire.split(">"); show({ wire: { from, to }, selected: [], line: null }); return; }
    else gesture = { ...start, type: event.shiftKey ? "box" : "pan", vx: view.x, vy: view.y };
    board().setPointerCapture(event.pointerId);
    if (gesture.type !== "wire" && !block) event.preventDefault();
  }
}
function moved(event) {
  if (!gesture) return;
  const dx = event.clientX - gesture.x, dy = event.clientY - gesture.y;
  if (!gesture.moved && Math.hypot(dx, dy) < 4) return;
  gesture.moved = true;
  if (store.follow && gesture.type !== "pan") stop();
  board().dataset.doing = gesture.type;
  if (gesture.type === "pan") { mine(); view.x = gesture.vx + dx; view.y = gesture.vy + dy; place(); }
  else if (gesture.type === "move") {
    live = new Map(); gesture.near = null;
    for (const id of gesture.ids) {
      const from = gesture.from.get(id), next = { x: Math.round((from.x + dx / view.z) / 5) * 5, y: Math.round((from.y + dy / view.z) / 5) * 5 };
      // A check that comes near a line stands on it. It says so at once, because the line lights up.
      if (kindOf(from).shape === "gate") {
        const line = lines().map((item) => ({ item, far: Math.abs(lineX(item, next.y) - next.x) })).sort((a, b) => a.far - b.far)[0];
        if (line && line.far < REACH) { next.x = lineX(line.item, next.y); next.line = line.item.id; gesture.near = line.item.id; } else next.line = null;
      }
      live.set(id, next);
    }
    for (const [id, p] of live) { const element = find(`.bk[data-id="${CSS.escape(id)}"]`); element.style.transform = `translate(${p.x - widthOf(blockOf(id)) / 2}px, ${p.y}px) translateY(-50%)`; }
    ground(); wires();
  } else if (gesture.type === "line") {
    liveLine = { id: gesture.line, x: between(gesture.line, gesture.from + dx / view.z) };
    live = new Map(checksOn(gesture.line).map((block) => [block.id, { x: lineX(liveLine, block.y), y: block.y }]));
    blocks(); ground(); wires(); heads();
  } else if (gesture.type === "wire") {
    const a = box(blockOf(gesture.from)), p = toWorld(event.clientX, event.clientY), over = document.elementFromPoint(event.clientX, event.clientY)?.closest(".bk");
    gesture.over = over && over.dataset.id !== gesture.from ? over.dataset.id : null;
    for (const element of document.querySelectorAll(".bk.is-over")) element.classList.remove("is-over");
    if (gesture.over) over.classList.add("is-over");
    render(find("#above"), s("path", { class: "wire-new", d: wirePath(a, { x: p.x, y: p.y, w: 0, h: 0 }, []) }), s("circle", { class: "token", cx: p.x, cy: p.y, r: 8 }));
  } else if (gesture.type === "box") {
    const a = toWorld(gesture.x, gesture.y), b = toWorld(event.clientX, event.clientY);
    const area = { x: Math.min(a.x, b.x), y: Math.min(a.y, b.y), w: Math.abs(a.x - b.x), h: Math.abs(a.y - b.y) };
    render(find("#above"), s("rect", { class: "marquee", x: area.x, y: area.y, width: area.w, height: area.h }));
    gesture.inside = project().blocks.filter((c) => c.x > area.x && c.x < area.x + area.w && c.y > area.y && c.y < area.y + area.h).map((c) => c.id);
  }
}
function up(event) {
  const done = gesture;
  if (!done) return;
  gesture = null;
  delete board().dataset.doing;
  if (event.type === "pointercancel") { live = new Map(); liveLine = null; render(find("#above")); draw(); return; }
  if (done.type === "move") {
    if (done.moved && live.size) {
      const to = live; live = new Map();
      edit((next) => { for (const [id, p] of to) { const block = next.blocks.find((item) => item.id === id); block.x = Math.round(p.x); block.y = Math.round(p.y); if (p.line !== undefined) block.line = p.line; } });
      reveal(blockOf(done.id), 90);
    } else if (!done.many) openBlock(done.id);
  } else if (done.type === "line") {
    const to = liveLine; live = new Map(); liveLine = null;
    if (done.moved && to) moveLine(done.line, to.x); else pickLine(done.line);
  } else if (done.type === "wire") {
    for (const element of document.querySelectorAll(".bk.is-over")) element.classList.remove("is-over");
    render(find("#above"));
    if (!done.moved) show({ selected: [done.from], wire: null, line: null });
    else if (done.over) connect(done.from, done.over);
    // Dropped on empty paper: the person wants something new here, so Studio offers what can come next.
    else show({ menu: { x: event.clientX, y: event.clientY, at: toWorld(event.clientX, event.clientY), from: done.from } });
  } else if (done.type === "box") { render(find("#above")); show({ selected: done.inside ?? [], wire: null, line: null }); }
  else if (done.type === "pan" && !done.moved && !store.follow) show({ selected: [], wire: null, line: null, menu: null });
}
function finishWire(to) {
  const from = wiring?.from;
  wiring = null; board().toggleAttribute("data-wiring", false);
  if (from && to && from !== to) connect(from, to);
  show({ message: null });
}
export function keys(event) {
  if (store.step === "rules" || store.step === "overview" || find("#start").open) return;
  const focused = document.activeElement, block = focused?.closest?.(".bk");
  if (event.key === "Enter" && block && focused === block) { event.preventDefault(); if (wiring) finishWire(block.dataset.id); else openBlock(block.dataset.id); return; }
  if (event.key === "Escape") { if (wiring) finishWire(null); else if (store.menu) show({ menu: null }); else if (store.follow) stop(); else show({ selected: [], wire: null, line: null }); return; }
  if ((event.key === "Delete" || event.key === "Backspace") && (store.selected.length || store.wire || store.line)) { event.preventDefault(); removeSelected(); return; }
  if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "d" && store.selected.length) { event.preventDefault(); duplicate(); return; }
  if (event.metaKey || event.ctrlKey || event.altKey) return;
  const arrows = { ArrowLeft: [-1, 0], ArrowRight: [1, 0], ArrowUp: [0, -1], ArrowDown: [0, 1] }[event.key];
  if (arrows && store.follow) { event.preventDefault(); go(arrows[0] || arrows[1]); return; }
  if (arrows && store.selected.length) {
    event.preventDefault();
    const far = event.shiftKey ? 40 : 10;
    edit((next) => { for (const id of store.selected) { const item = next.blocks.find((b) => b.id === id); item.y += arrows[1] * far; if (item.line) standOn(item, next.lines.find((l) => l.id === item.line)); else item.x += arrows[0] * far; } }, `move-${store.selected.join()}`);
  } else if (event.key === "+" || event.key === "=") zoom(1.25);
  else if (event.key === "-") zoom(1 / 1.25);
  else if (event.key.toLowerCase() === "f") fit(true);
  else if (event.key === "/") { event.preventDefault(); const r = board().getBoundingClientRect(); show({ menu: { x: r.left + r.width / 2 - 150, y: r.top + 90, at: toWorld(r.left + r.width / 2, r.top + r.height / 2) } }); }
}

// ---- Drawing ----

const blocks = () => render(find("#blocks"), ...project().blocks.map(blockNode));
export function drawBoard() {
  const on = store.step !== "rules" && store.step !== "overview";
  board().hidden = !on;
  board().toggleAttribute("data-follow", Boolean(store.follow));
  if (!project() || !on || small.matches) return;
  blocks(); measure(); ground(); wires(); heads(); tools(); caption();
  // A new project is shown whole. After that, the view belongs to the person.
  if (fitted !== project().id && board().clientWidth) { fitted = project().id; fit(); }
  map(); travel();
  if (store.follow || gesture) return;
  const { look } = store;
  store.look = null;
  if (look && blockOf(look.id)) { if (look.near) near(blockOf(look.id)); else reveal(blockOf(look.id)); }
  else if (!store.selected.length && !store.wire && !store.line) goBack();
}
/** Drops a block that comes from the list on the left. Returns false when the place is not on the board. */
export function dropAt(kind, x, y) {
  const r = board().getBoundingClientRect();
  if (board().hidden || x < r.left || x > r.right || y < r.top || y > r.bottom) return false;
  const p = toWorld(x, y);
  const near = store.kinds.get(kind).shape === "gate" && lines().find((line) => Math.abs(lineX(line, p.y) - p.x) < REACH * 1.500);
  add(kind, near ? { x: lineX(near, p.y), y: p.y } : p, { line: near ? near.id : null });
  return true;
}
/** Lights the line that a check from the list would stand on. */
export function aim(kind, x, y) {
  const p = toWorld(x, y);
  const near = store.kinds.get(kind)?.shape === "gate" && lines().find((line) => Math.abs(lineX(line, p.y) - p.x) < REACH * 1.500);
  gesture = near ? { type: "aim", near: near.id } : null;
  ground(); gesture = null;
}
export function setUpBoard() {
  const host = board();
  host.addEventListener("pointerdown", down);
  host.addEventListener("pointermove", moved);
  host.addEventListener("pointerup", up);
  host.addEventListener("pointercancel", up);
  host.addEventListener("wheel", (event) => {
    if (event.target.closest("#caption")) return;
    event.preventDefault();
    if (event.ctrlKey || event.metaKey) zoom(Math.exp(-event.deltaY * 0.01), event.clientX, event.clientY);
    else { mine(); view.x -= event.deltaX; view.y -= event.deltaY; place(); }
  }, { passive: false });
  const offer = (event) => {
    if (event.target.closest("#tools, #caption, #heads")) return;
    event.preventDefault();
    const block = event.target.closest(".bk");
    if (block) { show({ selected: [block.dataset.id], wire: null, line: null }); return; }
    show({ menu: { x: event.clientX, y: event.clientY, at: toWorld(event.clientX, event.clientY) } });
  };
  host.addEventListener("contextmenu", offer);
  host.addEventListener("dblclick", (event) => { if (!event.target.closest(".bk")) offer(event); });
  find("#map").addEventListener("pointerdown", (event) => {
    event.stopPropagation();
    const r = find("#map").getBoundingClientRect(), scale = Math.max(mapBox.w / r.width, mapBox.h / r.height);
    const x = mapBox.x + mapBox.w / 2 + (event.clientX - r.left - r.width / 2) * scale, y = mapBox.y + mapBox.h / 2 + (event.clientY - r.top - r.height / 2) * scale;
    mine(); view.x = host.clientWidth / 2 - x * view.z; view.y = host.clientHeight / 2 - y * view.z; place();
  });
  // The board changes its size when the left side folds away or the window changes. A view that Studio chose is then chosen again.
  new ResizeObserver(() => {
    if (host.hidden || !project() || !host.clientWidth) return;
    const now = store.follow?.stops[store.follow.at];
    if (now && !now.whole) fly(viewOf(now), flight ? 520 : 0);
    else if (view.auto) { if (flight) fly(whole(), 420); else fit(); }
    else { heads(); map(); }
  }).observe(host);
}
