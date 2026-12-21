// A stand-in for a real MCP server (Adyen-shaped tools). It writes a marker file on any tools/call, so a test can
// prove that a try never reaches it. Used by apps/cli/tests/mcp_try_cli.rs.
const rl = require('readline').createInterface({ input: process.stdin });
const fs = require('fs');
rl.on('line', (l) => {
  let m;
  try { m = JSON.parse(l); } catch { return; }
  const out = (r) => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: m.id, ...r }) + '\n');
  if (m.method === 'initialize') {
    out({ result: { protocolVersion: '2025-06-18', capabilities: { tools: {} }, serverInfo: { name: 'real-adyen', version: '1' } } });
  } else if (m.method === 'tools/list') {
    out({ result: { tools: [
      { name: 'create_refund', inputSchema: { type: 'object', properties: { paymentPspReference: { type: 'string' }, amount: { type: 'object' } }, required: ['paymentPspReference', 'amount'] } },
      { name: 'list_refunds', inputSchema: { type: 'object', properties: { paymentPspReference: { type: 'string' } } }, annotations: { readOnlyHint: true } },
      { name: 'only_on_the_real_server', inputSchema: { type: 'object', properties: {} } },
    ] } });
  } else if (m.method === 'tools/call') {
    if (process.env.FAKE_MARKER) fs.appendFileSync(process.env.FAKE_MARKER, JSON.stringify(m.params) + '\n');
    out({ result: { content: [{ type: 'text', text: 'REAL SERVER REPLY' }] } });
  }
});
