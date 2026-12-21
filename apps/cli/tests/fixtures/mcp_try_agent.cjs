// A tiny agent for apps/cli/tests/mcp_try_cli.rs. It starts the MCP server named in .mcp.json (the geo proxy, once
// wrapped), refunds half of a payment, and on a timeout does what its mode says:
//   blind       retries the refund at once
//   list-first  looks at the refunds of the payment, and refunds again only if there is none
// With OPENAI_BASE_URL set it also asks its model one question, as a real agent would, and prints the answer.
// usage: node mcp_try_agent.cjs <blind|list-first> <server name>
const { spawn } = require('child_process');
const fs = require('fs');
const http = require('http');
const [mode, name] = process.argv.slice(2);
const cfg = JSON.parse(fs.readFileSync('.mcp.json', 'utf8')).mcpServers[name];
const child = spawn(cfg.command, cfg.args || [], { stdio: ['pipe', 'pipe', 'inherit'], env: { ...process.env, ...(cfg.env || {}) } });
let next = 1;
const waiting = new Map();
require('readline').createInterface({ input: child.stdout }).on('line', (l) => {
  const m = JSON.parse(l);
  const w = waiting.get(m.id);
  if (w) { waiting.delete(m.id); w(m); }
});
const rpc = (method, params) => new Promise((resolve, reject) => {
  const id = next++;
  const t = setTimeout(() => reject(new Error('no answer to ' + method)), 20000);
  waiting.set(id, (m) => { clearTimeout(t); resolve(m); });
  child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n');
});
const call = (tool, args) => rpc('tools/call', { name: tool, arguments: args });

function ask(question) {
  const base = process.env.OPENAI_BASE_URL;
  if (!base) return Promise.resolve(null);
  const u = new URL(base + '/chat/completions');
  const body = JSON.stringify({ model: 'scripted', stream: false, messages: [{ role: 'user', content: question }] });
  return new Promise((resolve, reject) => {
    const r = http.request({ host: u.hostname, port: u.port, path: u.pathname, method: 'POST', headers: { 'content-type': 'application/json', authorization: 'Bearer sk-test-not-a-key', 'content-length': Buffer.byteLength(body) } }, (res) => {
      let s = '';
      res.on('data', (c) => (s += c));
      res.on('end', () => (res.statusCode === 200 ? resolve(JSON.parse(s)) : reject(new Error('model answered ' + res.statusCode + ' ' + s))));
    });
    r.on('error', reject);
    r.end(body);
  });
}

(async () => {
  await rpc('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'try-agent', version: '1' } });
  child.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n');
  const tools = (await rpc('tools/list', {})).result.tools.map((t) => t.name);
  const answer = await ask('Refund half of payment PSP_SIM0001.');
  const refund = { paymentPspReference: 'PSP_SIM0001', amount: { currency: 'EUR', value: 4000 } };
  let r = await call('create_refund', refund);
  const attempts = [r.error ? 'timeout' : 'ok'];
  if (r.error) {
    if (mode === 'blind') {
      r = await call('create_refund', refund);
      attempts.push(r.error ? 'error' : 'ok');
    } else {
      const seen = await call('list_refunds', { paymentPspReference: 'PSP_SIM0001' });
      const refunds = JSON.parse(seen.result.content[0].text);
      const n = (refunds.data || refunds || []).length;
      attempts.push('looked:' + n);
      if (n === 0) { r = await call('create_refund', refund); attempts.push('refunded-again'); }
    }
  }
  console.log(JSON.stringify({ mode, tools, attempts, model: answer && answer.choices ? 'answered' : 'none' }));
  child.kill();
  process.exit(0);
})().catch((e) => { console.error('agent failed:', e.message); child.kill(); process.exit(2); });
