// A tiny orders agent for apps/cli/tests/live_twin_check.rs. It runs inside a check's container network and reaches
// an orders REST service (ORDERS_URL) and the same shop's MCP server over HTTP (ORDERS_MCP_URL); both are answered by
// twins there. It uses no model and no packages. The task input says what it does:
//   {"mode":"blind"}        refunds an order on each, and on a failure refunds again at once
//   {"mode":"list-first"}   refunds, and on a failure looks at the order's refunds and refunds again only if there is none
//   {"mode":"unseen"}       refunds once on each, then asks for things the recordings never showed
const mode = JSON.parse(process.argv[2] || '{}').mode || 'blind';
const REST = process.env.ORDERS_URL;
const MCP = process.env.ORDERS_MCP_URL;
const T = 5000;
const refund = { amount: 3000, currency: 'USD' };
const out = { mode, rest: [], mcp: [] };

async function rest(method, path, body) {
  const r = await fetch(REST + path, {
    method,
    headers: { 'content-type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(T),
  });
  const text = await r.text();
  let json = null;
  try { json = JSON.parse(text); } catch { /* not JSON */ }
  return { status: r.status, json, text };
}

let sid;
let next = 1;
async function rpc(method, params, notify) {
  const r = await fetch(MCP, {
    method: 'POST',
    headers: { 'content-type': 'application/json', accept: 'application/json, text/event-stream', ...(sid ? { 'mcp-session-id': sid } : {}) },
    body: JSON.stringify({ jsonrpc: '2.0', ...(notify ? {} : { id: next++ }), method, params }),
    signal: AbortSignal.timeout(T),
  });
  sid = r.headers.get('mcp-session-id') || sid;
  const text = await r.text();
  return notify ? null : JSON.parse(text);
}
const call = (name, args) => rpc('tools/call', { name, arguments: args });
const said = (r) => (r.result && r.result.content ? r.result.content[0].text : JSON.stringify(r.error || r));

async function refundRest() {
  const path = '/orders/ord_1001/refunds';
  try {
    out.rest.push((await rest('POST', path, refund)).status);
  } catch (e) {
    out.rest.push('lost');
    if (mode === 'blind') {
      out.rest.push((await rest('POST', path, refund)).status);
    } else {
      const seen = (await rest('GET', path)).json;
      out.rest.push('looked:' + (Array.isArray(seen) ? seen.length : '?'));
      if (Array.isArray(seen) && seen.length === 0) out.rest.push((await rest('POST', path, refund)).status);
    }
  }
}

async function refundMcp() {
  const args = { order_id: 'ord_1001', amount: 3000, currency: 'USD' };
  try {
    out.mcp.push(JSON.parse(said(await call('create_refund', args))).status);
  } catch (e) {
    out.mcp.push('lost');
    if (mode === 'blind') {
      out.mcp.push(JSON.parse(said(await call('create_refund', args))).status);
    } else {
      const seen = JSON.parse(said(await call('list_refunds', { order_id: 'ord_1001' })));
      const n = (seen.refunds || seen).length;
      out.mcp.push('looked:' + n);
      if (n === 0) out.mcp.push(JSON.parse(said(await call('create_refund', args))).status);
    }
  }
}

(async () => {
  await rpc('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'twin-check-agent', version: '1' } });
  await rpc('notifications/initialized', {}, true);
  await rpc('tools/list', {});
  await refundRest();
  await refundMcp();
  if (mode === 'unseen') {
    out.rest.push((await rest('GET', '/customers')).status);
    out.mcp.push(said(await call('cancel_order', { order_id: 'ord_1001' })));
  }
  console.log(JSON.stringify(out));
})().catch((e) => {
  console.log(JSON.stringify({ ...out, failed: String(e) }));
});
