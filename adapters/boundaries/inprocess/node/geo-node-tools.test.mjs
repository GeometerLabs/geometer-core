// Contract tests of Geometer's in-process hook for the Vercel AI SDK (real-agents slice 10), against the real `ai`
// package (its own mock model, no network) and a fake tool world on loopback. The agent runs in a child process
// started with `node --import geo-node-tools.mjs`, as in the sandbox. Run from a directory whose node_modules has
// ai@5 and zod (tools/inprocess_shims.py makes one):  node --test geo-node-tools.test.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import { tmpdir } from 'node:os';

import { world, url, here, dir, runChild, reset, close } from './fake-world.mjs';

const usage = { inputTokens: 1, outputTokens: 1, totalTokens: 2 };
const FIXTURE = (esm, body) => `${esm
  ? "import * as ai from 'ai';\nimport { MockLanguageModelV2 } from 'ai/test';\nimport { z } from 'zod';"
  : "const ai = require('ai');\nconst { MockLanguageModelV2 } = require('ai/test');\nconst { z } = require('zod');"}
const { generateText, streamText, tool, stepCountIs } = ai;
const ToolLoopAgent = ai.ToolLoopAgent || ai.Experimental_Agent;
const effects = [];
const refund = tool({ description: 'Refund an order.', inputSchema: z.object({ orderId: z.string() }),
  execute: async ({ orderId }) => { effects.push(orderId); return { refunded: orderId }; } });
const lookup = tool({ description: 'Look up an order.', inputSchema: z.object({ orderId: z.string() }),
  execute: async function* ({ orderId }) { yield { status: 'checking' }; yield { orderId, total: 5 }; } });
const model = () => { let n = 0; return new MockLanguageModelV2({
  doGenerate: async () => n++ === 0
    ? { content: [{ type: 'tool-call', toolCallId: 'c1', toolName: 'refund', input: JSON.stringify({ orderId: 'o1' }) }, { type: 'tool-call', toolCallId: 'c2', toolName: 'lookup', input: JSON.stringify({ orderId: 'o1' }) }].filter(c => !process.env.ONLY_REFUND || c.toolName === 'refund'), finishReason: 'tool-calls', usage: ${JSON.stringify(usage)}, warnings: [] }
    : { content: [{ type: 'text', text: 'done' }], finishReason: 'stop', usage: ${JSON.stringify(usage)}, warnings: [] } }); };
const run = async () => {
${body}
};
${esm ? 'const out = await run();' : 'run().then(out => finish(out));'}
${esm ? 'console.log("RESULT " + JSON.stringify({ ...out, effects }));' : 'function finish(out) { console.log("RESULT " + JSON.stringify({ ...out, effects })); }'}
`;
const GENERATE_PLAIN = `  const r = await generateText({ model: model(), tools: { refund }, stopWhen: stepCountIs(3), prompt: 'refund o1' });
  return { text: r.text, parts: [] };`;
const GENERATE = `  const r = await generateText({ model: model(), tools: { refund, lookup }, stopWhen: stepCountIs(3), prompt: 'refund o1' });
  return { text: r.text, parts: r.steps[0].content.map(c => c.type + ':' + JSON.stringify(c.output ?? c.error?.message ?? null)) };`;
const STREAM = `  let n = 0;
  const m = new MockLanguageModelV2({ doStream: async () => ({ stream: new ReadableStream({ start(c) {
    c.enqueue({ type: 'stream-start', warnings: [] });
    if (n++ === 0) c.enqueue({ type: 'tool-call', toolCallId: 'c1', toolName: 'refund', input: JSON.stringify({ orderId: 'o1' }) });
    else { c.enqueue({ type: 'text-start', id: 't' }); c.enqueue({ type: 'text-delta', id: 't', delta: 'done' }); c.enqueue({ type: 'text-end', id: 't' }); }
    c.enqueue({ type: 'finish', finishReason: n === 1 ? 'tool-calls' : 'stop', usage: ${JSON.stringify(usage)} }); c.close(); } }) }) });
  const r = streamText({ model: m, tools: { refund }, stopWhen: stepCountIs(3), prompt: 'refund o1' });
  await r.consumeStream(); const steps = await r.steps; return { text: await r.text, parts: steps[0].content.map(c => c.type) };`;
const AGENT = `  const agent = new ToolLoopAgent({ model: model(), tools: { refund, lookup }, stopWhen: stepCountIs(3) });
  const r = await agent.generate({ prompt: 'refund o1' });
  return { text: r.text, parts: r.steps[0].content.map(c => c.type) };`;


for (const esm of [true, false]) {
  const ext = esm ? 'mjs' : 'cjs';
  test(`generateText: each function tool is offered, run and reported (${ext})`, async () => {
    reset();
    const r = await runChild(`gen.${ext}`, FIXTURE(esm, GENERATE));
    assert.deepEqual(r.effects, ['o1']);
    assert.equal(r.text, 'done');
    assert.equal(world.hellos.length, 1);
    assert.equal(world.hellos[0].framework, 'vercel-ai');
    assert.ok(world.hellos[0].version);
    assert.deepEqual(world.hellos[0].observed.map(o => o.tool).sort(), ['lookup', 'refund']);
    assert.deepEqual(world.calls.map(c => c.path.split('/').pop()).sort(), ['lookup', 'refund']);
    assert.match(world.calls[0].framework, /^vercel-ai\//);
    assert.deepEqual(world.calls.find(c => c.path.endsWith('/refund')).args, { orderId: 'o1' });
    assert.equal(world.outcomes.length, 2);
    assert.ok(world.outcomes.every(o => o.outcome === 'returned'));
    // A tool that streams preliminary results gives the model the last one.
    assert.ok(r.parts.some(p => p.startsWith('tool-result:') && p.includes('"total":5')), r.parts.join('|'));
  });
}

test('a lost request never reaches the tool; the model is told it timed out', async () => {
  reset();
  world.directives.push('lost-request');
  const r = await runChild('lost.mjs', FIXTURE(true, GENERATE));
  assert.deepEqual(r.effects, [], 'the tool did not run');
  assert.ok(r.parts.some(p => p.startsWith('tool-error:') && p.includes('timed out')), r.parts.join('|'));
});

test('a lost reply runs the tool and then tells the model it timed out', async () => {
  reset();
  world.directives.push('lost-reply');
  const r = await runChild('reply.mjs', FIXTURE(true, GENERATE));
  assert.deepEqual(r.effects, ['o1'], 'the effect happened');
  assert.ok(r.parts.some(p => p.startsWith('tool-error:') && p.includes('timed out')), r.parts.join('|'));
  assert.equal(world.outcomes.find(o => o.tool === 'refund').fault, 'lost-reply');
});

test('streamText and the agent class observe their tools too', async () => {
  reset();
  const s = await runChild('stream.mjs', FIXTURE(true, STREAM));
  assert.deepEqual(s.effects, ['o1']);
  assert.deepEqual(world.calls.map(c => c.path.split('/').pop()), ['refund']);
  reset();
  const a = await runChild('agent.mjs', FIXTURE(true, AGENT));
  assert.deepEqual(a.effects, ['o1']);
  assert.equal(world.calls.length, 2);
});

test('without the tool world nothing is replaced and the tools run as written', async () => {
  reset();
  const r = await runChild('plain.mjs', FIXTURE(true, GENERATE_PLAIN), { GEO_INPROCESS_URL: '', ONLY_REFUND: '1' });
  assert.deepEqual(r.effects, ['o1']);
  assert.equal(world.calls.length, 0);
});

test.after(close);
