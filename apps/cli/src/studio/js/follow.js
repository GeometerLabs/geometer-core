/**
 * Shows something travel over the board, one stop at a time: the story of one case, or a test. It holds only the stops and the sentences. board.js
 * moves the point and lights the blocks, so a person can go back, forward, or let it play.
 */
import { blockOf, checksOn, kindOf, linesBetween, show, store } from "./store.js";

/** The stops along a path of blocks. When a step crosses a line, the line is a stop of its own, with all checks that stand on it. */
function stopsAlong(path, words) {
  const stops = [];
  path.forEach((id, index) => {
    const block = blockOf(id);
    if (!block) return;
    const before = blockOf(path[index - 1] ?? "");
    if (before) for (const line of linesBetween(before, block)) {
      const checks = checksOn(line.id).map((check) => check.id);
      if (checks.length) stops.push({ wire: [before.id, id], line: line.id, checks, title: `The line “${line.name}”`, say: `Everything that crosses this line meets ${checks.length === 1 ? "one check" : `${checks.length} checks`}: ${checks.map((check) => blockOf(check).title.toLowerCase()).join(", ")}.` });
    }
    stops.push({ block: id, wire: before ? [before.id, id] : null, title: block.title, say: words(block) });
  });
  return stops;
}

/** The story of the project. Without one, Studio follows the longest way from something that comes in to a result. */
export function followStory() {
  const { project } = store;
  let path = (project.story ?? []).filter((id) => blockOf(id));
  const linked = path.every((id, index) => !index || project.wires.some((wire) => wire.from === path[index - 1] && wire.to === id));
  if (path.length < 2 || !linked) path = longest(project);
  if (path.length < 2) { show({ message: { tone: "wait", text: "Connect at least two blocks first. Then Studio can follow a case from one to the next." } }); return; }
  const stops = stopsAlong(path, (block) => block.note || kindOf(block).plain);
  show({ follow: { kind: "story", title: "Follow one case", stops, at: 0, playing: false }, selected: [], wire: null, line: null, menu: null, dock: null, step: store.step === "rules" || store.step === "overview" ? "ai" : store.step });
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
  const path = test.path.length ? test.path : [];
  stopsAlong(path, () => "It passes here, because nothing in this step looks for it.").forEach((stop) => stops.push(stop.line ? { ...stop, say: "The checks on this line look for other things." } : stop));
  if (stops.length) stops[0] = { ...stops[0], say: test.story };
  const last = blockOf(test.path.at(-1) ?? ""), at = blockOf(test.at ?? "");
  if (test.status === "through") stops[stops.length - 1] = { ...stops.at(-1), say: test.say, end: "through", add: test.add };
  else if (at) {
    const toward = store.project.wires.find((wire) => wire.from === last?.id && blockOf(wire.to) && linesBetween(last, blockOf(wire.to)).some((line) => line.id === at.line));
    if (at.id === last?.id) stops[stops.length - 1] = { ...stops.at(-1), say: test.say, end: test.status };
    else stops.push({ wire: toward ? [toward.from, toward.to] : null, line: at.line, checks: [at.id], title: at.title, say: test.say, end: test.status });
  } else stops.push({ title: test.title, say: test.say, end: test.status });
  show({ follow: { kind: "test", id, title: test.title, stops, at: 0, playing: true, back: store.dock ?? store.follow?.back ?? null }, dock: null, selected: [], wire: null, line: null, menu: null, step: store.step === "rules" || store.step === "overview" ? "ai" : store.step });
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
