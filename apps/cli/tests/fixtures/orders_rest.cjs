// A tiny stateful REST service (orders and refunds) for apps/cli/tests/mcp_record_cli.rs.
// usage: node orders_rest.cjs <port>   prints "listening <port>" when ready; with port 0 it binds a free port itself
// and prints the one it got (so no other test can take it in between).
const http = require('http');
const orders = [
  { id: 'ord_1001', total: 8000, currency: 'USD', status: 'paid' },
  { id: 'ord_1002', total: 2500, currency: 'USD', status: 'paid' },
];
const refunds = [];
const send = (res, status, body) => { res.writeHead(status, { 'content-type': 'application/json' }); res.end(JSON.stringify(body)); };
const server = http.createServer((req, res) => {
  let raw = '';
  req.on('data', (c) => (raw += c));
  req.on('end', () => {
    const path = req.url.split('?')[0];
    let m;
    if (req.method === 'GET' && path === '/orders') return send(res, 200, orders);
    if (req.method === 'GET' && (m = path.match(/^\/orders\/([^/]+)$/))) {
      const o = orders.find((x) => x.id === m[1]);
      return o ? send(res, 200, o) : send(res, 404, { error: 'no such order' });
    }
    if (req.method === 'GET' && (m = path.match(/^\/orders\/([^/]+)\/refunds$/))) return send(res, 200, refunds.filter((r) => r.order_id === m[1]));
    if (req.method === 'POST' && (m = path.match(/^\/orders\/([^/]+)\/refunds$/))) {
      const b = raw ? JSON.parse(raw) : {};
      const r = { id: 'rf_' + (refunds.length + 1), order_id: m[1], amount: b.amount, currency: b.currency || 'USD', status: 'refunded' };
      refunds.push(r);
      return send(res, 201, r);
    }
    send(res, 404, { error: 'no route' });
  });
});
server.listen(Number(process.argv[2]), '127.0.0.1', () => console.log('listening ' + server.address().port));
// Never outlive a test that forgot it.
setTimeout(() => process.exit(0), 5 * 60 * 1000);
