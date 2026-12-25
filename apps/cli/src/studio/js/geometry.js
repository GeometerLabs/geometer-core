/**
 * Where things are on the board. A line leans 9 degrees, like the logo's steep line: LEAN is the tangent of that angle, and a line's `x` is where
 * it stands at the height REF. The server uses the same two numbers (review.rs), so both agree on which side of a line a block is.
 */
export const LEAN = 0.1584;
export const REF = 400;
export const WIDTH = 150;
export const GATE_WIDTH = 160;
/** How near a check must come to a line to stand on it. */
export const REACH = 70;

export const lineX = (line, y) => line.x + LEAN * (REF - y);
/** The place in the row of fields (0 is the first one) for a point. */
export const fieldAt = (lines, x, y) => lines.filter((line) => lineX(line, y) < x).length;

/**
 * The curve of a wire. Between columns it leaves at the side and arrives at the side. Inside a column it goes straight up or down, or around when
 * another block is in the way.
 */
export function wirePath(a, b, blocks) {
  const dx = b.x - a.x, dy = b.y - a.y;
  if (Math.abs(dx) > WIDTH * 0.9) {
    const side = Math.sign(dx);
    const x1 = a.x + side * a.w / 2, x2 = b.x - side * (b.w / 2 + 7);
    const bend = Math.max(26, Math.abs(x2 - x1) * 0.5) * side;
    return `M${x1} ${a.y}C${x1 + bend} ${a.y} ${x2 - bend} ${b.y} ${x2} ${b.y}`;
  }
  const down = Math.sign(dy) || 1;
  const between = blocks.some((c) => c !== a && c !== b && Math.abs(c.x - (a.x + dx * (c.y - a.y) / (dy || 1))) < WIDTH * 0.8 && (c.y - a.y) * (c.y - b.y) < 0);
  if (!between) return `M${a.x} ${a.y + down * a.h / 2}L${b.x} ${b.y - down * (b.h / 2 + 7)}`;
  const x1 = a.x - a.w / 2, x2 = b.x - b.w / 2 - 7, out = Math.min(x1, x2) - 34;
  return `M${x1} ${a.y}C${out} ${a.y} ${out} ${b.y} ${x2} ${b.y}`;
}

/** Where a drawn wire meets a line, or null. It halves the wire until the point is on the line. */
export function meets(path, line) {
  const total = path.getTotalLength();
  const side = (at) => { const p = path.getPointAtLength(at); return p.x - lineX(line, p.y); };
  let low = 0, high = total;
  const start = Math.sign(side(low));
  if (!start || start === Math.sign(side(high))) return null;
  for (let i = 0; i < 14; i += 1) {
    const middle = (low + high) / 2;
    if (Math.sign(side(middle)) === start) low = middle; else high = middle;
  }
  const point = path.getPointAtLength(high);
  return { x: point.x, y: point.y, at: high };
}
