// Each client calls GET https://api.github.com/repos/acme/shop and prints one JSON line.
import https from "node:https";
import http2 from "node:http2";
import { Octokit } from "@octokit/rest";

const URL_ = "https://api.github.com/repos/acme/shop";
const out = (o) => console.log(JSON.stringify(o));
const only = process.argv[2];
const clients = {
  async fetch() {
    const r = await fetch(URL_);
    return { status: r.status, body: (await r.text()).slice(0, 60) };
  },
  async https_module() {
    return await new Promise((res, rej) => {
      https.get(URL_, { headers: { "user-agent": "t" } }, (r) => {
        let b = ""; r.on("data", (c) => (b += c)); r.on("end", () => res({ status: r.statusCode, body: b.slice(0, 60) }));
      }).on("error", rej);
    });
  },
  async octokit() {
    // The library default endpoint: no baseUrl.
    const o = new Octokit({ auth: "ghs_test_not_a_token" });
    const r = await o.rest.repos.get({ owner: "acme", repo: "shop" });
    return { status: r.status, body: JSON.stringify(r.data).slice(0, 60) };
  },
  async pinned_fingerprint() {
    // Certificate pinning: only a fixed fingerprint is accepted (it is not this environment's).
    return await new Promise((res, rej) => {
      https.get(URL_, { checkServerIdentity: (_h, cert) => (cert.fingerprint256 === "00:11" ? undefined : new Error("pin mismatch")) }, (r) => { r.resume(); res({ status: r.statusCode }); }).on("error", rej);
    });
  },
  async http2_only() {
    return await new Promise((res, rej) => {
      const c = http2.connect("https://api.github.com");
      c.on("error", rej);
      const q = c.request({ ":path": "/repos/acme/shop" });
      q.on("response", (h) => { c.close(); res({ status: h[":status"] }); });
      q.on("error", rej);
      q.end();
    });
  },
  async unknown_host() {
    const r = await fetch("https://evil.example/");
    return { status: r.status };
  },
};
for (const [name, f] of Object.entries(clients)) {
  if (only && only !== name) continue;
  try { out({ client: "node:" + name, ok: true, ...(await f()) }); }
  catch (e) { out({ client: "node:" + name, ok: false, error: String(e.cause?.code ?? e.code ?? e.message) }); }
}
process.exit(0);
