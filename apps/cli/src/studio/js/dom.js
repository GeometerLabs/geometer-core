/**
 * Small helpers to make elements and to update them in place.
 *
 * Studio has no framework, so that the page stays one set of files inside the program. `h` makes an element from plain values: text always
 * goes in as text, never as HTML, because names and rules come from project files that somebody else may have written. `render` compares the
 * new elements with the ones on the page and changes only what differs, so a field keeps its focus and its cursor while the rest updates.
 */
const SVG = "http://www.w3.org/2000/svg";
const PROPERTIES = new Set(["value", "checked", "disabled", "selected", "open", "readOnly", "indeterminate"]);
const HANDLERS = ["onclick", "ondblclick", "onchange", "oninput", "onkeydown", "onpointerdown", "onpointerenter", "onpointerleave", "onfocus", "onblur", "onsubmit", "ontoggle"];

function make(element, props, kids) {
  for (const [name, value] of Object.entries(props ?? {})) {
    if (value === undefined || value === null || value === false && !PROPERTIES.has(name)) continue;
    if (name.startsWith("on")) element[name] = value;
    else if (name === "style") for (const [key, item] of Object.entries(value)) element.style.setProperty(key, item);
    else if (PROPERTIES.has(name)) element[name] = value;
    else element.setAttribute(name, value === true ? "" : value);
  }
  for (const kid of kids.flat(4)) if (kid !== undefined && kid !== null && kid !== false) element.append(kid);
  return element;
}

export const h = (tag, props, ...kids) => make(document.createElement(tag), props, kids);
export const s = (tag, props, ...kids) => make(document.createElementNS(SVG, tag), props, kids);

const keyOf = (node) => (node.nodeType === 1 ? node.getAttribute("data-key") : null);
const fits = (a, b) => a.nodeType === b.nodeType && a.nodeName === b.nodeName && keyOf(a) === keyOf(b);

function patch(from, to) {
  if (from.nodeType === 3) {
    if (from.data !== to.data) from.data = to.data;
    return;
  }
  for (const { name } of [...from.attributes]) if (name !== "style" && !to.hasAttribute(name)) from.removeAttribute(name);
  for (const { name, value } of [...to.attributes]) if (name !== "style" && from.getAttribute(name) !== value) from.setAttribute(name, value);
  if (from.style && from.style.cssText !== to.style.cssText) from.style.cssText = to.style.cssText;
  for (const name of HANDLERS) from[name] = to[name];
  children(from, to);
  // A field that the person is in keeps what they typed. A tick has no half-typed state, so it always follows the project.
  if ("checked" in from) from.checked = to.checked;
  if ("disabled" in from) from.disabled = to.disabled;
  if ("value" in from && from.nodeName !== "LI" && from.nodeName !== "BUTTON" && from !== document.activeElement && from.value !== to.value) from.value = to.value;
}

function children(from, to) {
  const keyed = new Map();
  for (const node of from.childNodes) if (keyOf(node)) keyed.set(keyOf(node), node);
  let place = from.firstChild;
  for (const next of [...to.childNodes]) {
    let match = keyOf(next) ? keyed.get(keyOf(next)) : place;
    while (match && !keyOf(next) && keyOf(match)) match = match.nextSibling;
    if (match && fits(match, next)) {
      if (match === place) place = place.nextSibling;
      else {
        // An element that moves loses the focus, so it gets the focus back.
        const held = match.contains(document.activeElement) ? document.activeElement : null;
        from.insertBefore(match, place);
        held?.focus({ preventScroll: true });
      }
      patch(match, next);
    } else from.insertBefore(next, place);
  }
  while (place) {
    const after = place.nextSibling;
    place.remove();
    place = after;
  }
}

/** Shows `nodes` in `host`, and keeps every element that is already right. */
export function render(host, ...nodes) {
  children(host, make(document.createElement("div"), null, nodes));
}

export const find = (selector) => document.querySelector(selector);
export const clamp = (value, low, high) => Math.min(high, Math.max(low, value));
/** "3 checks", "1 check". */
export const count = (number, one, many = `${one}s`) => `${number} ${number === 1 ? one : many}`;
/** A new id made from a name, not used yet in `taken`. */
export function idFrom(name, taken) {
  const base = name.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 40) || "block";
  let id = base;
  for (let n = 2; taken.has(id); n += 1) id = `${base}-${n}`;
  return id;
}
