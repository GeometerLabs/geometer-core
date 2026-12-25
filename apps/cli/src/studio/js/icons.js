/**
 * The marks and the small drawings. The three marks are the same as on the website (docs/design.md of public-web): a full disc before the line,
 * a half disc on it, a barred ring after it. The shape alone tells them apart, so colour is never the only sign.
 */
import { s } from "./dom.js";

const drawings = {
  ahead: () => [s("circle", { class: "mk-fill", cx: 14, cy: 14, r: 13 }), s("path", { class: "mk-cut", d: "m8 14.6 4.1 4.1 7.9-8.8" })],
  waits: () => [s("circle", { class: "mk-ring", cx: 14, cy: 14, r: 11.7 }), s("path", { class: "mk-fill", d: "M14 1a13 13 0 0 0 0 26Z" })],
  stopped: () => [s("circle", { class: "mk-ring", cx: 14, cy: 14, r: 11.7 }), s("path", { class: "mk-ring", d: "m5.7 22.3 16.6-16.6" })],
  through: () => [s("circle", { class: "mk-fill", cx: 14, cy: 14, r: 13 }), s("path", { class: "mk-cut", d: "m9 9 10 10M19 9 9 19" })],
  no_way: () => [s("circle", { class: "mk-ring mk-dash", cx: 14, cy: 14, r: 11.7 })],
  todo: () => [s("circle", { class: "mk-ring", cx: 14, cy: 14, r: 11.7 })],
};
export const mark = (name, size = 20) => s("svg", { class: `mk mk-${name}`, width: size, height: size, viewBox: "0 0 28 28", "aria-hidden": "true" }, ...drawings[name]());

/** What each place is called, everywhere in Studio. */
export const PLACES = [
  { id: "ahead", name: "Goes ahead", hint: "AI does this on its own" },
  { id: "waits", name: "Needs approval", hint: "A person approves or declines it first" },
  { id: "stopped", name: "Blocked", hint: "Never allowed" },
];

const paths = {
  code: "m8 7-5 5 5 5M16 7l5 5-5 5",
  cloud: "M7 18a4 4 0 0 1-.5-7.97A5.5 5.5 0 0 1 17 9.2 4.4 4.4 0 0 1 17 18Z",
  list: "M4 6h16M4 12h16M4 18h10",
  chat: "M4 5h16v11H10l-5 4v-4H4Z",
  page: "M6 3h8l4 4v14H6ZM14 3v4h4",
  box: "M4 8l8-4 8 4v9l-8 4-8-4ZM4 8l8 4 8-4M12 12v9",
  chart: "M4 19V5M4 19h16M8 15l4-5 3 3 5-7",
  dot: "M12 8a4 4 0 1 0 0 8 4 4 0 0 0 0-8Z",
  store: "M4 6c0-1.7 3.6-3 8-3s8 1.3 8 3-3.6 3-8 3-8-1.3-8-3ZM4 6v12c0 1.7 3.6 3 8 3s8-1.3 8-3V6M4 12c0 1.7 3.6 3 8 3s8-1.3 8-3",
  agent: "M12 4v3M6 7h12v11H6ZM10 12v1M14 12v1M3 11v3M21 11v3",
  person: "M12 12a4 4 0 1 0 0-8 4 4 0 0 0 0 8ZM4 21c.6-4 3.8-6 8-6s7.400 2 8 6",
  clock: "M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18ZM12 7v5l3 2",
  bolt: "M13 3 5 14h6l-1 7 8-11h-6Z",
  memory: "M12 5v7l4 3M4.500 9A8 8 0 1 1 4 13M4 5v4h4",
  seal: "M12 3l7 3v6c0 4.500-3 7.500-7 9-4-1.500-7-4.500-7-9V6ZM9 12l2 2 4-4",
  lock: "M6 11h12v9H6ZM8.500 11V8a3.500 3.500 0 0 1 7 0v3",
  gate: "M14 3 10 21M3 8h7M14 16h7",
  undo: "M8 5 4 9l4 4M4 9h10a6 6 0 0 1 0 12h-3",
  redo: "m16 5 4 4-4 4M20 9H10a6 6 0 0 0 0 12h3",
  plus: "M12 5v14M5 12h14", minus: "M5 12h14", close: "M6 6l12 12M18 6 6 18",
  fit: "M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5",
  play: "M8 5v14l11-7Z", pause: "M8 5v14M16 5v14",
  sun: "M12 8a4 4 0 1 0 0 8 4 4 0 0 0 0-8ZM12 2v2M12 20v2M2 12h2M20 12h2M5 5l1.500 1.500M17.500 17.500 19 19M19 5l-1.500 1.500M6.500 17.500 5 19",
  fold: "M13 6l-6 6 6 6M19 6l-6 6 6 6", unfold: "M5 6l6 6-6 6M11 6l6 6-6 6",
  up: "m6 15 6-6 6 6", down: "m6 9 6 6 6-6", copy: "M9 9h11v11H9ZM5 15H4V4h11v1", trash: "M5 7h14M10 7V4h4v3M7 7l1 13h8l1-13",
};
export const icon = (name, size = 20) => s("svg", { class: "ic", width: size, height: size, viewBox: "0 0 24 24", "aria-hidden": "true" }, s("path", { d: paths[name] ?? paths.dot }));
