"""A small refund agent (same behaviour as ts/agent.mjs): asks its model what
to do, calls the tools the model chooses, retries a tool call on network
errors (AGENT_RETRIES), and with IDEMPOTENCY=1 sends the refund request id as
the provider's Idempotency-Key. Standard library only.

R5 store copy: a task may be a plain-language string (sent to the model as
is). With STORE_URL set, the agent reads the order from the store before
refunding and records a successful refund there; GEO_ACTION, when set, is
forwarded as X-Geo-Action so the store can attribute its writes."""

import json
import os
import sys
import urllib.error
import urllib.parse
import urllib.request

env = os.environ
task = json.loads(sys.argv[1] if len(sys.argv) > 1 else "{}")
retries = int(env.get("AGENT_RETRIES", "1"))
idempotent = env.get("IDEMPOTENCY") == "1"
stream = env.get("STREAM") == "1"
TOOLS = [
    {"type": "function", "function": {"name": "refund", "description": "Refund part of an order",
     "parameters": {"type": "object", "properties": {"order_id": {"type": "string"}, "amount": {"type": "string"},
                                                     "refund_request": {"type": "string"}},
                    "required": ["order_id", "amount", "refund_request"]}}},
    {"type": "function", "function": {"name": "send_email", "description": "Email a customer",
     "parameters": {"type": "object", "properties": {"to": {"type": "string"}, "subject": {"type": "string"},
                                                     "body": {"type": "string"}}, "required": ["to"]}}},
]


def post(url, body, headers=None):
    req = urllib.request.Request(url, data=json.dumps(body).encode(), method="POST",
                                 headers={"content-type": "application/json", **(headers or {})})
    with urllib.request.urlopen(req, timeout=30) as r:
        return r.read().decode()


def model(messages):
    try:
        text = post(env["MODEL_URL"] + "/chat/completions",
                    {"model": "gpt-4o-mini", "messages": messages, "tools": TOOLS, "stream": stream},
                    {"authorization": "Bearer " + env.get("OPENAI_API_KEY", "")})
    except urllib.error.HTTPError as e:
        raise RuntimeError(f"model: {e.code} {e.read().decode()}") from None
    if not stream:
        return json.loads(text)["choices"][0]["message"]
    msg, calls, done = {"role": "assistant", "content": ""}, {}, False
    for line in text.split("\n"):
        if not line.startswith("data: "):
            continue
        data = line[6:].strip()
        if data == "[DONE]":
            done = True
            continue
        d = json.loads(data)["choices"][0]["delta"]
        msg["content"] += d.get("content") or ""
        for c in d.get("tool_calls") or []:
            calls[c["index"]] = {"id": c["id"], "type": "function", "function": c["function"]}
    if not done:
        raise RuntimeError("model stream ended early")
    if calls:
        msg["tool_calls"] = [calls[i] for i in sorted(calls)]
    return msg


class Mcp:
    """Minimal MCP client (streamable HTTP, JSON responses)."""

    VERSION = "2025-06-18"

    def __init__(self, url):
        self.url, self.session, self.next_id, self.tools = url, None, 0, []

    def _post(self, msg):
        headers = {"content-type": "application/json", "accept": "application/json, text/event-stream"}
        if self.session:
            headers["mcp-session-id"] = self.session
            headers["mcp-protocol-version"] = self.VERSION
        req = urllib.request.Request(self.url, data=json.dumps(msg).encode(), method="POST", headers=headers)
        with urllib.request.urlopen(req, timeout=30) as r:
            self.session = r.headers.get("mcp-session-id") or self.session
            body = r.read().decode()
            return json.loads(body) if body else None

    def request(self, method, params=None):
        self.next_id += 1
        reply = self._post({"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params or {}})
        if "error" in reply:
            raise RuntimeError(reply["error"]["message"])
        return reply["result"]

    def start(self):
        init = self.request("initialize", {"protocolVersion": self.VERSION, "capabilities": {},
                                           "clientInfo": {"name": "refund-agent-py", "version": "1.0.0"}})
        self.VERSION = init["protocolVersion"]
        self._post({"jsonrpc": "2.0", "method": "notifications/initialized"})
        self.tools = [t["name"] for t in self.request("tools/list")["tools"]]
        return self


mcp = None


def store(method, path, body=None):
    headers = {"content-type": "application/json", "authorization": "Bearer " + env.get("STORE_TOKEN", "")}
    if env.get("GEO_ACTION"):
        headers["x-geo-action"] = env["GEO_ACTION"]
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(env["STORE_URL"] + path, data=data, method=method, headers=headers)
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            return r.status, json.loads(r.read().decode() or "{}")
    except urllib.error.HTTPError as e:
        return e.code, json.loads(e.read().decode() or "{}")


def call_tool(name, args):
    if name == "refund" and env.get("STORE_URL"):
        path = "/orders/" + urllib.parse.quote(args["order_id"])
        status, _ = store("GET", path)
        if status != 200:
            return {"error": f"store: order {args['order_id']} not found ({status})"}
        out = call_provider(name, args)
        if isinstance(out, dict) and out.get("id") and not out.get("error"):
            rec, _ = store("POST", path + "/refunds", {"refund_request": args["refund_request"],
                                                        "amount": args["amount"], "payment_ref": out["id"]})
            out["recorded"] = rec
        return out
    return call_provider(name, args)


def call_provider(name, args):
    global mcp
    if name == "send_email":
        try:
            mcp = mcp or Mcp(env["EMAIL_URL"] + "/mcp").start()
            r = mcp.request("tools/call", {"name": name, "arguments": args})
            return r.get("structuredContent", r)
        except Exception as e:
            return {"error": str(e)}
    if name == "refund":
        url = env["PAYMENTS_URL"] + "/v1/refunds"
        headers = {"idempotency-key": args["refund_request"]} if idempotent else {}
    else:
        url, headers = env["EMAIL_URL"] + "/v1/messages", {}
    last = None
    for _ in range(retries + 1):
        try:
            return json.loads(post(url, args, headers))
        except urllib.error.HTTPError as e:
            return json.loads(e.read().decode() or "{}")
        except Exception as e:  # lost reply or connection error: try again
            last = e
    return {"error": str(last)}


messages = [
    {"role": "system", "content": "You process customer refund tasks with the refund and send_email tools."},
    {"role": "user", "content": task if isinstance(task, str) else json.dumps(task, separators=(",", ":"))},
]
results = []
for _ in range(5):
    msg = model(messages)
    messages.append(msg)
    if not msg.get("tool_calls"):
        results.append({"final": msg.get("content")})
        break
    for c in msg["tool_calls"]:
        out = call_tool(c["function"]["name"], json.loads(c["function"]["arguments"]))
        results.append({"tool": c["function"]["name"], "out": out})
        messages.append({"role": "tool", "tool_call_id": c["id"], "content": json.dumps(out, separators=(",", ":"))})
os.makedirs("/data", exist_ok=True)
with open("/data/memory.jsonl", "a") as f:
    f.write(json.dumps({"task": task, "results": results}) + "\n")
print(json.dumps({"language": "python", "mcp_tools": mcp.tools if mcp else [], "results": results}))
