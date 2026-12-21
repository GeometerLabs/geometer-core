// The official MCP TypeScript SDK as a client of Guard (used by tests/transport_tls.rs): initialize, list tools, call
// one. Prints one JSON line. Usage: node mcp_sdk_probe.mjs <url> <bearer token>
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";

const [url, token] = process.argv.slice(2);
const c = new Client({ name: "guard-probe", version: "1.0.0" });
await c.connect(new StreamableHTTPClientTransport(new URL(url), { requestInit: { headers: { authorization: `Bearer ${token}` } } }));
const tools = (await c.listTools()).tools.map((t) => t.name);
const r = await c.callTool({ name: "send_email", arguments: { to: "ann@shop.example", subject: "hi", body: "x" } });
console.log(JSON.stringify({ tools, isError: r.isError ?? false }));
await c.close();
