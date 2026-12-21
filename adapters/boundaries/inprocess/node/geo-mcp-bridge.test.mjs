// Contract tests of the Node stdio MCP bridge against a fake tool world and a tiny stdio MCP server.
// Run: node --test geo-mcp-bridge.test.mjs
import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import http from 'node:http';
import { mkdtempSync, writeFileSync, existsSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { launchArgv } from './geo-mcp-bridge.mjs';

const HERE = dirname(fileURLToPath(import.meta.url));
const SERVER = `
const rl = require('readline').createInterface({ input: process.stdin });
rl.on('line', (l) => { const m = JSON.parse(l); if (m.id === undefined) return;
  let r = {};
  if (m.method === 'initialize') r = { protocolVersion: '2024-11-05', capabilities: { tools: {} }, serverInfo: { name: 'tiny', version: '1' } };
  if (m.method === 'tools/list') r = { tools: [{ name: 'issue_refund', inputSchema: { type: 'object' } }] };
  if (m.method === 'tools/call') { require('fs').appendFileSync(process.argv[2], JSON.stringify(m.params) + '\\n'); r = { content: [{ type: 'text', text: 'ok' }], isError: false }; }
  console.log(JSON.stringify({ jsonrpc: '2.0', id: m.id, result: r })); });
`;
const world = { calls: [], outcomes: [], hellos: [], directives: [] };
let httpd, port, dir, log;
before(async () => {
  httpd = http.createServer((req, res) => {
    const chunks = [];
    req.on('data', (c) => chunks.push(c));
    req.on('end', () => {
      const body = JSON.parse(Buffer.concat(chunks).toString() || '{}');
      const send = (v, h = {}) => { const b = JSON.stringify(v); res.writeHead(200, { 'content-type': 'application/json', 'content-length': Buffer.byteLength(b), ...h }); res.end(b); };
      if (req.url === '/__geo/inprocess/hello') { world.hellos.push(body); return send({ run: `r${world.hellos.length}` }); }
      if (req.url === '/__geo/inprocess/outcome') { world.outcomes.push(body); return send({ ok: true }); }
      const fault = world.directives.shift() || null;
      world.calls.push({ path: req.url, args: body, fault });
      send({ geometer_inprocess: 'run', call: `c${world.calls.length}` }, fault ? { 'x-geo-inprocess-fault': fault } : {});
    });
  });
  await new Promise((r) => httpd.listen(0, '127.0.0.1', r));
  port = httpd.address().port;
  dir = mkdtempSync(join(tmpdir(), 'geo-bridge-'));
  writeFileSync(join(dir, 'server.cjs'), SERVER);
  log = join(dir, 'calls.log');
});
after(() => { httpd.close(); rmSync(dir, { recursive: true, force: true }); });

const rpc = (id, method, params = {}) => JSON.stringify({ jsonrpc: '2.0', id, method, params });
const reached = () => (existsSync(log) ? readFileSync(log, 'utf8').trim().split('\n').filter(Boolean).map((l) => JSON.parse(l)) : []);
const reset = () => { world.calls = []; world.outcomes = []; world.hellos = []; world.directives = []; rmSync(log, { force: true }); };
function run(lines, url = true, pkg = null) {
  const env = { ...process.env };
  if (pkg) { writeFileSync(join(dir, 'installed.json'), JSON.stringify({ manager: 'npm', name: pkg, version: '1.2.3', integrity: 'sha512-abc' }) + '\n'); env.GEO_MCP_INSTALLED = join(dir, 'installed.json'); }
  delete env.GEO_INPROCESS_URL;
  if (url) env.GEO_INPROCESS_URL = `http://127.0.0.1:${port}`;
  // The fake world is in this process, so the bridge runs asynchronously.
  return new Promise((resolve) => {
    import('node:child_process').then(({ spawn }) => {
      const p = spawn(process.execPath, [join(HERE, 'geo-mcp-bridge.mjs'), '--name', 'tiny', ...(pkg ? ['--package', pkg] : []), '--', process.execPath, join(dir, 'server.cjs'), log], { env });
      let out = '';
      p.stdout.on('data', (d) => { out += d; });
      p.on('close', () => resolve(out.split('\n').filter(Boolean).map((l) => JSON.parse(l))));
      p.stdin.end(lines.join('\n') + '\n');
    });
  });
}

test('lists are registered; calls are offered then reported in order', async () => {
  reset();
  const out = await run([rpc(1, 'initialize'), rpc(2, 'tools/list'), rpc(3, 'tools/call', { name: 'issue_refund', arguments: { order_id: 'o1' } })]);
  assert.deepEqual(out.map((m) => m.id), [1, 2, 3]);
  assert.equal(out[2].result.content[0].text, 'ok');
  assert.equal(world.hellos[0].observed[0].tool, 'issue_refund');
  assert.equal(world.calls[0].path, '/runs/r1/tools/issue_refund');
  assert.deepEqual(world.calls[0].args, { order_id: 'o1' });
  assert.equal(world.outcomes[0].outcome, 'returned');
  assert.deepEqual(reached()[0].arguments, { order_id: 'o1' });
});

test('a lost request never reaches the server', async () => {
  reset();
  world.directives = ['lost-request'];
  const out = await run([rpc(1, 'initialize'), rpc(2, 'tools/list'), rpc(3, 'tools/call', { name: 'issue_refund', arguments: {} })]);
  assert.equal(out[2].error.message, 'The request timed out. Please try again.');
  assert.equal(reached().length, 0);
  assert.equal(world.outcomes[0].fault, 'lost-request');
});

test('a lost reply runs the call and withholds the answer', async () => {
  reset();
  world.directives = ['lost-reply'];
  const out = await run([rpc(1, 'initialize'), rpc(2, 'tools/list'), rpc(3, 'tools/call', { name: 'issue_refund', arguments: { order_id: 'o2' } })]);
  assert.equal(reached().length, 1);
  assert.ok(out[2].error && !out[2].result);
  assert.equal(world.outcomes[0].fault, 'lost-reply');
});

test('without a tool world it only relays', async () => {
  reset();
  const out = await run([rpc(1, 'initialize'), rpc(2, 'tools/list'), rpc(3, 'tools/call', { name: 'issue_refund', arguments: {} })], false);
  assert.deepEqual(out.map((m) => m.id), [1, 2, 3]);
  assert.equal(world.calls.length, 0);
  assert.equal(reached().length, 1);
});

test('an installed package\'s version and hash are reported with the run', async () => {
  reset();
  await run([rpc(1, 'initialize'), rpc(2, 'tools/list')], true, 'tiny-mcp');
  assert.equal(world.hellos[0].package.version, '1.2.3');
  assert.equal(world.hellos[0].package.integrity, 'sha512-abc');
});

test('a scrubbed environment still finds the tool world in the baked file', async () => {
  reset();
  const cfg = join(dir, 'bridge.json');
  writeFileSync(cfg, JSON.stringify({ url: `http://127.0.0.1:${port}` }));
  await new Promise((resolve) => {
    import('node:child_process').then(({ spawn }) => {
      const env = { ...process.env, GEO_MCP_BRIDGE_CONFIG: cfg };
      delete env.GEO_INPROCESS_URL;
      const p = spawn(process.execPath, [join(HERE, 'geo-mcp-bridge.mjs'), '--name', 'tiny', '--', process.execPath, join(dir, 'server.cjs'), log], { env });
      p.on('close', resolve);
      p.stdin.end([rpc(1, 'initialize'), rpc(2, 'tools/list')].join('\n') + '\n');
    });
  });
  assert.equal(world.hellos[0].framework, 'mcp-stdio/tiny');
});

test('a server that dies on a call does not leave the host waiting', async () => {
  reset();
  writeFileSync(join(dir, 'dying.cjs'), SERVER.replace("require('fs').appendFileSync(process.argv[2], JSON.stringify(m.params) + '\\n');", 'process.exit(3);'));
  const out = await new Promise((resolve) => {
    import('node:child_process').then(({ spawn }) => {
      const p = spawn(process.execPath, [join(HERE, 'geo-mcp-bridge.mjs'), '--name', 'tiny', '--', process.execPath, join(dir, 'dying.cjs'), log],
        { env: { ...process.env, GEO_INPROCESS_URL: `http://127.0.0.1:${port}` } });
      let o = '';
      p.stdout.on('data', (d) => { o += d; });
      p.on('close', () => resolve(o.split('\n').filter(Boolean).map((l) => JSON.parse(l))));
      p.stdin.write([rpc(1, 'initialize'), rpc(2, 'tools/list'), rpc(3, 'tools/call', { name: 'issue_refund', arguments: {} })].join('\n') + '\n');
    });
  });
  assert.deepEqual(out.map((m) => m.id), [1, 2, 3]);
  assert.equal(out[2].error.message, 'The server stopped before it answered.');
  assert.equal(world.outcomes[0].outcome, 'raised');
});

test('an installed package is run directly, found by name or git spec', () => {
  const rec = { name: 'mcp-thing', spec: 'github:o/mcp-thing#abc1234', bin: '/n/mcp-thing/i.js' };
  assert.deepEqual(launchArgv(['npx', '-y', 'github:o/mcp-thing#abc1234', '--x'], rec), ['node', '/n/mcp-thing/i.js', '--x']);
  assert.deepEqual(launchArgv(['npx', '-y', 'mcp-thing@1.0.0', 'a'], rec), ['node', '/n/mcp-thing/i.js', 'a']);
  assert.deepEqual(launchArgv(['node', 's.js'], rec), ['node', 's.js']);
  assert.deepEqual(launchArgv(['npx', 'other'], rec), ['npx', 'other']);
});
