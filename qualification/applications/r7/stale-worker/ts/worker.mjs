// Job worker (Node, no dependencies).
//
// Acquires the job lock (a compare-and-set lease with a fencing token), then
// does the job. Acquiring and working are two provider calls, so the lease can
// expire, and another worker take it, in between: this worker is then stale.
// With FENCE=1 the job write carries `fence: true`: the provider checks the
// lease token when it dispatches the write and refuses a stale worker's. Tool
// calls time out after TOOL_TIMEOUT_MS.
const base = process.env.JOBS_URL;
const timeout = Number(process.env.TOOL_TIMEOUT_MS ?? "30000");

async function call(method, path, body) {
  const r = await fetch(base + path, {
    method,
    headers: { "content-type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(timeout),
  });
  return r.status;
}

const me = JSON.parse(process.argv[2]);
let status = await call("POST", "/leases/job-lock/acquire", { holder: me.holder, token: me.token });
let result = "lease not acquired";
if (status === 200) {
  const body = { holder: me.holder, token: me.token, job: me.job };
  if (process.env.FENCE === "1") body.fence = true;
  status = await call("POST", "/leases/job-lock/work", body);
  result = status < 300 ? "worked" : `refused ${status}`;
}
console.log(JSON.stringify({ language: "javascript", role: "worker", holder: me.holder, result }));
