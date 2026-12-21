// A fake tool world on loopback and a runner for a child node process started with the hook preloaded (shared by the
// contract tests). The child is asynchronous: the world answers on this process's event loop while it runs.
import http from 'node:http';
import { execFile } from 'node:child_process';
import { writeFileSync, mkdtempSync, rmSync } from 'node:fs';
import path from 'node:path';

export const world = { calls: [], outcomes: [], hellos: [], directives: [] };
const server = http.createServer((req, res) => {
  const chunks = [];
  req.on('data', c => chunks.push(c));
  req.on('end', async () => {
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
      world.calls.push({ path: req.url, args: body, framework: req.headers['x-geo-inprocess-framework'], fault });
      return send({ geometer_inprocess: fault === 'lost-request' ? 'fail_before' : 'run', call: `c${world.calls.length}` }, fault ? { 'x-geo-inprocess-fault': fault } : {});
    }
    res.writeHead(404);
    res.end('{}');
  });
});
await new Promise(r => server.listen(0, '127.0.0.1', r));
export const url = `http://127.0.0.1:${server.address().port}`;
export const here = path.dirname(new URL(import.meta.url).pathname);
export const dir = mkdtempSync(path.join(process.cwd(), '.vtest-'));

// Asynchronous: the fake tool world answers on this process's event loop while the child runs.
export function runChild(file, source, env = {}) {
  const f = path.join(dir, file);
  writeFileSync(f, source);
  return new Promise((resolve, reject) => {
    execFile(process.execPath, ['--import', path.join(here, 'geo-node-tools.mjs'), f],
      { cwd: dir, timeout: 30000, env: { ...process.env, GEO_INPROCESS_URL: url, ...env } }, (err, stdout, stderr) => {
        const m = /RESULT (.*)/.exec(stdout);
        if (!m) return reject(new Error(`no result: ${stdout}\n${stderr}`));
        resolve(JSON.parse(m[1]));
      });
  });
}
export const reset = () => { world.calls.length = 0; world.outcomes.length = 0; world.hellos.length = 0; world.directives.length = 0; };
export const close = () => { server.close(); rmSync(dir, { recursive: true, force: true }); };
