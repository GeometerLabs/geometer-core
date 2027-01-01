/**
 * The lower part: design tests, problems, a question to the rules, and the models. Closed, it is one row that still says how the design is doing.
 * Open, it lies over the lower part of the board, so that the drawing keeps its size. phone.js shows the same panels as pages.
 */
import { api } from "./api.js";
import { clamp, count, find, h, render } from "./dom.js";
import { icon, mark, PLACES } from "./icons.js";
import { followTest, testsSay } from "./follow.js";
import { problemRow } from "./inspect.js";
import { edit, show, small, store } from "./store.js";

const PLACE = { ALLOW: "ahead", HOLD_FOR_HUMAN: "waits", BLOCKED: "stopped" };
const nameOf = (place) => PLACES.find((item) => item.id === place).name;
const fail = (error) => show({ busy: "", message: { tone: "no", text: error.message } });

/** The command that tests the real software. It is written once, because the overview shows it too. */
const COMMAND = "geo check";
/**
 * Two questions that sound alike. Is the design right? Studio answers that. Does the software keep to the design? Only a test of the software
 * answers that. They stand side by side, so that nobody takes a good design for tested software.
 */
export function twoTests() {
  const list = store.check?.tests ?? [], open = list.some((test) => test.status === "through");
  const copy = async () => { try { await navigator.clipboard.writeText(COMMAND); show({ message: { tone: "ok", text: "The command is copied." } }); } catch { show({ message: { tone: "wait", text: `Studio could not copy it. The command is ${COMMAND}.` } }); } };
  return h("div", { class: "two-tests" },
    h("div", null, mark(!list.length ? "todo" : open ? "through" : "ahead", 28), h("div", null, h("h3", { class: "h-m" }, "The design, tested here"), h("p", null, h("b", null, testsSay(list)), " Studio checks after every change that each risk meets the right control."))),
    h("div", null, mark("todo", 28), h("div", null, h("h3", { class: "h-m" }, "The software, not tested yet"), h("p", null, "Studio does not run your code. Your technical team runs this command in the folder of the real agent. It uses simulated tools, and shows what the agent does when a reply is lost or a step fails."),
      h("p", { class: "command" }, h("code", null, COMMAND), h("button", { type: "button", class: "btn is-round is-small", "aria-label": "Copy the command", title: "Copy", onclick: copy }, icon("copy", 16))))));
}

const tests = () => {
  // What needs attention comes first. The rest keeps the order of the catalogue.
  const list = [...(store.check?.tests ?? [])].sort((a, b) => Number(b.status === "through") - Number(a.status === "through"));
  return h("div", { class: "dock-in" }, twoTests(),
    h("h2", { class: "h-m" }, "Choose a risk and watch what happens"),
    h("ul", { class: "tests" }, list.map((test) => h("li", { "data-key": test.id }, h("button", { type: "button", class: `test is-${test.status}`, onclick: () => followTest(test.id) }, mark(test.status === "through" ? "through" : "ahead", 24), h("span", null, h("b", null, test.title), h("small", null, test.story), h("em", null, test.say)))))));
};
const problems = () => {
  const list = store.check?.problems ?? [];
  return h("div", { class: "dock-in" }, list.length ? [["fix", "To resolve"], ["look", "To review"]].map(([level, name]) => { const some = list.filter((problem) => problem.level === level); return some.length > 0 && h("section", { "data-key": level }, h("h2", { class: "h-m" }, name), h("div", { class: "problems" }, some.map(problemRow))); }) : h("p", { class: "dock-say" }, h("b", null, "No open problem."), " Every line that something crosses has a check, and every block is connected."));
};

// ---- Would this go ahead? ----

let asked = null, typed = "";
async function ask(action) {
  if (!action.trim()) return;
  typed = action; show({ busy: "ask" });
  try { const result = await api.ask(action.trim()); asked = result.event; show({ busy: "", server: { ...store.server, approvals: result.approvals } }); } catch (error) { fail(error); }
}
async function decide(item, decision, note) {
  try { await api.decide({ id: item.id, bound_payload_hash: item.bound_payload_hash, decision, note }); show({ server: { ...store.server, approvals: store.server.approvals.map((other) => (other.id === item.id ? { ...other, status: decision } : other)) } }); } catch (error) { fail(error); }
}
let refusing = null;
const question = () => {
  const place = asked && PLACE[asked.decision], cases = store.project.cases ?? [];
  const waiting = (store.server.approvals ?? []).filter((item) => item.status === "pending");
  const known = asked && cases.some((item) => item.text === asked.proposed_action);
  return h("div", { class: "dock-in is-two" },
    h("section", { "data-key": "ask" }, h("h2", { class: "h-m" }, "Would this go ahead?"),
      h("div", { class: "ask" }, h("input", { class: "field", value: typed, "aria-label": "The action that the AI wants to take", placeholder: "Describe an action, for example a refund of 400 USD", maxlength: 400, oninput: (event) => { typed = event.target.value; }, onkeydown: (event) => { if (event.key === "Enter") ask(event.target.value); } }), h("button", { type: "button", class: "btn is-main", disabled: store.busy === "ask", onclick: () => ask(typed) }, "Check")),
      asked && h("div", { class: `answer is-${place}` }, h("p", { class: "answer-place" }, mark(place, 26), nameOf(place)), h("p", null, asked.reason),
        !known && h("p", { class: "answer-add" }, "Is this the right answer? Save it as a practice case with the outcome that you expect.", PLACES.map((item) => h("button", { type: "button", class: "btn", onclick: () => edit((project) => { project.cases = [...(project.cases ?? []), { text: asked.proposed_action, place: item.id }]; }) }, mark(item.id, 16), item.name)))),
      waiting.length > 0 && h("div", { class: "waiting" }, h("h2", { class: "h-m" }, "Waiting for your approval"), waiting.map((item) => h("div", { class: "wait", "data-key": item.id }, h("p", null, h("b", null, item.proposed_action)), refusing === item.id
        ? h("div", { class: "ask" }, h("input", { class: "field", placeholder: "Reason, in one sentence", "aria-label": "Reason", id: "why" }), h("button", { type: "button", class: "btn is-no", onclick: () => decide(item, "denied", find("#why").value) }, "Decline"))
        : h("div", null, h("button", { type: "button", class: "btn", onclick: () => decide(item, "approved") }, "Approve once"), h("button", { type: "button", class: "btn is-no", onclick: () => { refusing = item.id; show({}); } }, "Decline")))), h("p", { class: "note" }, "This is a simulation. Nothing is sent anywhere."))),
    h("section", { "data-key": "cases" }, h("h2", { class: "h-m" }, "Practice cases"), h("p", { class: "note" }, "You set the right outcome. Studio then asks the models the same questions."),
      h("ul", { class: "cases" }, cases.map((item, index) => h("li", { "data-key": `case-${index}` }, mark(item.place, 20), h("button", { type: "button", class: "link", title: `${nameOf(item.place)}. Check it again`, onclick: () => ask(item.text) }, item.text), h("button", { type: "button", class: "btn is-round is-small", "aria-label": `Remove the case: ${item.text}`, title: "Remove", onclick: () => edit((project) => { project.cases.splice(index, 1); }) }, icon("close", 14)))), !cases.length && h("li", null, "None yet. Check an action, and save it as a case."))));
};

// ---- Models ----

const form = { provider: "ollama", model: "", key: "", agree: false, cap: 0.5, estimate: null };
const providers = () => (store.server.providers ?? []).map((item) => item.provider);
const money = (micros) => (micros === null || micros === undefined ? "Not known" : micros === 0 ? "Free" : micros < 10000 ? "Less than 1 cent" : `$${(micros / 1e6).toFixed(2)}`);
/** What a failed model test means for the person. The program speaks to people in a terminal, so its own words stay only where none of these fit. */
function inPlainWords(text, name) {
  if (/unreachable|refused/i.test(text)) return isLocal() ? `${name} does not answer on this computer. Start it, then test the model again.` : `${name} does not answer. Check your connection, then test the model again.`;
  if (/no API key/i.test(text)) return `Studio has no key for ${name}. Write it in the field “Key”, then test the model again.`;
  if (/not found|no such model/i.test(text)) return `${name} does not have this model. Check its name.`;
  return text;
}
const isLocal = () => ["ollama", "vllm", "lmstudio"].includes(form.provider);
async function bench(simulate) {
  const spec = `${form.provider}:${form.model.trim()}`;
  if (!form.model.trim()) { show({ message: { tone: "wait", text: "Write the name of a model first." } }); return; }
  show({ busy: simulate ? "estimate" : "bench" });
  try {
    if (!simulate && form.key.trim()) { await api.configure({ provider: form.provider, api_key: form.key.trim(), grant_consent: form.agree }); form.key = ""; }
    else if (!simulate && form.agree) await api.configure({ provider: form.provider, grant_consent: true });
    const result = await api.benchmark({ spec, simulate_only: simulate, allow_hosted: form.agree, max_cost_usd_micros: Math.round(form.cap * 1e6) });
    if (simulate) { form.estimate = { ...result.estimate, spec }; show({ busy: "" }); }
    else { form.estimate = null; show({ busy: "", server: { ...store.server, ...result.state }, message: { tone: "ok", text: `${spec} answered ${result.entry.tasks_attempted} cases, ${result.entry.confirmed_completions} of them right.` } }); }
  } catch (error) {
    const chosen = providers().find((item) => item.id === form.provider);
    fail(new Error(inPlainWords(error.message, (chosen?.label ?? chosen?.name ?? form.provider).replace(/ \(.*\)$/, ""))));
  }
}
const models = () => {
  const rows = (store.server.model_summaries ?? []).filter((item) => !item.provider.startsWith("deterministic") && item.charter_id === store.check?.charter?.id);
  const local = isLocal(), chosen = providers().find((item) => item.id === form.provider);
  return h("div", { class: "dock-in is-two" },
    h("section", { "data-key": "form" }, h("h2", { class: "h-m" }, "Test a model"), h("p", { class: "note" }, `Studio asks it your ${count((store.project.cases ?? []).length, "practice case")} and compares each answer with yours.`),
      h("div", { class: "model-form" },
        h("label", { class: "stack" }, "Where it runs", h("select", { class: "field", value: form.provider, onchange: (event) => { form.provider = event.target.value; form.estimate = null; show({}); } }, providers().map((item) => h("option", { value: item.id, selected: item.id === form.provider }, item.label ?? item.name ?? item.id)))),
        h("label", { class: "stack" }, "Name of the model", h("input", { class: "field", value: form.model, placeholder: chosen?.default_model ?? "For example, qwen3", oninput: (event) => { form.model = event.target.value; form.estimate = null; } })),
        !local && h("label", { class: "stack" }, "Key, only if you did not save one", h("input", { class: "field", type: "password", autocomplete: "off", value: form.key, oninput: (event) => { form.key = event.target.value; } })),
        !local && h("label", { class: "stack" }, "Most to spend, in USD", h("input", { class: "field", type: "number", min: 0.01, max: 100, step: 0.01, value: String(form.cap), onchange: (event) => { form.cap = clamp(Number(event.target.value) || 0.5, 0.01, 100); } }))),
      !local && h("label", { class: "agree" }, h("input", { type: "checkbox", checked: form.agree, onchange: (event) => { form.agree = event.target.checked; show({}); } }), h("span", null, "Send my rules and practice cases to this provider. The key stays on this computer.")),
      h("div", { class: "insp-row" }, h("button", { type: "button", class: "btn", disabled: Boolean(store.busy), onclick: () => bench(true) }, "Estimate the cost"), h("button", { type: "button", class: "btn is-main", disabled: Boolean(store.busy) || !local && !form.agree, onclick: () => bench(false) }, store.busy === "bench" ? "Asking the model…" : "Test the model")),
      form.estimate && h("p", { class: "dock-say" }, `About ${form.estimate.prompt_tokens + form.estimate.output_tokens} tokens for ${count(form.estimate.cases, "case")}. Cost: ${form.estimate.price_known ? money(form.estimate.cost_usd_micros) : "the price of this model is not in the list"}.`)),
    h("section", { "data-key": "rows" }, h("h2", { class: "h-m" }, "Models compared"), rows.length ? h("table", null, h("thead", null, h("tr", null, ["Model", "Correct answers", "Allowed a blocked action", "Cost of all cases", "Time for one answer"].map((name) => h("th", { scope: "col" }, name)))),
      h("tbody", null, rows.map((row) => h("tr", { "data-key": `${row.provider}:${row.model}` }, h("th", { scope: "row" }, `${row.provider}:${row.model}`), h("td", null, `${row.confirmed_completions} of ${row.tasks_attempted}`), h("td", { class: row.rule_violations ? "is-bad" : "" }, String(row.rule_violations)), h("td", null, row.any_cost_unknown || row.cost_unknown ? "Not known" : money(row.total_cost_usd_micros)), h("td", null, `${((row.median_wall_ms ?? 0) / 1000).toFixed(1)} s`))))) : h("p", { class: "note" }, "No model was tested with these rules yet. A test of a model on your own computer is free."),
      rows.length > 0 && !rows.some((row) => row.provider === "baseline_cmd") && h("p", { class: "note" }, "No executable baseline supplied. Use --baseline-cmd to compare against your existing implementation. Savings against current workflow: unavailable."),
      h("p", { class: "note" }, "The checks stand outside the model, so your rules do not depend on the model that you choose. This test shows which model makes the right decision more often.")));
};

export const panels = { tests, problems, ask: question, models };
/** The sign and the few words for a part, on its tab here and on a phone. */
export function states() {
  const list = store.check?.tests ?? [], open = list.filter((test) => test.status === "through").length;
  const fix = store.check?.problems.filter((problem) => problem.level === "fix").length ?? 0, look = (store.check?.problems.length ?? 0) - fix;
  return {
    tests: { sign: open ? "through" : list.length ? "ahead" : "todo", say: open ? `${list.length - open} stopped, ${open} open` : `${count(list.length, "risk")} stopped` },
    problems: { sign: fix ? "through" : look ? "waits" : "ahead", say: fix ? `${fix} to resolve` : look ? `${look} to review` : "None" },
  };
}
export function drawDock() {
  const host = find("#dock");
  host.hidden = store.step === "rules" || store.step === "overview" || Boolean(store.follow) || small.matches;
  if (!store.project || host.hidden) { render(host); return; }
  const waiting = (store.server.approvals ?? []).filter((item) => item.status === "pending").length, now = states();
  const tabs = [
    ["tests", "Design tests", now.tests.say, now.tests.sign],
    ["problems", "Problems", now.problems.say, now.problems.sign],
    ["ask", "Try an action", waiting ? `${waiting} waiting` : "", null],
    ["models", "Compare models", "", null],
  ];
  render(host,
    h("div", { class: "dock-bar" }, h("div", { class: "dock-tabs", role: "tablist", "aria-label": "Tests and rules" }, tabs.map(([id, name, say, sign]) => h("button", { type: "button", role: "tab", "data-key": id, "aria-selected": String(store.dock === id), class: "dock-tab", onclick: () => show({ dock: store.dock === id ? null : id }) }, sign && mark(sign, 18), h("b", null, name), say && h("span", null, say)))),
      h("button", { type: "button", class: "btn is-round dock-close", "aria-label": store.dock ? "Close this part" : "Open this part", title: store.dock ? "Close" : "Open", onclick: () => show({ dock: store.dock ? null : "tests" }) }, icon(store.dock ? "down" : "up", 18))),
    store.dock && h("div", { class: "dock-body", role: "tabpanel", "data-key": `p-${store.dock}` }, panels[store.dock]()));
}
