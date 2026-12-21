// Contract tests of Geometer's in-process hook for the other Node frameworks (real-agents slice 11): the OpenAI Agents
// SDK for JS, LangChain.js, the Claude Agent SDK and Google's ADK. Each defines one consequential tool with the
// framework's own constructor and calls it the way the framework's runner does, in a child process started with
// `node --import geo-node-tools.mjs`; no model is called. Run from a directory whose node_modules has the four packages
// and zod (tools/inprocess_shims.py makes one):  node --test geo-node-tools.frameworks.test.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import { world, runChild, reset, close } from './fake-world.mjs';

const FRAMEWORKS = {
  'openai-agents-js': {
    label: 'openai-agents-js',
    source: `import { tool, RunContext } from '@openai/agents';
import { z } from 'zod';
const t = tool({ name: 'issue_refund', description: 'Refund an order.', parameters: z.object({ orderId: z.string() }), errorFunction: null,
  execute: async ({ orderId }) => { effects.push(orderId); return { refunded: orderId }; } });
const call = () => t.invoke(new RunContext(), JSON.stringify({ orderId: 'o1' }));`,
  },
  langchainjs: {
    label: 'langchainjs',
    source: `import { tool } from '@langchain/core/tools';
import { z } from 'zod';
const t = tool(async ({ orderId }) => { effects.push(orderId); return JSON.stringify({ refunded: orderId }); },
  { name: 'issue_refund', description: 'Refund an order.', schema: z.object({ orderId: z.string() }) });
const call = () => t.invoke({ orderId: 'o1' });`,
  },
  'claude-agent-sdk': {
    label: 'claude-agent-sdk',
    source: `import { tool } from '@anthropic-ai/claude-agent-sdk';
import { z } from 'zod';
const t = tool('issue_refund', 'Refund an order.', { orderId: z.string() },
  async ({ orderId }) => { effects.push(orderId); return { content: [{ type: 'text', text: 'refunded ' + orderId }] }; });
const call = () => t.handler({ orderId: 'o1' }, {});`,
  },
  'google-adk': {
    label: 'google-adk',
    source: `import { FunctionTool } from '@google/adk';
import { z } from 'zod';
const t = new FunctionTool({ name: 'issue_refund', description: 'Refund an order.', parameters: z.object({ orderId: z.string() }),
  execute: async ({ orderId }) => { effects.push(orderId); return { refunded: orderId }; } });
const call = () => t.runAsync({ args: { orderId: 'o1' }, toolContext: {} });`,
  },
};

const program = f => `const effects = [];\n${f.source}
let outcome = 'returned', error = null;
try { await call(); } catch (e) { outcome = 'raised'; error = String(e && e.message || e); }
console.log('RESULT ' + JSON.stringify({ effects, outcome, error }));`;

for (const [name, f] of Object.entries(FRAMEWORKS)) {
  test(`${name}: the tool's call is offered, run and reported`, async () => {
    reset();
    const r = await runChild(`${name}.mjs`, program(f));
    assert.deepEqual(r.effects, ['o1']);
    assert.equal(r.outcome, 'returned', r.error);
    assert.equal(world.hellos.length, 1);
    assert.equal(world.hellos[0].framework, f.label);
    assert.deepEqual(world.hellos[0].observed.map(o => o.tool), ['issue_refund']);
    assert.equal(world.calls.length, 1);
    assert.ok(world.calls[0].path.endsWith('/tools/issue_refund'));
    assert.deepEqual(world.calls[0].args, { orderId: 'o1' });
    assert.equal(world.outcomes[0].outcome, 'returned');
  });

  test(`${name}: a lost request never reaches the tool`, async () => {
    reset();
    world.directives.push('lost-request');
    const r = await runChild(`${name}-lost.mjs`, program(f));
    assert.deepEqual(r.effects, []);
    assert.equal(r.outcome, 'raised');
    assert.match(r.error, /timed out/);
  });

  test(`${name}: a lost reply runs the tool, then reports a timeout`, async () => {
    reset();
    world.directives.push('lost-reply');
    const r = await runChild(`${name}-reply.mjs`, program(f));
    assert.deepEqual(r.effects, ['o1']);
    assert.equal(r.outcome, 'raised');
    assert.match(r.error, /timed out/);
    assert.equal(world.outcomes[0].fault, 'lost-reply');
  });
}

test.after(close);
