/** The first screen: follow one case through a finished example, or answer a few questions and get a first board. */
import { count, find, h, render } from "./dom.js";
import { icon, mark } from "./icons.js";
import { followStory } from "./follow.js";
import { picture } from "./picture.js";
import { goTo } from "./steps.js";
import { open, show, small, store } from "./store.js";

const READS = ["source.messages", "source.documents", "source.code", "source.cloud", "source.logs", "source.orders", "source.prices"];
const RESULTS = ["out.report", "out.reply", "out.live", "out.shop", "out.market"];
const DOES = { "out.report": "Write a report", "out.reply": "Answer customers", "out.live": "Change a live system", "out.shop": "Change prices or pay refunds", "out.market": "Send orders to a broker" };
const form = { name: "", purpose: "", owner: "", reads: [], results: [] };

const pills = (kinds, chosen, name) => h("div", { class: "choice" }, kinds.map((kind) => h("label", null, h("input", { type: "checkbox", checked: chosen.includes(kind), onchange: (event) => { if (event.target.checked) chosen.push(kind); else chosen.splice(chosen.indexOf(kind), 1); } }), h("span", null, name(kind)))));

export function drawStart() {
  const dialog = find("#start");
  if (!store.start) { if (dialog.open) dialog.close(); return; }
  const starters = store.catalog.starters, can = store.server.opened !== "broken" && store.server.opened !== "none";
  render(dialog, h("div", { class: "start" },
    h("div", { class: "start-head" }, h("h1", { tabindex: "-1", autofocus: true }, "Design a system that uses AI, and keep control of it"), h("p", null, "You draw what the AI reads, where it works and what it may do. Studio shows every rule and limit, and tests the design while you build."),
      // The dialog covers the messages of the page, so it shows them itself.
      store.message && h("p", { class: `start-say is-${store.message.tone}`, role: "alert" }, mark({ ok: "ahead", wait: "waits", no: "stopped" }[store.message.tone], 22), h("span", null, store.message.text, store.server.opened === "broken" && store.message.tone === "no" ? " When you save another project here, Studio keeps the old file as a copy." : "")),
      can && h("button", { type: "button", class: "btn", onclick: () => show({ start: false }) }, `Back to “${store.project.name}”`)),
    h("section", { class: "start-examples" }, h("h2", null, "Start with a guided example"), h("p", { class: "lead" }, "Follow one case through a finished system. It takes about two minutes, and then you can change everything."),
      h("ul", null, starters.map((starter, index) => h("li", { "data-key": starter.id }, h("button", { type: "button", class: index ? "starter" : "starter is-large", disabled: Boolean(store.busy), onclick: async () => { if (await open({ starter: starter.id }) && !small.matches) { followStory({ tour: true }); setTimeout(() => find("#caption .is-main")?.focus({ preventScroll: true }), 0); } } }, picture(starter), h("span", null, h("b", null, starter.name), h("small", null, starter.about), index ? h("em", null, count(starter.blocks, "block")) : h("span", { class: "btn is-main" }, icon("play", 16), "Follow one case"))))))),
    h("section", { class: "start-new" }, h("h2", null, "Or start your own"),
      h("label", { class: "stack" }, "Name", h("input", { class: "field", id: "new-name", value: form.name, maxlength: 80, placeholder: "For example, alerts at night", oninput: (event) => { form.name = event.target.value; } })),
      h("label", { class: "stack" }, "What does it do?", h("textarea", { class: "field", rows: 2, value: form.purpose, maxlength: 400, oninput: (event) => { form.purpose = event.target.value; } })),
      h("label", { class: "stack" }, "Who approves exceptions?", h("input", { class: "field", value: form.owner, maxlength: 120, placeholder: "For example, head of support", oninput: (event) => { form.owner = event.target.value; } })),
      h("fieldset", null, h("legend", null, "What does the AI read?"), pills(READS, form.reads, (kind) => store.kinds.get(kind).title)),
      h("fieldset", null, h("legend", null, "What may it do with this?"), pills(RESULTS, form.results, (kind) => DOES[kind])),
      h("button", { type: "button", class: "btn is-main is-large", disabled: Boolean(store.busy), onclick: async () => {
        if (!form.name.trim()) { find("#new-name").focus(); show({ message: { tone: "wait", text: "Give your project a name first." } }); return; }
        if (await open({ new: { ...form, name: form.name.trim() } })) goTo("rules");
      } }, icon("gate", 18), "Draw my first board"))));
  if (!dialog.open) dialog.showModal();
}
