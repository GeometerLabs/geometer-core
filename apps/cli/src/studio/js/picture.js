/** The small drawing of a board, on the first screen and in the overview. */
import { s } from "./dom.js";
import { lineX } from "./geometry.js";

/** A project as a small drawing: its fields, lines and blocks, at their real places. */
export function picture({ map }) {
  if (!map) return null;
  const xs = map.blocks.map((block) => block.x), ys = map.blocks.map((block) => block.y);
  const left = Math.min(...xs) - 130, right = Math.max(...xs) + 130, top = Math.min(...ys) - 90, bottom = Math.max(...ys) + 90;
  const agents = map.blocks.filter((block) => block.shape === "agent").map((block) => block.x), middle = agents.reduce((sum, x) => sum + x, 0) / (agents.length || 1);
  const before = map.lines.filter((x) => x < middle).at(-1), after = map.lines.find((x) => x > middle);
  const edge = (x, y) => `${lineX({ x }, y)} ${y}`;
  return s("svg", { class: "mini", viewBox: `${left} ${top} ${right - left} ${bottom - top}`, "aria-hidden": "true" },
    before && after && s("polygon", { class: "field is-ai", points: [edge(before, top - 900), edge(after, top - 900), edge(after, bottom + 900), edge(before, bottom + 900)].join(" ") }),
    ...map.lines.map((x) => s("line", { class: "line", x1: lineX({ x }, top - 900), y1: top - 900, x2: lineX({ x }, bottom + 900), y2: bottom + 900 })),
    ...map.blocks.map((block) => s("rect", { class: `map-${block.shape}`, x: block.x - 78, y: block.y - 30, width: 156, height: 60, rx: block.shape === "agent" || block.shape === "person" ? 30 : 0 })));
}
