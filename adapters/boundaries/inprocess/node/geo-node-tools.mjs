// Geometer's in-process tool hook for Node agents whose tools are plain functions handed to a framework's
// own tool constructors: the Vercel AI SDK (`ai`), the OpenAI Agents SDK for JS (`@openai/agents`), LangChain.js and
// LangGraph.js (`@langchain/core/tools`), the Claude Agent SDK (`@anthropic-ai/claude-agent-sdk`) and Google's ADK
// (`@google/adk`). Real-agents slices 10 and 11, deferred D62.
//
// Load this file before the project's own code (`node --import /geo/geo-node-tools.mjs ...`, or NODE_OPTIONS). The
// packages above are then replaced, for that process only, by a thin layer over the real ones with the same exports,
// except that the function of each tool the project defines is replaced by one that first offers the call to the tool
// world (the routes and fault classes of the Mastra hook: it can be held, fail before it runs, or run with its reply
// lost) and reports what happened afterwards. The project's files are not changed. ES modules are reached through a
// module-loader hook, CommonJS through `require`.
//
// Not seen, whatever the framework: tools without a function in the agent's process (provider-defined and hosted tools,
// client-side tools the application answers), tools a callback adds while a run is under way, and the built-in tools
// of a coding-agent runtime (the Claude Agent SDK's `Bash`, `Read`, ...) which run in a separate process. A tool that
// streams preliminary results is run to its last result before the model sees it. Calls are offered one at a time.
// Without GEO_INPROCESS_URL nothing is replaced.

import Module, { createRequire, register } from 'node:module';
import { isMainThread } from 'node:worker_threads';
import * as hook from './geo-inprocess.mjs';

// The package each framework's tool constructor lives in, and the versions it was qualified against.
export const TESTED = { ai: ['5.0.0'], '@openai/agents': ['0.21.0'], '@langchain/core/tools': ['1.3.1'], '@anthropic-ai/claude-agent-sdk': ['0.3.312'], '@google/adk': ['2.3.0'] };
const SHIM = 'geo-shim:';
const HERE = import.meta.url;
const { state } = hook;

const versionOf = pkg => {
  try {
    return createRequire(process.cwd() + '/')(`${pkg.split('/').slice(0, pkg.startsWith('@') ? 2 : 1).join('/')}/package.json`).version;
  } catch {
    return null;
  }
};

/** A function whose calls are offered to the tool world first. `fn` receives the tool's input as its first argument. */
export function observeFn(name, fn) {
  if (typeof fn !== 'function' || !state.active) return fn;
  state.observed[name] ??= { id: name, source: null, approval: false };
  return function geometerObserved(...args) {
    return hook.observedCall(name, name, null, async () => {
      const r = await fn.apply(this, args);
      // A tool that streams preliminary results: the model is given the last one, as the frameworks do.
      if (r && typeof r === 'object' && typeof r[Symbol.asyncIterator] === 'function') {
        let last;
        for await (const part of r) last = part;
        return last;
      }
      return r;
    }, args[0]);
  };
}

const note = (agent, tool, why) => {
  if (!state.notObserved.some(n => n.tool === tool)) state.notObserved.push({ agent, tool, why });
};

// ---- the AI SDK: tools are an object of { name: tool({ execute }) } handed to generateText, streamText or an agent class.
const copies = new WeakMap();

/** Copies of the executable tools in `tools` that offer their calls first; the originals are not changed. */
export function wrapTools(tools) {
  if (!state.active || !tools || typeof tools !== 'object' || Array.isArray(tools)) return tools;
  const out = {};
  for (const [name, t] of Object.entries(tools)) {
    if (!t || typeof t !== 'object') {
      out[name] = t;
      continue;
    }
    if (typeof t.execute !== 'function') {
      note('ai-sdk', name, t.type === 'provider-defined' || t.type === 'provider'
        ? "runs on the model provider's servers, not in the agent's process"
        : 'has no execute function (the application answers it)');
      out[name] = t;
      continue;
    }
    let byName = copies.get(t);
    if (!byName) copies.set(t, (byName = new Map()));
    let copy = byName.get(name);
    if (!copy) {
      copy = Object.create(Object.getPrototypeOf(t), Object.getOwnPropertyDescriptors(t));
      Object.defineProperty(copy, 'execute', { configurable: true, enumerable: true, writable: true, value: observeFn(name, t.execute) });
      byName.set(name, copy);
      state.observed[name].approval = Boolean(t.needsApproval);
    }
    out[name] = copy;
  }
  return out;
}

const withTools = o => (o && typeof o === 'object' && o.tools ? { ...o, tools: wrapTools(o.tools) } : o);
const named = (n, f) => ({ [n]: f })[n];
const subclass = (Base, n, adapt) => ({ [n]: class extends Base { constructor(a, ...r) { super(adapt(a), ...r); } } })[n];

/** For each package: the replacements of its exports (the same names, the same behaviour, observed tools). */
const WRAPPERS = {
  ai: real => {
    const out = {};
    for (const f of ['generateText', 'streamText']) {
      if (typeof real[f] === 'function') out[f] = named(f, function (opts, ...rest) { return real[f].call(this, withTools(opts), ...rest); });
    }
    for (const c of ['ToolLoopAgent', 'Experimental_Agent']) {
      if (typeof real[c] === 'function') out[c] = subclass(real[c], c, withTools);
    }
    return out;
  },
  // `tool({ name, execute })`
  '@openai/agents': real => ({
    tool: named('tool', function (o, ...rest) {
      return real.tool.call(this, o && typeof o.execute === 'function' ? { ...o, execute: observeFn(o.name || o.execute.name, o.execute) } : o, ...rest);
    }),
  }),
  // `tool(func, { name })`, `new DynamicStructuredTool({ name, func })`, `new DynamicTool({ name, func })`
  '@langchain/core/tools': real => {
    const out = {
      tool: named('tool', function (func, fields, ...rest) {
        return real.tool.call(this, typeof func === 'function' ? observeFn((fields && fields.name) || func.name, func) : func, fields, ...rest);
      }),
    };
    const adapt = f => (f && typeof f.func === 'function' ? { ...f, func: observeFn(f.name || f.func.name, f.func) } : f);
    for (const c of ['DynamicStructuredTool', 'DynamicTool']) if (typeof real[c] === 'function') out[c] = subclass(real[c], c, adapt);
    return out;
  },
  // `tool(name, description, schema, handler)`
  '@anthropic-ai/claude-agent-sdk': real => ({
    tool: named('tool', function (name, description, schema, handler, ...rest) {
      return real.tool.call(this, name, description, schema, observeFn(name, handler), ...rest);
    }),
  }),
  // `new FunctionTool({ name, execute })`
  '@google/adk': real => ({
    FunctionTool: subclass(real.FunctionTool, 'FunctionTool', o => (o && typeof o.execute === 'function' ? { ...o, execute: observeFn(o.name || o.execute.name, o.execute) } : o)),
  }),
};
const PACKAGES = Object.keys(WRAPPERS);

/** The replacement for the exports of `ai` (kept for the contract tests). */
export const wrapAi = WRAPPERS.ai;
export const wrapPackage = (pkg, real) => WRAPPERS[pkg](real);

async function hello() {
  const body = {
    framework: state.framework,
    version: state.version,
    tested: (TESTED[state.package] || []).includes(state.version),
    capture: 'exact',
    runtime: `node ${process.versions.node}`,
    driver: process.env.GEO_DRIVER_MODE || null,
    observed: Object.entries(state.observed).sort().map(([tool, w]) => ({ tool, id: w.id, source: w.source, capture: 'exact', approval: w.approval })),
    not_observed: state.notObserved,
    pid: process.pid,
  };
  try {
    const r = await hook.request('/__geo/inprocess/hello', body, {}, 30000);
    state.run = r.body?.run || 'r0';
  } catch (e) {
    state.active = false;
    state.reason = `the tool world did not answer (${e.message}); tools run unobserved`;
    hook.say(state.reason);
  }
}

const LABEL = { ai: 'vercel-ai', '@openai/agents': 'openai-agents-js', '@langchain/core/tools': 'langchainjs', '@anthropic-ai/claude-agent-sdk': 'claude-agent-sdk', '@google/adk': 'google-adk' };

/** Called when a wrapped package is first loaded: the first one names the framework in the report. */
function loaded(pkg) {
  if (state.package) return;
  state.package = pkg;
  state.framework = LABEL[pkg];
  state.version = versionOf(pkg);
}

function activate() {
  if (!process.env.GEO_INPROCESS_URL) {
    state.reason = 'GEO_INPROCESS_URL is not set (the hook is only active in the sandbox)';
    return false;
  }
  state.active = true;
  state.lazyHello = hello;
  return true;
}

// ---- CommonJS: `require('<package>')` answers a view of the real exports with the wrapped ones in front.
const views = new WeakMap();
function cjsView(pkg, real) {
  let v = views.get(real);
  if (!v) {
    loaded(pkg);
    const over = WRAPPERS[pkg](real);
    v = new Proxy(real, { get: (t, k, r) => (Object.hasOwn(over, k) ? over[k] : Reflect.get(t, k, r)) });
    views.set(real, v);
  }
  return v;
}

// ---- ES modules: loader hooks. `import ... from '<package>'` is answered by a generated module that re-exports the
// real one and replaces the names above; it imports this file again, in the main thread, where the state lives.
// Node 22.15+ runs synchronous hooks in the main thread (`registerHooks`); older versions run the two async
// functions in a loader thread (`register`), which can also check which names the real package exports.
const shimUrl = (pkg, real) => `${SHIM}${encodeURIComponent(pkg)}?real=${encodeURIComponent(real)}`;
const shimSource = (pkg, real, over) => [
  `import * as real from ${JSON.stringify(real)};`,
  `import { wrapPackage, loaded } from ${JSON.stringify(HERE)};`,
  `export * from ${JSON.stringify(real)};`,
  `loaded(${JSON.stringify(pkg)});`,
  `const over = wrapPackage(${JSON.stringify(pkg)}, real);`,
  ...over.map(n => `export const ${n} = over.${n};`),
].join('\n');
const targetOf = (specifier, context) => (PACKAGES.includes(specifier) && !String(context.parentURL || '').startsWith(SHIM) ? specifier : null);
export { loaded };

// Names a package's wrapper replaces, found by running it over an empty export object (it only reads the names it needs).
const replaced = pkg => {
  const probe = new Proxy({}, { get: () => function () {}, has: () => true });
  try {
    return Object.keys(WRAPPERS[pkg](probe));
  } catch {
    return Object.keys(WRAPPERS[pkg]({}));
  }
};

export async function resolve(specifier, context, next) {
  const r = await next(specifier, context);
  const pkg = targetOf(specifier, context);
  return pkg && String(r.url).startsWith('file:') ? { url: shimUrl(pkg, r.url), shortCircuit: true, format: 'module' } : r;
}

export async function load(url, context, next) {
  if (!url.startsWith(SHIM)) return next(url, context);
  const u = new URL(url);
  const pkg = decodeURIComponent(u.pathname);
  const real = u.searchParams.get('real');
  const exported = Object.keys(await import(real));
  return { format: 'module', source: shimSource(pkg, real, replaced(pkg).filter(n => exported.includes(n))), shortCircuit: true };
}

function registerLoader() {
  if (typeof Module.registerHooks === 'function') {
    Module.registerHooks({
      resolve(specifier, context, next) {
        const r = next(specifier, context);
        const pkg = targetOf(specifier, context);
        return pkg && String(r.url).startsWith('file:') ? { url: shimUrl(pkg, r.url), shortCircuit: true, format: 'module' } : r;
      },
      load(url, context, next) {
        if (!url.startsWith(SHIM)) return next(url, context);
        const u = new URL(url);
        const pkg = decodeURIComponent(u.pathname);
        return { format: 'module', source: shimSource(pkg, u.searchParams.get('real'), replaced(pkg)), shortCircuit: true };
      },
    });
  } else {
    register(HERE);
  }
}

if (isMainThread) {
  if (activate()) {
    try {
      registerLoader();
    } catch (e) {
      hook.say(`the module-loader hook could not be registered (${e.message}); ES module imports are not observed`);
    }
    const original = Module.prototype.require;
    Module.prototype.require = function (id) {
      const m = original.apply(this, arguments);
      return PACKAGES.includes(id) && m && typeof m === 'object' ? cjsView(id, m) : m;
    };
  }
}
