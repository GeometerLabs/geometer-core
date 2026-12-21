// Geometer's stdio MCP bridge for Node images (real-agents slice 8, deferred D28). Same contract as
// ../python/geo_mcp_bridge.py: `node /geo/geo-mcp-bridge.mjs --name files -- node server.mjs`.
// It starts the real server, relays JSON-RPC lines unchanged, registers `tools/list` answers with the tool
// world, offers every `tools/call` to it before the server sees it (a lost request never reaches the server; a
// lost reply runs the call and answers the host with a timeout) and reports the outcome. It uses the in-process
// hooks' routes (/__geo/inprocess/hello, /runs/<run>/tools/<name>, /__geo/inprocess/outcome). Without
// GEO_INPROCESS_URL it only relays. Standard library only.
import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import http from 'node:http';
import readline from 'node:readline';
import fs, { readFileSync } from 'node:fs';

// The tool world's address: the environment, else the file baked into Geometer's image. MCP hosts start a stdio
// server with a scrubbed environment, so the variable alone would leave the bridge idle where it is needed.
function toolWorldUrl() {
  let url = process.env.GEO_INPROCESS_URL || '';
  if (!url) {
    try { url = JSON.parse(readFileSync(process.env.GEO_MCP_BRIDGE_CONFIG || '/geo/mcp-bridge.json', 'utf8')).url || ''; } catch { url = ''; }
  }
  return url.replace(/\/+$/, '');
}
const URL_ = toolWorldUrl();
const TIMEOUT_MS = Number(process.env.GEO_INPROCESS_TIMEOUT_S || '900') * 1000;
const TIMEOUT_TEXT = 'The request timed out. Please try again.';

export const safeName = (n) => String(n || 'tool').replace(/[^A-Za-z0-9_.-]/g, '_').slice(0, 80) || 'tool';

function request(path, body, headers = {}, timeoutMs = TIMEOUT_MS) {
  return new Promise((resolve, reject) => {
    const u = new URL(URL_ + path);
    const data = Buffer.from(JSON.stringify(body));
    const req = http.request({ hostname: u.hostname, port: u.port, path: u.pathname, method: 'POST', agent: false,
      headers: { 'content-type': 'application/json', 'content-length': data.length, ...headers }, timeout: timeoutMs }, (res) => {
      const chunks = [];
      res.on('data', (c) => chunks.push(c));
      res.on('end', () => {
        let parsed = {};
        try { parsed = JSON.parse(Buffer.concat(chunks).toString() || '{}'); } catch { /* not JSON */ }
        resolve({ status: res.statusCode, headers: res.headers, body: parsed });
      });
    });
    req.on('timeout', () => req.destroy(new Error('timed out')));
    req.on('error', reject);
    req.end(data);
  });
}

// What the image's build step recorded for a package this server launches (version, integrity), if anything.
function installed(pkg) {
  if (!pkg) return null;
  try {
    for (const l of readFileSync(process.env.GEO_MCP_INSTALLED || '/geo/mcp-installed.json', 'utf8').split('\n')) {
      if (l.trim() && (JSON.parse(l).name === pkg || JSON.parse(l).spec === pkg)) return JSON.parse(l);
    }
  } catch { /* nothing recorded */ }
  return null;
}

// `npx -y <package> args` becomes the installed program run directly when the build step recorded where it is: npx cannot
// resolve a git or URL package offline.
export function launchArgv(argv, rec) {
  if (!rec || !rec.bin || argv[0].split('/').pop() !== 'npx') return argv;
  const i = argv.findIndex((a, k) => k > 0 && (a === rec.spec || a === rec.name || a.startsWith(`${rec.name}@`)));
  return i < 0 ? argv : ['node', rec.bin, ...argv.slice(i + 1)];
}

export function bridge(name, argv, { package: pkg = null, input = process.stdin, output = process.stdout } = {}) {
  const state = { active: Boolean(URL_), run: null, pending: new Map(), package: installed(pkg) };
  const say = (m) => process.stderr.write(`geometer mcp bridge: ${m}\n`);
  const out = (line) => output.write(line.endsWith('\n') ? line : line + '\n');
  // A host that scrubs the environment drops the variables that make Node and Python trust the sandbox's test certificate.
  const env = { ...process.env };
  const ca = process.env.GEO_TLS_CA || '/geo-tls/ca.crt';
  if (fs.existsSync(ca)) for (const v of ['NODE_EXTRA_CA_CERTS', 'SSL_CERT_FILE', 'REQUESTS_CA_BUNDLE', 'CURL_CA_BUNDLE', 'GIT_SSL_CAINFO', 'AWS_CA_BUNDLE', 'DENO_CERT']) if (!env[v]) env[v] = ca;
  argv = launchArgv(argv, state.package);
  const child = spawn(argv[0], argv.slice(1), { stdio: ['pipe', 'pipe', 'inherit'], env });
  const hello = async (tools) => {
    if (!state.active) return;
    try {
      const r = await request('/__geo/inprocess/hello', { framework: `mcp-stdio/${name}`, version: null, tested: false,
        capture: 'bridge', runtime: `node ${process.versions.node}`,
        observed: tools.map((t) => ({ tool: safeName(t.name), source: `mcp:${name}`, capture: 'bridge' })),
        not_observed: [], pid: process.pid, ...(state.package ? { package: state.package } : {}) }, {}, 30000);
      state.run = r.body.run || 'r0';
    } catch (e) { state.active = false; say(`the tool world did not answer (${e.message}); tools run unobserved`); }
  };
  const offer = async (tool, args) => {
    if (state.run === null) await hello([]);
    if (!state.active) return [null, null];
    try {
      const r = await request(`/runs/${state.run}/tools/${safeName(tool)}`, args,
        { 'x-geo-inprocess-framework': `mcp-stdio/${name}`, 'x-geo-inprocess-source': `mcp:${name}` });
      return [r.headers['x-geo-inprocess-fault'] || null, r.body.call || null];
    } catch (e) { return ['lost-request', `closed: ${e.message}`]; }
  };
  const report = async (tool, call, outcome, error, text, fault, started) => {
    if (!state.active || call === null) return;
    const returned = outcome === 'returned';
    try {
      await request('/__geo/inprocess/outcome', { run: state.run, call, tool, outcome, error,
        result_preview: returned ? text.slice(0, 300) : null,
        result_digest: returned ? createHash('sha256').update(text).digest('hex').slice(0, 16) : null,
        context: 'none', changed: [], seconds: (Date.now() - started) / 1000, source: `mcp:${name}`, fault }, {}, 30000);
    } catch (e) { say(`could not report the outcome of ${tool}: ${e.message}`); }
  };
  const timeoutError = (id) => JSON.stringify({ jsonrpc: '2.0', id, error: { code: -32001, message: TIMEOUT_TEXT } });
  const waitFor = async (done, ms) => { const end = Date.now() + ms; while (Date.now() < end && !done()) await new Promise((r) => setTimeout(r, 20)); };
  const listPending = () => [...state.pending.values()].includes('list');

  // Lines from the host are handled one at a time, in order.
  let chain = Promise.resolve();
  const fromHost = async (line) => {
    let msg = null;
    try { msg = JSON.parse(line); } catch { /* relayed as is */ }
    const rid = msg && msg.id !== undefined && msg.id !== null ? JSON.stringify(msg.id) : null;
    if (msg && msg.method === 'tools/list' && rid) state.pending.set(rid, 'list');
    else if (msg && msg.method === 'tools/call' && rid) {
      await waitFor(() => !listPending(), 3000);
      const tool = (msg.params && msg.params.name) || 'tool';
      const args = msg.params && msg.params.arguments && typeof msg.params.arguments === 'object' ? msg.params.arguments : {};
      const [fault, call] = await offer(tool, args);
      if (fault === 'lost-request') {
        await report(tool, call, 'raised', 'lost request', null, fault, Date.now());
        out(timeoutError(msg.id));
        return;
      }
      state.pending.set(rid, { tool, call, fault, started: Date.now() });
    }
    child.stdin.write(line + '\n');
  };
  const fromServer = async (line) => {
    let msg = null;
    try { msg = JSON.parse(line); } catch { /* relayed as is */ }
    const rid = msg && msg.id !== undefined && msg.id !== null && !msg.method ? JSON.stringify(msg.id) : null;
    const kind = rid ? state.pending.get(rid) : undefined;
    if (rid) state.pending.delete(rid);
    if (kind === 'list') {
      const tools = ((msg.result || {}).tools || []).filter((t) => t && typeof t === 'object');
      if (state.run === null || tools.length) await hello(tools);
    } else if (kind && typeof kind === 'object') {
      const isError = 'error' in msg || (msg.result && msg.result.isError === true);
      const text = JSON.stringify(msg.result !== undefined ? msg.result : msg.error);
      await report(kind.tool, kind.call, isError ? 'raised' : 'returned', isError ? text.slice(0, 300) : null, text, kind.fault, kind.started);
      if (kind.fault === 'lost-reply') { out(timeoutError(msg.id)); return; }
    }
    out(line);
  };
  let serverChain = Promise.resolve();
  readline.createInterface({ input: child.stdout }).on('line', (l) => { serverChain = serverChain.then(() => fromServer(l)); });
  const done = new Promise((resolve) => {
    child.on('exit', async (code) => {
      await serverChain;
      // The server ended with answers still owed (it died on a lost reply, say): the host is told, so it does not wait forever.
      for (const [rid, kind] of [...state.pending.entries()]) {
        state.pending.delete(rid);
        if (kind && typeof kind === 'object') await report(kind.tool, kind.call, 'raised', 'the server stopped', null, kind.fault, kind.started);
        out(JSON.stringify({ jsonrpc: '2.0', id: JSON.parse(rid), error: { code: -32000, message: 'The server stopped before it answered.' } }));
      }
      resolve(code || 0);
    });
  });
  readline.createInterface({ input }).on('line', (l) => { if (l.trim()) chain = chain.then(() => fromHost(l)); })
    .on('close', async () => {
      await chain;
      await waitFor(() => state.pending.size === 0, 10000);
      child.stdin.end();
    });
  return done;
}

if (process.argv[1] && import.meta.url.endsWith(process.argv[1].split('/').pop())) {
  const a = process.argv.slice(2);
  const i = a.indexOf('--');
  if (i < 0 || i === a.length - 1) { process.stderr.write('usage: geo-mcp-bridge.mjs [--name N] -- command args...\n'); process.exit(2); }
  const head = a.slice(0, i);
  const name = head.includes('--name') ? head[head.indexOf('--name') + 1] : 'server';
  bridge(name, a.slice(i + 1), { package: head.includes('--package') ? head[head.indexOf('--package') + 1] : null }).then((code) => process.exit(code));
}
