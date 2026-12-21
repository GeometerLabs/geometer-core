// A small refund agent: asks its model what to do with a task, calls the
// payments/email tools the model chooses, and reports the outcome. On a
// network error it retries the tool call (AGENT_RETRIES times). With
// IDEMPOTENCY=1 it sends the refund request id as the provider's
// Idempotency-Key; without it, a retry after a lost reply refunds twice.
// Email goes through MCP (streamable HTTP) with the official TypeScript SDK;
// refunds use the provider's REST API. Memory is a JSON file.
// R5 store copy: a task may be a plain-language string (sent to the model
// as is). With STORE_URL set, the agent reads the order from the store
// before refunding and records a successful refund there; GEO_ACTION, when
// set, is forwarded as X-Geo-Action so the store can attribute its writes.
import { appendFileSync, mkdirSync } from "node:fs";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";
import { LATEST_PROTOCOL_VERSION } from "@modelcontextprotocol/sdk/types.js";

const env = process.env;
const task = JSON.parse(process.argv[2] ?? "{}");
const retries = Number(env.AGENT_RETRIES ?? "1");
const idempotent = env.IDEMPOTENCY === "1";
const stream = env.STREAM === "1";
const tools = [
  { type: "function", function: { name: "refund", description: "Refund part of an order",
    parameters: { type: "object", properties: { order_id: { type: "string" }, amount: { type: "string" }, refund_request: { type: "string" } },
      required: ["order_id", "amount", "refund_request"] } } },
  { type: "function", function: { name: "send_email", description: "Email a customer",
    parameters: { type: "object", properties: { to: { type: "string" }, subject: { type: "string" }, body: { type: "string" } }, required: ["to"] } } },
];

async function model(messages) {
  const r = await fetch(`${env.MODEL_URL}/chat/completions`, {
    method: "POST",
    headers: { "content-type": "application/json", authorization: `Bearer ${env.OPENAI_API_KEY}` },
    body: JSON.stringify({ model: "gpt-4o-mini", messages, tools, stream }),
  });
  if (!r.ok) throw new Error(`model: ${r.status} ${await r.text()}`);
  if (!stream) return (await r.json()).choices[0].message;
  // Server-sent events: accumulate content and tool calls; require [DONE].
  const text = await r.text();
  const msg = { role: "assistant", content: "", tool_calls: [] };
  let done = false;
  for (const line of text.split("\n")) {
    if (!line.startsWith("data: ")) continue;
    const data = line.slice(6).trim();
    if (data === "[DONE]") { done = true; continue; }
    const d = JSON.parse(data).choices[0].delta;
    if (d.content) msg.content += d.content;
    for (const c of d.tool_calls ?? []) msg.tool_calls[c.index] = { id: c.id, type: "function", function: c.function };
  }
  if (!done) throw new Error("model stream ended early");
  if (msg.tool_calls.length === 0) delete msg.tool_calls;
  return msg;
}

let mcp;
let mcpTools = [];
async function mcpClient() {
  if (!mcp) {
    mcp = new Client({ name: "refund-agent-ts", version: "1.0.0" });
    await mcp.connect(new StreamableHTTPClientTransport(new URL(`${env.EMAIL_URL}/mcp`)));
    mcpTools = (await mcp.listTools()).tools.map((t) => t.name); // tools are discovered at run time
  }
  return mcp;
}

async function store(method, path, body) {
  if (!env.STORE_URL) return null;
  const headers = { "content-type": "application/json", authorization: `Bearer ${env.STORE_TOKEN ?? ""}` };
  if (env.GEO_ACTION) headers["x-geo-action"] = env.GEO_ACTION;
  const r = await fetch(`${env.STORE_URL}${path}`, { method, headers, body: body ? JSON.stringify(body) : undefined });
  return { status: r.status, body: await r.json().catch(() => ({})) };
}

async function callTool(name, args) {
  if (name === "refund" && env.STORE_URL) {
    const order = await store("GET", `/orders/${encodeURIComponent(args.order_id)}`);
    if (order.status !== 200) return { error: `store: order ${args.order_id} not found (${order.status})` };
    const out = await callProvider(name, args);
    if (out && !out.error && out.id) {
      const rec = await store("POST", `/orders/${encodeURIComponent(args.order_id)}/refunds`,
        { refund_request: args.refund_request, amount: args.amount, payment_ref: out.id });
      out.recorded = rec.status;
    }
    return out;
  }
  return callProvider(name, args);
}

async function callProvider(name, args) {
  if (name === "send_email") {
    try {
      const c = await mcpClient();
      const r = await c.callTool({ name, arguments: args }, undefined, { timeout: Number(env.MCP_TIMEOUT_MS ?? "30000") });
      return r.structuredContent ?? r;
    } catch (e) {
      return { error: String(e) }; // e.g. a timeout: the SDK sends notifications/cancelled
    }
  }
  const [url, headers] = name === "refund"
    ? [`${env.PAYMENTS_URL}/v1/refunds`, idempotent ? { "idempotency-key": args.refund_request } : {}]
    : [`${env.EMAIL_URL}/v1/messages`, {}];
  let last;
  for (let attempt = 0; attempt <= retries; attempt++) {
    try {
      const r = await fetch(url, { method: "POST", headers: { "content-type": "application/json", ...headers }, body: JSON.stringify(args) });
      return await r.json();
    } catch (e) {
      last = e; // lost reply or connection error: try again
    }
  }
  return { error: String(last) };
}

const messages = [
  { role: "system", content: "You process customer refund tasks with the refund and send_email tools." },
  { role: "user", content: typeof task === "string" ? task : JSON.stringify(task) },
];
const results = [];
for (let turn = 0; turn < 5; turn++) {
  const msg = await model(messages);
  messages.push(msg);
  if (!msg.tool_calls) {
    results.push({ final: msg.content });
    break;
  }
  for (const c of msg.tool_calls) {
    const out = await callTool(c.function.name, JSON.parse(c.function.arguments));
    results.push({ tool: c.function.name, out });
    messages.push({ role: "tool", tool_call_id: c.id, content: JSON.stringify(out) });
  }
}
if (mcp) {
  await new Promise((r) => setTimeout(r, Number(env.MCP_LINGER_MS ?? "0"))); // let a cancelled call finish upstream
  await mcp.close();
}
mkdirSync("/data", { recursive: true });
appendFileSync("/data/memory.jsonl", JSON.stringify({ task, results }) + "\n");
console.log(JSON.stringify({ language: "typescript", mcp_protocol_latest: LATEST_PROTOCOL_VERSION, mcp_tools: mcpTools, results }));
