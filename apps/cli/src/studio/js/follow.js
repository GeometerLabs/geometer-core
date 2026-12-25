/**
 * Shows something travel through the system, one stop at a time: the story of one case, or a test. This file holds the stops, the sentences and the
 * card that a person reads. board.js moves the point, the view and the light. phone.js does the same on a small screen.
 */
import { count, h } from "./dom.js";
import { icon, mark } from "./icons.js";
import { blockOf, checksOn, kindOf, linesBetween, openLibrary, repairOf, show, small, store } from "./store.js";

/** One sentence that says how the design tests went. A test stands for one risk, so the sentence counts risks. */
export function testsSay(tests) {
  if (!tests.length) return "No design test fits yet. Add a source, an AI and a result.";
  const open = tests.filter((test) => test.status === "through").length, closed = tests.length - open;
  if (!open) return tests.length === 1 ? "The one risk that applies here is stopped." : `All ${tests.length} risks are stopped.`;
  return `${closed ? `${count(closed, "risk")} stopped, ` : ""}${closed ? open : count(open, "risk")} ${open === 1 ? "needs" : "need"} attention.`;
}

/** The stops along a path of blocks. When a step crosses a line, the line is a stop of its own, with all checks that stand on it. */
function stopsAlong(path, words) {
  const stops = [];
  path.forEach((id, index) => {
    const block = blockOf(id);
    if (!block) return;
    const before = blockOf(path[index - 1] ?? "");
    if (before) for (const line of linesBetween(before, block)) {
      const checks = checksOn(line.id).map((check) => check.id);
      if (checks.length) stops.push({ wire: [before.id, id], line: line.id, checks, title: `The line “${line.name}”`, say: `Everything that crosses this line must pass ${checks.length === 1 ? "one check" : `${checks.length} checks`}: ${checks.map((check) => blockOf(check).title.toLowerCase()).join(", ")}.` });
    }
    stops.push({ block: id, wire: before ? [before.id, id] : null, title: block.title, say: words(block) });
  });
  return stops;
}

/** What a walkthrough puts away: the details, the parts below and the page of another step. */
const away = () => ({ dock: null, selected: [], wire: null, line: null, menu: null, step: store.step === "rules" || store.step === "overview" ? "ai" : store.step });

/**
 * The story of the project. Without one, Studio follows the longest way from something that comes in to a result. An example opens with it (`tour`):
 * the first card then says what the system does, because a person has to understand a system before changing it.
 */
export function followStory({ tour = false } = {}) {
  const { project } = store;
  let path = (project.story ?? []).filter((id) => blockOf(id));
  const linked = path.every((id, index) => !index || project.wires.some((wire) => wire.from === path[index - 1] && wire.to === id));
  if (path.length < 2 || !linked) path = longest(project);
  if (path.length < 2) { show({ message: { tone: "wait", text: "Connect at least two blocks first. Then Studio can follow a case from one to the next." } }); return; }
  const stops = stopsAlong(path, (block) => block.note || kindOf(block).plain);
  if (tour) stops.unshift({ whole: true, title: project.name, say: `${project.purpose} Follow one case through this system, step by step.` });
  stops.push({ whole: true, done: true, title: "That was one case, from start to finish", say: `${testsSay(store.check?.tests ?? [])} Next, see what happens when something goes wrong.` });
  show({ ...away(), follow: { kind: "story", title: "Follow one case", stops, at: 0, playing: false } });
}
function longest(project) {
  let best = [];
  const next = (id, path) => {
    if (path.length > best.length) best = path;
    if (path.length < 14) for (const wire of project.wires) if (wire.from === id && !path.includes(wire.to)) next(wire.to, [...path, wire.to]);
  };
  for (const block of project.blocks) if (kindOf(block).shape === "source") next(block.id, [block.id]);
  return best;
}

export function followTest(id) {
  const test = store.check?.tests.find((item) => item.id === id);
  if (!test) return;
  const stops = [];
  stopsAlong(test.path, () => "It passes here, because nothing in this step looks for it.").forEach((stop) => stops.push(stop.line ? { ...stop, say: "The checks on this line look for other things." } : stop));
  if (stops.length) stops[0] = { ...stops[0], title: test.title, say: test.story };
  const last = blockOf(test.path.at(-1) ?? ""), at = blockOf(test.at ?? "");
  if (test.status === "through") stops[stops.length - 1] = { ...stops.at(-1), say: test.say, end: "through", add: test.add };
  else if (at) {
    const toward = store.project.wires.find((wire) => wire.from === last?.id && blockOf(wire.to) && linesBetween(last, blockOf(wire.to)).some((line) => line.id === at.line));
    if (at.id === last?.id) stops[stops.length - 1] = { ...stops.at(-1), say: test.say, end: test.status };
    else stops.push({ wire: toward ? [toward.from, toward.to] : null, line: at.line, checks: [at.id], title: at.title, say: test.say, end: test.status });
  } else stops.push({ whole: true, title: test.title, say: test.say, end: test.status });
  show({ ...away(), follow: { kind: "test", id, title: test.title, stops, at: 0, playing: !small.matches, back: store.dock ?? store.follow?.back ?? null } });
}

export function go(change) {
  const { follow } = store;
  if (!follow) return;
  show({ follow: { ...follow, at: Math.max(0, Math.min(follow.stops.length - 1, follow.at + change)), playing: false } });
}
/** Closing a test opens the list again that it was chosen from. */
export const stop = () => show({ dock: store.follow?.back ?? store.dock, follow: null });
export function nextTest() {
  const list = store.check?.tests ?? [], at = list.findIndex((test) => test.id === store.follow?.id);
  if (list.length) followTest(list[(at + 1) % list.length].id);
}
export const togglePlay = () => show({ follow: { ...store.follow, playing: !store.follow.playing, at: store.follow.at === store.follow.stops.length - 1 ? 0 : store.follow.at } });

/** The words of the present stop, the way to it as points on a line, and what a person can do now. */
export function card() {
  const { follow } = store, now = follow.stops[follow.at], first = follow.at === 0, last = follow.at === follow.stops.length - 1, test = follow.kind === "test";
  // The main button stays the same element from stop to stop, so a person can go on with Enter.
  const act = (name, run, main = false) => h("button", { type: "button", class: main ? "btn is-main" : "btn", "data-key": main ? "main" : name, onclick: run }, name);
  const round = (name, sign, run) => h("button", { type: "button", class: "btn is-round", "data-key": sign === "close" ? "close" : "play", "aria-label": name, title: name, onclick: run }, icon(sign, 18));
  const repair = now.add && repairOf(follow.id, now.add), tests = store.check?.tests ?? [];
  return h("div", { class: `cap${now.end ? ` is-${now.end}` : now.done ? " is-done" : ""}` },
    h("ol", { class: "cap-track", "aria-hidden": "true" }, follow.stops.map((_, index) => h("li", { class: index < follow.at ? "is-past" : index === follow.at ? "is-now" : "" }))),
    h("div", { class: "cap-words" }, h("p", { class: "cap-title" }, now.end && mark(now.end, 24), now.title), h("p", null, now.say)),
    h("div", { class: "cap-acts" }, now.done ? [
      tests.length > 0 && act("See what could go wrong", () => followTest(tests[0].id), true),
      act("Review rules and limits", () => show({ follow: null, step: "overview" })),
      !small.matches && act("Edit this system", () => { show({ follow: null }); openLibrary(true); }),
    ] : [
      h("span", { class: "cap-count" }, `${follow.at + 1} of ${follow.stops.length}`),
      !first && act("Back", () => go(-1)),
      repair && act(repair.name, repair.run, true),
      !last && act(first && now.whole ? "Start" : "Next", () => go(1), true),
      test && last && act("Next test", nextTest, !repair),
      !small.matches && !now.whole && round(follow.playing ? "Pause" : last ? "Play again" : "Play", follow.playing ? "pause" : "play", togglePlay),
    ], round("Close", "close", stop)));
}
