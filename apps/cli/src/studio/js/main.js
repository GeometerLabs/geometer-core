/** Starts Studio: loads the project, draws the top bar, and draws every part again when something changes. */
import { drawBoard, keys, setUpBoard } from "./board.js";
import { find, h, render, s } from "./dom.js";
import { drawDock } from "./dock.js";
import { icon, mark } from "./icons.js";
import { drawInspector } from "./inspect.js";
import { overviewPage } from "./overview.js";
import { drawPhone } from "./phone.js";
import { rulesPage } from "./rules.js";
import { drawStart } from "./start.js";
import { drawGuide, drawMenu, goTo, STEPS } from "./steps.js";
import { begin, history, listen, redo, save, show, small, store, undo } from "./store.js";

const root = document.documentElement;
const themes = { get now() { return root.dataset.theme ?? (matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light"); } };
try { if (localStorage.getItem("studio-theme")) root.dataset.theme = localStorage.getItem("studio-theme"); } catch { /* A browser may forbid storage. The theme then follows the system. */ }
function turnTheme() { root.dataset.theme = themes.now === "dark" ? "light" : "dark"; try { localStorage.setItem("studio-theme", root.dataset.theme); } catch { /* see above */ } show({}); }

const logo = () => s("svg", { class: "logo", viewBox: "0 0 64 64", width: 30, height: 30, "aria-hidden": "true" }, s("circle", { cx: 32, cy: 32, r: 27 }), s("path", { d: "m11 50 42-36M5 26l53 14M37 5l-10 54" }), s("circle", { class: "logo-point", cx: 39, cy: 26, r: 5 }));

function drawBar() {
  const { project, check } = store;
  if (!project) return;
  const done = Object.fromEntries((check?.steps ?? []).map((step) => [step.id, step.done]));
  render(find("#bar"),
    h("button", { type: "button", class: "home", title: "Open or start a project", onclick: () => show({ start: true }) }, logo(), h("span", null, h("b", null, project.name), h("small", null, store.saved ? "Saved" : store.server.opened === "none" ? "Example, not saved" : "Changes not saved"))),
    h("nav", { class: "steps", "aria-label": "Steps" }, h("ol", null, STEPS.map((step, index) => h("li", { "data-key": step.id, class: `${done[step.id] ? "is-done" : ""}` }, h("button", { type: "button", "aria-current": store.step === step.id ? "step" : null, onclick: () => goTo(step.id) }, h("i", null, done[step.id] ? mark("ahead", 22) : String(index + 1)), h("span", null, step.name)))))),
    h("div", { class: "bar-acts" },
      h("button", { type: "button", class: "btn is-round", "aria-label": "Undo", title: "Undo", disabled: !history.undo, onclick: undo }, icon("undo", 18)),
      h("button", { type: "button", class: "btn is-round", "aria-label": "Redo", title: "Redo", disabled: !history.redo, onclick: redo }, icon("redo", 18)),
      h("button", { type: "button", class: "btn is-round", "aria-label": themes.now === "dark" ? "Light colours" : "Dark colours", title: themes.now === "dark" ? "Light colours" : "Dark colours", onclick: turnTheme }, icon("sun", 18)),
      h("button", { type: "button", class: "btn is-save", disabled: store.busy === "save", onclick: save }, "Save")));
}

let page = null, noteTimer;
function drawPage() {
  const host = find("#page"), make = { rules: rulesPage, overview: overviewPage }[store.step];
  find("#app").hidden = small.matches;
  host.hidden = !make;
  if (make && store.project) render(host, make());
  if (page !== store.step) { page = store.step; host.scrollTop = 0; find("#guide").scrollTop = 0; }
}
let noted = null;
function drawNote() {
  const message = store.start ? null : store.message;
  render(find("#note"), message && h("div", { class: `toast is-${message.tone}` }, mark({ ok: "ahead", wait: "waits", no: "stopped" }[message.tone], 22), h("p", null, message.text), h("button", { type: "button", class: "btn is-round is-small", "aria-label": "Close this message", title: "Close", onclick: () => show({ message: null }) }, icon("close", 14))));
  if (noted === message) return;
  noted = message; clearTimeout(noteTimer);
  if (message && message.tone !== "no") noteTimer = setTimeout(() => { if (store.message === message) show({ message: null }); }, 5000 + message.text.length * 30);
}

const typing = (element) => element?.closest?.("input, textarea, select, dialog");
addEventListener("keydown", (event) => {
  const command = event.metaKey || event.ctrlKey, key = event.key.toLowerCase();
  if (command && key === "s") { event.preventDefault(); document.activeElement?.blur?.(); save(); return; }
  if (store.menu && event.key === "Escape") { show({ menu: null }); return; }
  if (typing(event.target)) return;
  if (command && key === "z") { event.preventDefault(); if (event.shiftKey) redo(); else undo(); return; }
  keys(event);
});
// The first screen has no way back to nothing: a new folder always starts with an example or a new project.
find("#start").addEventListener("cancel", (event) => { if (store.server?.opened === "none" || store.server?.opened === "broken") event.preventDefault(); else show({ start: false }); });
addEventListener("pointerdown", (event) => { if (store.menu && !event.target.closest("#menu, #board")) show({ menu: null }); });
addEventListener("beforeunload", (event) => { if (!store.saved && history.undo) event.preventDefault(); });
matchMedia("(prefers-color-scheme: dark)").addEventListener("change", () => show({}));
small.addEventListener("change", () => show({}));

// The board is drawn after the parts around it, because they decide how much room it has.
listen(drawBar); listen(drawGuide); listen(drawPage); listen(drawInspector); listen(drawDock); listen(drawBoard); listen(drawPhone); listen(drawMenu); listen(drawStart); listen(drawNote);
setUpBoard();
begin().catch((error) => { render(find("#note"), h("div", { class: "toast is-no" }, mark("stopped", 22), h("p", null, error.message))); });
