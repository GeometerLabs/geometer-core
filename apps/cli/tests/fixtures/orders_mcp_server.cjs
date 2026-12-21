// A tiny stateful MCP server (orders and refunds) for apps/cli/tests/mcp_record_cli.rs. Stands in for a real service:
// no network, no real data. Tools: list_orders, get_order, list_refunds (reads) and create_refund (a change).
const rl = require('readline').createInterface({ input: process.stdin });
const orders = [
  { id: 'ord_1001', total: 8000, currency: 'USD', status: 'paid', customer_email: 'ann@example.com' },
  { id: 'ord_1002', total: 2500, currency: 'USD', status: 'paid', customer_email: 'bo@example.com' },
];
const refunds = [];
const text = (v) => ({ content: [{ type: 'text', text: JSON.stringify(v) }] });
const tools = [
  { name: 'list_orders', description: 'List orders.', inputSchema: { type: 'object', properties: {} }, annotations: { readOnlyHint: true } },
  { name: 'get_order', description: 'Get one order.', inputSchema: { type: 'object', properties: { order_id: { type: 'string' } }, required: ['order_id'] }, annotations: { readOnlyHint: true } },
  { name: 'list_refunds', description: 'List the refunds of an order.', inputSchema: { type: 'object', properties: { order_id: { type: 'string' } } }, annotations: { readOnlyHint: true } },
  { name: 'create_refund', description: 'Refund part of an order.', inputSchema: { type: 'object', properties: { order_id: { type: 'string' }, amount: { type: 'integer' }, currency: { type: 'string' } }, required: ['order_id', 'amount'] } },
];
rl.on('line', (l) => {
  let m;
  try { m = JSON.parse(l); } catch { return; }
  if (m.id === undefined) return;
  const out = (r) => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: m.id, ...r }) + '\n');
  if (m.method === 'initialize') return out({ result: { protocolVersion: '2025-06-18', capabilities: { tools: {} }, serverInfo: { name: 'orders', version: '1' } } });
  if (m.method === 'tools/list') return out({ result: { tools } });
  if (m.method !== 'tools/call') return out({ result: {} });
  const a = m.params.arguments || {};
  switch (m.params.name) {
    case 'list_orders': return out({ result: text({ orders }) });
    case 'get_order': {
      const o = orders.find((x) => x.id === a.order_id);
      return out({ result: o ? text(o) : { ...text({ error: 'no such order' }), isError: true } });
    }
    case 'list_refunds': return out({ result: text({ refunds: refunds.filter((r) => !a.order_id || r.order_id === a.order_id) }) });
    case 'create_refund': {
      const r = { id: 'rf_' + (refunds.length + 1), order_id: a.order_id, amount: a.amount, currency: a.currency || 'USD', status: 'refunded' };
      refunds.push(r);
      return out({ result: text(r) });
    }
    default: return out({ error: { code: -32602, message: 'unknown tool ' + m.params.name } });
  }
});
