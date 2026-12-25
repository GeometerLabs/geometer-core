/** Step 5. All rules and limits of the project, line by line, so that one person can read and check the whole system. */
import { count, h } from "./dom.js";
import { mark, PLACES } from "./icons.js";
import { limitField, problemRow } from "./inspect.js";
import { followTest } from "./follow.js";
import { testsSay } from "./dock.js";
import { picture } from "./picture.js";
import { checksOn, kindOf, linesInOrder, show, store } from "./store.js";

const FIELD = { ahead: "allow", waits: "require_human", stopped: "forbid" };
let only = "all";
const openBlock = (block) => show({ step: "ai", selected: [block.id], wire: null, line: null });
const shows = (place) => only === "all" || only === place;

const cells = (rules) => PLACES.filter((place) => shows(place.id)).map((place) => h("td", { "data-label": place.name }, rules[place.id].length ? h("ul", null, rules[place.id].map((rule) => h("li", null, mark(place.id, 16), h("span", null, rule)))) : h("span", { class: "none" }, "No rule")));
function table(name, say, rows) {
  const some = rows.filter((row) => PLACES.some((place) => shows(place.id) && row.rules[place.id].length));
  return some.length > 0 && h("section", { class: "over-part", "data-key": name }, h("h2", null, name), say && h("p", { class: "lead" }, say),
    h("table", { class: "over" }, h("thead", null, h("tr", null, h("th", { scope: "col" }, "Where"), PLACES.filter((place) => shows(place.id)).map((place) => h("th", { scope: "col" }, place.name)))),
      h("tbody", null, some.map((row) => h("tr", { "data-key": row.id }, h("th", { scope: "row" }, row.block ? h("button", { type: "button", class: "link", onclick: () => openBlock(row.block) }, row.block.title) : row.name, row.block?.off.length > 0 && h("small", null, "One part is switched off")), cells(row.rules))))));
}

export function overviewPage() {
  const { project, check } = store, totals = check?.totals ?? {}, lines = linesInOrder();
  const row = (block) => ({ id: block.id, block, rules: block.rules });
  const loose = project.blocks.filter((block) => !block.line), limits = project.blocks.filter((block) => block.limits.length);
  const checks = project.blocks.filter((block) => kindOf(block).shape === "gate").length, fix = check?.problems.filter((problem) => problem.level === "fix") ?? [];
  const missing = check?.level?.missing_for_next ?? [];
  return h("div", { class: "sheet", "data-key": "overview" },
    h("section", { class: "over-head" }, h("div", { class: "over-title" }, h("div", null, h("h1", null, project.name), h("p", { class: "lead" }, project.purpose),
      h("p", null, `${count(totals.blocks ?? 0, "block")}, ${count(checks, "check")} on ${count(lines.length, "line")}, ${count((totals.ahead ?? 0) + (totals.waits ?? 0) + (totals.stopped ?? 0), "rule")} and ${count(totals.limits ?? 0, "limit")}. ${testsSay(check?.tests ?? [])}`)),
        h("button", { type: "button", class: "over-map", "aria-label": "Open the board", title: "Open the board", onclick: () => show({ step: "ai" }) }, picture({ map: { lines: lines.map((line) => line.x), blocks: project.blocks.map((block) => ({ x: block.x, y: block.y, shape: kindOf(block).shape })) } }))),
      h("dl", { class: "who" }, [["The person in charge", project.charter.owner.role], ["Where this person is asked", project.charter.owner.approval_system], ["Where the result is written down", project.charter.action.system_of_record]].map(([name, value]) => h("div", null, h("dt", null, name), h("dd", null, value || "Not filled in yet"))))),
    fix.length > 0 && h("section", { class: "over-part" }, h("h2", null, "To solve first"), h("div", { class: "problems" }, fix.map(problemRow))),
    h("fieldset", { class: "choice" }, h("legend", null, "Show the rules that say"), [["all", "Everything"], ...PLACES.map((place) => [place.id, place.name])].map(([id, name]) => h("label", null, h("input", { type: "radio", name: "only", checked: only === id, onchange: () => { only = id; show({}); } }), h("span", null, name)))),
    table("The whole project", null, [{ id: "base", name: "Always", rules: Object.fromEntries(PLACES.map((place) => [place.id, project.charter.autonomy[FIELD[place.id]]])) }]),
    lines.map((line) => table(`The line “${line.name}”`, null, checksOn(line.id).map(row))),
    table("AI, memory and other blocks", null, loose.map(row)),
    limits.length > 0 && h("section", { class: "over-part" }, h("h2", null, "Limits"), h("p", { class: "lead" }, "Change a number here, and it changes on the board."), h("div", { class: "limits" }, limits.map((block) => h("div", { "data-key": block.id }, h("h3", null, h("button", { type: "button", class: "link", onclick: () => openBlock(block) }, block.title)), block.limits.map((limit) => limitField(block, limit)))))),
    (check?.tests.length ?? 0) > 0 && h("section", { class: "over-part" }, h("h2", null, "Tests of the design"), h("ul", { class: "over-tests" }, check.tests.map((test) => h("li", { "data-key": test.id }, mark(test.status === "through" ? "through" : "ahead", 20), h("div", null, h("button", { type: "button", class: "link", onclick: () => followTest(test.id) }, test.title), h("p", null, test.say)))))),
    h("section", { class: "over-part" }, h("h2", null, "What Studio does not know"), h("p", { class: "lead" }, "This is a design with its rules. Nothing here runs yet, and Studio did not test your code."),
      h("ul", { class: "plain" }, project.charter.coverage.exclusions.map((item) => h("li", null, `Outside these rules: ${item.charAt(0).toLowerCase()}${item.slice(1)}.`)),
        h("li", null, "Your technical team connects the checks to the real system, with Guard."), h("li", null, "Then crash tests show whether the code keeps the rules.")),
      missing.length > 0 && h("details", { class: "tech" }, h("summary", null, "For your technical team: the next commands"), h("ul", { class: "plain" }, missing.map((item) => h("li", null, item))), h("pre", null, "geo explore --charter geometer.charter.yaml\ngeo mcp serve"))));
}
