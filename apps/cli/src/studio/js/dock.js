/** The lower part: tests, problems, a question to the rules, and the models. Closed, it is one row that still says how the design is doing. */
import { api } from "./api.js";
import { clamp, count, find, h, render } from "./dom.js";
import { icon, mark, PLACES } from "./icons.js";
import { followTest } from "./follow.js";
import { problemRow } from "./inspect.js";
import { edit, show, store } from "./store.js";

const PLACE = { ALLOW: "ahead", HOLD_FOR_HUMAN: "waits", BLOCKED: "stopped" };
const nameOf = (place) => PLACES.find((item) => item.id === place).name;
const fail = (error) => show({ busy: "", message: { tone: "no", text: error.message } });

/** One sentence that says how the tests went. */
export function testsSay(tests) {
  if (!tests.length) return "No test fits yet. Put in something that comes in, an AI and a result.";
  const open = tests.filter((test) => test.status === "through").length;
  return open ? `${count(open, "problem")} of ${tests.length} ${open === 1 ? "gets" : "get"} through.` : `${tests.length === 1 ? "One test" : `All ${tests.length} tests`}, and nothing gets through.`;
}

const tests = () => {
  const list = store.check?.tests ?? [];
  return h("div", { class: "dock-in" }, h("p", { class: "dock-say" }, h("b", null, testsSay(list)), " Studio runs these again after every change. Choose one to watch it on the board."),
    h("ul", { class: "tests" }, list.map((test) => h("li", { "data-key": test.id }, h("button", { type: "button", class: `test is-${test.status}${store.follow?.id === test.id ? " is-on" : ""}`, onclick: () => followTest(test.id) }, mark(test.status === "through" ? "through" : "ahead", 24), h("span", null, h("b", null, test.title), h("small", null, test.story), h("em", null, test.say)))))),
    h("p", { class: "note" }, "These tests check the design: is the right check in the right place? They do not run your code. For that, use ", h("code", null, "geo explore"), " with the saved rules."));
};
const problems = () => {
  const list = store.check?.problems ?? [];
  return h("div", { class: "dock-in" }, list.length ? [["fix", "To solve"], ["look", "Worth a look"]].map(([level, name]) => { const some = list.filter((problem) => problem.level === level); return some.length > 0 && h("section", { "data-key": level }, h("h2", { class: "h-m" }, name), h("div", { class: "problems" }, some.map(problemRow))); }) : h("p", { class: "dock-say" }, h("b", null, "No open problem."), " Every line that something crosses has a check, and every block is connected."));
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
      h("div", { class: "ask" }, h("input", { class: "field", value: typed, "aria-label": "What the AI wants to do", placeholder: "Write what the AI wants to do", maxlength: 400, oninput: (event) => { typed = event.target.value; }, onkeydown: (event) => { if (event.key === "Enter") ask(event.target.value); } }), h("button", { type: "button", class: "btn is-main", disabled: store.busy === "ask", onclick: () => ask(typed) }, "Check")),
      asked && h("div", { class: `answer is-${place}` }, h("p", { class: "answer-place" }, mark(place, 26), nameOf(place)), h("p", null, asked.reason),
        !known && h("p", { class: "answer-add" }, "Is this right? Keep it as a practice case. It should be:", PLACES.map((item) => h("button", { type: "button", class: "btn", onclick: () => edit((project) => { project.cases = [...(project.cases ?? []), { text: asked.proposed_action, place: item.id }]; }) }, mark(item.id, 16), item.name)))),
      waiting.length > 0 && h("div", { class: "waiting" }, h("h2", { class: "h-m" }, "What waits for you"), waiting.map((item) => h("div", { class: "wait", "data-key": item.id }, h("p", null, h("b", null, item.proposed_action)), refusing === item.id
        ? h("div", { class: "ask" }, h("input", { class: "field", placeholder: "Why not? One sentence is enough", "aria-label": "Why not", id: "why" }), h("button", { type: "button", class: "btn is-no", onclick: () => decide(item, "denied", find("#why").value) }, "Refuse"))
        : h("div", null, h("button", { type: "button", class: "btn", onclick: () => decide(item, "approved") }, "Say yes, this once"), h("button", { type: "button", class: "btn is-no", onclick: () => { refusing = item.id; show({}); } }, "Refuse")))), h("p", { class: "note" }, "This is practice. Nothing is sent anywhere."))),
    h("section", { "data-key": "cases" }, h("h2", { class: "h-m" }, "Practice cases"), h("p", { class: "note" }, "You say what is right. Studio asks the models the same questions."),
      h("ul", { class: "cases" }, cases.map((item, index) => h("li", { "data-key": `case-${index}` }, mark(item.place, 20), h("button", { type: "button", class: "link", title: `${nameOf(item.place)}. Check it again`, onclick: () => ask(item.text) }, item.text), h("button", { type: "button", class: "btn is-round is-small", "aria-label": `Remove the case: ${item.text}`, title: "Remove", onclick: () => edit((project) => { project.cases.splice(index, 1); }) }, icon("close", 14)))), !cases.length && h("li", null, "None yet. Check something, and keep it as a case."))));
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
    h("section", { "data-key": "rows" }, h("h2", { class: "h-m" }, "Models compared"), rows.length ? h("table", null, h("thead", null, h("tr", null, ["Model", "Right answers", "Allowed what you forbid", "Cost of all tests", "Time for one answer"].map((name) => h("th", { scope: "col" }, name)))),
      h("tbody", null, rows.map((row) => h("tr", { "data-key": `${row.provider}:${row.model}` }, h("th", { scope: "row" }, `${row.provider}:${row.model}`), h("td", null, `${row.confirmed_completions} of ${row.tasks_attempted}`), h("td", { class: row.rule_violations ? "is-bad" : "" }, String(row.rule_violations)), h("td", null, row.any_cost_unknown || row.cost_unknown ? "Not known" : money(row.total_cost_usd_micros)), h("td", null, `${((row.median_wall_ms ?? 0) / 1000).toFixed(1)} s`))))) : h("p", { class: "note" }, "No model was tested with these rules yet. A model on your own computer costs nothing."),
      h("p", { class: "note" }, "The checks stand outside the model, so your rules do not depend on the model that you choose. The test shows which one is right more often by itself.")));
};

const panels = { tests, problems, ask: question, models };
export function drawDock() {
  const host = find("#dock");
  host.hidden = store.step === "rules" || store.step === "overview";
  if (!store.project || host.hidden) return;
  const { check } = store, list = check?.tests ?? [], open = list.filter((test) => test.status === "through").length;
  const fix = check?.problems.filter((problem) => problem.level === "fix").length ?? 0, look = (check?.problems.length ?? 0) - fix;
  const waiting = (store.server.approvals ?? []).filter((item) => item.status === "pending").length;
  const tabs = [
    ["tests", "Tests", open ? `${open} of ${list.length} get through` : `${list.length} of ${list.length} held`, open ? "through" : list.length ? "ahead" : "todo"],
    ["problems", "Problems", fix ? `${fix} to solve` : look ? `${look} to look at` : "None", fix ? "through" : look ? "waits" : "ahead"],
    ["ask", "Ask the rules", waiting ? `${waiting} waiting` : "", null],
    ["models", "Models", "", null],
  ];
  host.toggleAttribute("data-open", Boolean(store.dock));
  render(host,
    h("div", { class: "dock-bar" }, h("div", { class: "dock-tabs", role: "tablist", "aria-label": "Tests and rules" }, tabs.map(([id, name, say, sign]) => h("button", { type: "button", role: "tab", "data-key": id, "aria-selected": String(store.dock === id), class: "dock-tab", onclick: () => show({ dock: store.dock === id ? null : id }) }, sign && mark(sign, 18), h("b", null, name), say && h("span", null, say)))),
      h("button", { type: "button", class: "btn is-round dock-close", "aria-label": store.dock ? "Close this part" : "Open this part", title: store.dock ? "Close" : "Open", onclick: () => show({ dock: store.dock ? null : "tests" }) }, icon(store.dock ? "down" : "up", 18))),
    store.dock && h("div", { class: "dock-body", role: "tabpanel", "data-key": `p-${store.dock}` }, panels[store.dock]()));
}
