/** Talks to the local server of `geo studio`. A failed answer becomes an Error whose message can be shown to the person as it is. */
async function call(path, body) {
  let answer;
  try {
    answer = await fetch(`/api/v1/${path}`, body === undefined ? undefined : { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });
  } catch {
    throw new Error("Studio has stopped. Start it again with “geo studio” in the terminal, then reload this page. Your last saved project is still in the folder.");
  }
  const data = await answer.json().catch(() => ({}));
  if (!answer.ok) throw new Error(data.error || `Studio could not do this (${answer.status}).`);
  return data;
}

export const api = {
  catalog: () => call("catalog"),
  state: () => call("state"),
  open: (request) => call("project/open", request),
  check: (project) => call("project/check", { project }),
  save: (project) => call("project/save", { project }),
  charter: (project, yaml) => call("project/charter", { project, yaml }),
  ask: (action) => call("ask", { action }),
  decide: (request) => call("approvals/decide", request),
  configure: (request) => call("models/configure", request),
  benchmark: (request) => call("models/benchmark", request),
};
