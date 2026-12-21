// Contract tests of Geometer's in-process hook for Mastra (ADR-0042), against a fake tool world on loopback
// and the real @mastra/core (Tool, Agent, Mastra; no model is called). Run from a directory whose
// node_modules has @mastra/core and zod (tools/inprocess_shims.py makes one):
//   node --test geo-inprocess.test.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import http from 'node:http';
import { createRequire } from 'node:module';
import { pathToFileURL } from 'node:url';

const world = { calls: [], outcomes: [], hellos: [], directives: [] };
const server = http.createServer((req, res) => {
  const chunks = [];
  req.on('data', c => chunks.push(c));
  req.on('end', () => {
    const body = JSON.parse(Buffer.concat(chunks).toString() || '{}');
    const send = (v, headers = {}) => {
      res.writeHead(200, { 'content-type': 'application/json', ...headers });
      res.end(JSON.stringify(v));
    };
    if (req.url === '/__geo/inprocess/hello') {
      world.hellos.push(body);
      return send({ run: `r${world.hellos.length}` });
    }
    if (req.url === '/__geo/inprocess/outcome') {
      world.outcomes.push(body);
      return send({ ok: true });
    }
    if (req.url.startsWith('/runs/')) {
      const fault = world.directives.shift() || null;
      world.calls.push({ path: req.url, args: body, source: req.headers['x-geo-inprocess-source'], id: req.headers['x-geo-inprocess-tool-id'], framework: req.headers['x-geo-inprocess-framework'], fault });
      return send({ geometer_inprocess: fault === 'lost-request' ? 'fail_before' : 'run', call: `c${world.calls.length}` }, fault ? { 'x-geo-inprocess-fault': fault } : {});
    }
    res.writeHead(404);
    res.end('{}');
  });
});
await new Promise(r => server.listen(0, '127.0.0.1', r));
process.env.GEO_INPROCESS_URL = `http://127.0.0.1:${server.address().port}`;

const require = createRequire(process.cwd() + '/');
const load = m => import(pathToFileURL(require.resolve(m)).href);
const { createTool } = await load('@mastra/core/tools');
const { Agent } = await load('@mastra/core/agent');
const { Mastra } = await load('@mastra/core/mastra');
const { z } = await load('zod');
const geo = await import(new URL('./geo-inprocess.mjs', import.meta.url).href);

const refunds = [];
const issueRefund = createTool({
  id: 'issue-refund',
  description: 'Refund an order.',
  inputSchema: z.object({ orderId: z.string(), amount: z.number() }),
  execute: async input => {
    refunds.push(input);
    return { refunded: input.orderId };
  },
});
const lookup = createTool({
  id: 'lookup-order',
  description: 'Look up an order.',
  inputSchema: z.object({ orderId: z.string() }),
  execute: async ({ orderId }) => ({ orderId, status: 'paid' }),
});
const helper = new Agent({ id: 'helper', name: 'Helper', instructions: 'help', model: 'openai/gpt-4o-mini', tools: { lookup_order: lookup } });
const support = new Agent({ id: 'support', name: 'Support', instructions: 'help', model: 'openai/gpt-4o-mini', tools: { issue_refund: issueRefund }, agents: { helper } });
const mastra = new Mastra({ agents: { support } });

test('the tools of every agent and delegate are wrapped and the process registers', async () => {
  const s = await geo.observeMastra(mastra, { 'issue-refund': 'src/tools/refund.ts:12' });
  assert.equal(s.active, true, s.reason);
  assert.equal(s.run, 'r1');
  const h = world.hellos[0];
  assert.equal(h.framework, 'mastra');
  assert.equal(h.version, require('@mastra/core/package.json').version);
  assert.deepEqual(h.observed.map(o => o.tool).sort(), ['issue_refund', 'lookup_order']);
  assert.equal(h.observed.find(o => o.tool === 'issue_refund').source, 'src/tools/refund.ts:12');
  // Wrapping twice changes nothing.
  await geo.observeMastra(mastra, {});
  assert.equal(Object.keys(geo.state.observed).length, 2);
});

test('a call is offered, then runs, and its outcome is reported with an unknown effect', async () => {
  world.calls.length = 0;
  world.outcomes.length = 0;
  const out = await issueRefund.execute({ orderId: 'o1', amount: 5 }, {});
  assert.deepEqual(out, { refunded: 'o1' });
  assert.equal(world.calls.length, 1);
  assert.match(world.calls[0].path, /^\/runs\/r\d+\/tools\/issue_refund$/);
  assert.deepEqual(world.calls[0].args, { orderId: 'o1', amount: 5 });
  assert.equal(world.calls[0].id, 'issue-refund');
  assert.match(world.calls[0].framework, /^mastra\//);
  const o = world.outcomes[0];
  assert.equal(o.outcome, 'returned');
  assert.equal(o.context, 'none', 'Mastra hands tools no state to compare: the effect is not observed');
  assert.equal(o.result_preview, JSON.stringify({ refunded: 'o1' }));
});

test('a lost reply runs the tool, then fails as a timeout; a lost request fails before it runs', async () => {
  refunds.length = 0;
  world.outcomes.length = 0;
  world.directives.push('lost-reply');
  await assert.rejects(issueRefund.execute({ orderId: 'o2', amount: 1 }, {}), /timed out\. Please try again/);
  assert.equal(refunds.length, 1, 'the effect happened before the reply was lost');
  assert.equal(world.outcomes[0].fault, 'lost-reply');
  world.directives.push('lost-request');
  await assert.rejects(issueRefund.execute({ orderId: 'o3', amount: 1 }, {}), /timed out/);
  assert.equal(refunds.length, 1, 'nothing ran');
  assert.equal(world.outcomes.length, 1);
});

test('calls run one at a time while observed', async () => {
  world.calls.length = 0;
  world.outcomes.length = 0;
  await Promise.all([lookup.execute({ orderId: 'a' }, {}), lookup.execute({ orderId: 'b' }, {})]);
  assert.equal(world.calls.length, 2);
  assert.equal(world.outcomes.length, 2);
});

test('three tools called together all complete, in the order the model asked, each making its own requests', async () => {
  // Regression (G-D): an agent with get_sample, run_step and discard_sample called in this order once looked as if
  // the third call never finished its requests. The hook held none of it back: every call is offered, runs, and is
  // reported, however many requests the tool makes in between. (The cause was the search's depth bound counting the
  // lookups, see geo-search.)
  const lab = [];
  const step = name => async ({ sample_id }) => {
    lab.push(`${name}:lookup:${sample_id}`); // the tool's own lookup
    await new Promise(r => setTimeout(r, 5));
    lab.push(`${name}:effect:${sample_id}`); // and its effect
    return { ok: name };
  };
  const tools = ['get_sample', 'run_step', 'discard_sample'].map(id =>
    createTool({ id, description: id, inputSchema: z.object({ sample_id: z.string() }), execute: step(id) }));
  const agent = new Agent({ id: 'lab', name: 'Lab', instructions: 'x', model: 'openai/gpt-4o-mini',
    tools: { get_sample: tools[0], run_step: tools[1], discard_sample: tools[2] } });
  const labMastra = new Mastra({ agents: { lab: agent } });
  await geo.observeMastra(labMastra, {});
  world.calls.length = 0;
  world.outcomes.length = 0;
  // A model reply with three tool calls: the framework starts all three at once.
  const results = await Promise.all(tools.map(t => t.execute({ sample_id: 's-1' }, {})));
  assert.deepEqual(results, [{ ok: 'get_sample' }, { ok: 'run_step' }, { ok: 'discard_sample' }]);
  assert.deepEqual(world.calls.map(c => c.path.split('/').pop()), ['get_sample', 'run_step', 'discard_sample']);
  assert.deepEqual(world.outcomes.map(o => [o.tool, o.outcome]), [['get_sample', 'returned'], ['run_step', 'returned'], ['discard_sample', 'returned']]);
  assert.deepEqual(lab, [
    'get_sample:lookup:s-1', 'get_sample:effect:s-1', 'run_step:lookup:s-1', 'run_step:effect:s-1',
    'discard_sample:lookup:s-1', 'discard_sample:effect:s-1',
  ]);
});

test('a tool without execute is reported as not observed', () => {
  const r = geo.wrapTool('web_search', { type: 'provider-defined', id: 'openai.web_search' });
  assert.match(r.why, /provider/);
});

test.after(() => server.close());
