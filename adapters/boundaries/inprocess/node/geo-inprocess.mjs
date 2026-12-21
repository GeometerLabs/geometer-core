// Geometer's in-process tool hook for agents written with Mastra (ADR-0042).
//
// Mastra tools are functions inside the agent's process (`createTool({ id, execute })`), so no network
// call shows Geometer that a tool ran. Geometer's driver imports this module and, once the project's
// Mastra instance is loaded, wraps the `execute` of every tool its agents hold (the project's files are
// not changed):
//
// 1. Before the tool runs, the call (the name the model uses, the tool's id, the arguments, where the
//    tool is defined) is sent to the tool world over HTTP. Geometer's controlled gateway holds it like any
//    other tool call, so Explore decides when it runs and which of its alternatives happens.
// 2. The gateway's answer says which alternative was chosen: run the tool; fail before it runs (a lost
//    request); or run it and then fail as if its reply had been lost (the effect happened, the agent is
//    told the call timed out).
// 3. After the tool, what happened is reported: returned or threw, a digest and a short preview of the
//    result. Mastra hands tools no shared state object to compare, so what a tool changed is not
//    observed by this hook: its effect is recorded as unknown, never as confirmed. Calls to services the
//    tool world answers are observed by its gateways as usual.
//
// A synthetic failure is thrown from the tool, so Mastra's own error path decides what the model sees.
// Tool calls are run one at a time while observed. Nothing here is active unless GEO_INPROCESS_URL is set.

import http from 'node:http';
import crypto from 'node:crypto';
import { createRequire } from 'node:module';

const URL_ = (process.env.GEO_INPROCESS_URL || '').replace(/\/+$/, '');
const TIMEOUT_MS = Number(process.env.GEO_INPROCESS_TIMEOUT_S || '900') * 1000;
// Versions of @mastra/core this hook was qualified against.
export const TESTED = ['1.67.0'];
const MARK = Symbol.for('geometer.inprocess.wrapped');

export const state = { active: false, run: null, version: null, reason: null, observed: {}, notObserved: [], calls: 0, framework: 'mastra', package: null, lazyHello: null };

export function say(msg) {
  process.stderr.write(`geometer in-process hook: ${msg}\n`);
}

export function request(path, body, headers = {}, timeoutMs = TIMEOUT_MS) {
  const u = new URL(URL_ + path);
  const data = Buffer.from(JSON.stringify(body ?? {}));
  return new Promise((resolve, reject) => {
    const req = http.request(
      {
        hostname: u.hostname,
        port: u.port || 80,
        path: u.pathname + u.search,
        method: 'POST',
        headers: { 'content-type': 'application/json', 'content-length': data.length, ...headers },
        timeout: timeoutMs,
      },
      res => {
        const chunks = [];
        res.on('data', c => chunks.push(c));
        res.on('end', () => {
          let parsed = {};
          try {
            parsed = JSON.parse(Buffer.concat(chunks).toString() || '{}');
          } catch {
            parsed = {};
          }
          resolve({ status: res.statusCode, headers: res.headers, body: parsed });
        });
        res.on('error', reject);
      },
    );
    req.on('timeout', () => req.destroy(new Error('timed out')));
    req.on('error', reject);
    req.end(data);
  });
}

export function safeName(name) {
  return (String(name || 'tool').replace(/[^A-Za-z0-9_.-]/g, '_').slice(0, 80)) || 'tool';
}

function mastraVersion() {
  try {
    const req = createRequire(process.cwd() + '/');
    return req('@mastra/core/package.json').version;
  } catch {
    return null;
  }
}

function preview(result) {
  let text;
  try {
    text = typeof result === 'string' ? result : JSON.stringify(result);
  } catch {
    text = String(result);
  }
  text = text ?? 'undefined';
  return [text.slice(0, 200), 'sha256:' + crypto.createHash('sha256').update(text).digest('hex')];
}

let chain = Promise.resolve();

/** Offer one call, then do what the gateway decided. */
export async function observedCall(name, id, source, run, input) {
  if (!state.active) return run();
  const turn = chain.then(async () => {
    // A hook that learns its tools as the agent builds them (the AI SDK's) registers with the first call.
    if (!state.run && state.lazyHello) await state.lazyHello();
    if (!state.run) return run();
    state.calls += 1;
    const args = input && typeof input === 'object' && !Array.isArray(input) ? input : { $value: input };
    const headers = { 'x-geo-inprocess-framework': `${state.framework}/${state.version || 'unknown'}` };
    if (source) headers['x-geo-inprocess-source'] = source;
    if (id && id !== name) headers['x-geo-inprocess-tool-id'] = String(id);
    let r;
    try {
      r = await request(`/runs/${state.run}/tools/${safeName(name)}`, args, headers);
    } catch (e) {
      // The trial ended without this call being let through, or the tool world is gone.
      throw new Error(`The connection was closed: ${e.message}`);
    }
    const fault = r.headers['x-geo-inprocess-fault'];
    const call = r.body?.call;
    if (fault === 'lost-request') throw new Error('The request timed out. Please try again.');
    const started = Date.now();
    let outcome = 'returned', error = null, result, thrown = null;
    try {
      result = await run();
    } catch (e) {
      outcome = 'raised';
      error = `${e?.name || 'Error'}: ${String(e?.message || e).slice(0, 300)}`;
      thrown = e;
    }
    const [p, d] = outcome === 'returned' ? preview(result) : [null, null];
    try {
      await request('/__geo/inprocess/outcome', {
        run: state.run, call, tool: name, outcome, error, result_preview: p, result_digest: d,
        context: 'none', changed: [], seconds: (Date.now() - started) / 1000, source, fault: fault || null,
      }, {}, 30000);
    } catch (e) {
      say(`could not report the outcome of ${name}: ${e.message}`);
    }
    if (fault === 'lost-reply') throw new Error('The request timed out. Please try again.');
    if (thrown) throw thrown;
    return result;
  });
  // The next call waits for this one, whether it succeeded or not.
  chain = turn.catch(() => {});
  return turn;
}

/** Wrap one Mastra tool (idempotent). `name` is the key the model calls it by. */
export function wrapTool(name, tool, source) {
  if (!tool || typeof tool !== 'object') return { tool: name, why: 'not a tool object' };
  if (tool[MARK]) return null;
  if (typeof tool.execute !== 'function') {
    return { tool: name, why: tool.type === 'provider-defined' || tool.type === 'provider'
      ? "runs on the model provider's servers (a provider-defined tool), not in the agent's process"
      : 'has no execute function to observe' };
  }
  const orig = tool.execute;
  const id = tool.id || name;
  tool.execute = function geometerObserved(input, context) {
    return observedCall(name, id, source, () => orig.call(this, input, context), input);
  };
  Object.defineProperty(tool, MARK, { value: true });
  state.observed[name] = { id, source: source || null, approval: !!tool.requireApproval };
  return null;
}

/** Wrap the tools of every agent a Mastra instance holds (and the agents they delegate to), then
 * register this process with the tool world. `sources` maps a tool id or name to where it is defined. */
export async function observeMastra(mastra, sources = {}) {
  if (!URL_) {
    state.reason = 'GEO_INPROCESS_URL is not set (the hook is only active in the sandbox)';
    return state;
  }
  state.version = mastraVersion();
  const agents = typeof mastra?.listAgents === 'function' ? mastra.listAgents() : typeof mastra?.getAgents === 'function' ? mastra.getAgents() : null;
  if (!agents) {
    state.reason = `this version of Mastra (${state.version}) has no listAgents(), so its tools cannot be found`;
    return state;
  }
  state.active = true;
  const seen = new Set();
  const todo = Object.entries(agents);
  while (todo.length) {
    const [key, agent] = todo.pop();
    if (!agent || seen.has(agent)) continue;
    seen.add(agent);
    let tools = null;
    try {
      tools = typeof agent.listTools === 'function' ? await agent.listTools() : typeof agent.getTools === 'function' ? await agent.getTools() : null;
    } catch (e) {
      state.notObserved.push({ agent: key, tool: '(all)', why: `its tools could not be listed (${e.message})` });
    }
    if (tools == null) {
      state.notObserved.push({ agent: key, tool: '(all)', why: 'this version of Mastra does not list an agent\'s tools' });
    } else {
      // Tools built per request (a function of the request context) are new objects every time: the ones
      // wrapped here would not be the ones the agent calls.
      let again = null;
      try {
        again = typeof agent.listTools === 'function' ? await agent.listTools() : null;
      } catch {
        again = null;
      }
      for (const [name, tool] of Object.entries(tools)) {
        if (again && again[name] !== tool) {
          state.notObserved.push({ agent: key, tool: name, why: 'built anew for every request, so the hook cannot wrap the object the agent will call' });
          continue;
        }
        const r = wrapTool(name, tool, sources[tool?.id] || sources[name]);
        if (r) state.notObserved.push({ agent: key, ...r });
      }
    }
    try {
      const subs = typeof agent.listAgents === 'function' ? await agent.listAgents() : null;
      for (const [k, a] of Object.entries(subs || {})) todo.push([k, a]);
    } catch {
      // A delegate list that cannot be read: its tools are found through the Mastra instance if registered.
    }
  }
  const body = {
    framework: 'mastra',
    version: state.version,
    tested: TESTED.includes(state.version),
    capture: 'exact',
    runtime: `node ${process.versions.node}`,
    // How the driver ran the agent (set by Geometer's driver before this call), for the report.
    driver: process.env.GEO_DRIVER_MODE || null,
    observed: Object.entries(state.observed).sort().map(([tool, w]) => ({ tool, id: w.id, source: w.source, capture: 'exact', approval: w.approval })),
    not_observed: state.notObserved,
    pid: process.pid,
  };
  try {
    const r = await request('/__geo/inprocess/hello', body, {}, 30000);
    state.run = r.body?.run || 'r0';
  } catch (e) {
    state.active = false;
    state.reason = `the tool world did not answer (${e.message}); tools run unobserved`;
    say(state.reason);
  }
  return state;
}
