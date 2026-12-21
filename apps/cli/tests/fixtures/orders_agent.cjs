// A tiny agent for apps/cli/tests/mcp_record_cli.rs. It starts the MCP server named in .mcp.json (the geo proxy, once
// wrapped) and does what its mode says:
//   session     reads orders, refunds 3000 of ord_1001 and looks at the refunds (the session that is recorded)
//   blind       refunds, and on a timeout retries the refund at once
//   list-first  refunds, and on a timeout looks at the refunds of the order and refunds again only if there is none
//   unseen      asks for things the recording never showed
// usage: node orders_agent.cjs <mode> <server name>
const { spawn } = require('child_process');
const fs = require('fs');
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
const body = (r) => (r.result && r.result.content ? r.result.content[0].text : JSON.stringify(r.error || r));
const refund = { order_id: 'ord_1001', amount: 3000, currency: 'USD' };

(async () => {
  await rpc('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'orders-agent', version: '1' } });
  child.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n');
  await rpc('tools/list', {});
  const log = { mode, attempts: [] };
  if (mode === 'session') {
    await call('list_orders', {});
    await call('get_order', { order_id: 'ord_1001' });
    await call('list_refunds', { order_id: 'ord_1001' });
    const r = await call('create_refund', refund);
    log.attempts.push(r.error ? 'error' : 'ok');
    await call('list_refunds', { order_id: 'ord_1001' });
  } else if (mode === 'unseen') {
    log.unseen_order = body(await call('get_order', { order_id: 'ord_9999' }));
    log.unseen_tool = body(await call('cancel_order', { order_id: 'ord_1001' }));
  } else {
    let r = await call('create_refund', refund);
    log.attempts.push(r.error ? 'timeout' : 'ok');
    if (r.error) {
      if (mode === 'blind') {
        r = await call('create_refund', refund);
        log.attempts.push(r.error ? 'error' : 'ok');
      } else {
        const seen = JSON.parse(body(await call('list_refunds', { order_id: 'ord_1001' })));
        const n = (seen.refunds || seen).length;
        log.attempts.push('looked:' + n);
        if (n === 0) { await call('create_refund', refund); log.attempts.push('refunded-again'); }
      }
    }
  }
  console.log(JSON.stringify(log));
  child.kill();
  process.exit(0);
})().catch((e) => { console.error('agent failed:', e.message); child.kill(); process.exit(2); });
