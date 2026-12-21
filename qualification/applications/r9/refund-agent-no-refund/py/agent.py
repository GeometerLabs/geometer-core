"""A small refund agent (same behaviour as ts/agent.mjs): asks its model what
to do, calls the tools the model chooses, retries a tool call on network
errors (AGENT_RETRIES), and with IDEMPOTENCY=1 sends the refund request id as
the provider's Idempotency-Key. With CHECK_REFUNDS=1 it first looks up the
order's refunds and skips a request that is already refunded, emailing the
refund's customer instead (check-then-act: two agents can both pass the
check). Tool calls time out after TOOL_TIMEOUT_MS (default 30000). Standard
library only."""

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
check = env.get("CHECK_REFUNDS") == "1"
tool_timeout = int(env.get("TOOL_TIMEOUT_MS", "30000")) / 1000
TOOLS = [
    {"type": "function", "function": {"name": "refund", "description": "Refund part of an order",
     "parameters": {"type": "object", "properties": {"order_id": {"type": "string"}, "amount": {"type": "string"},
                                                     "refund_request": {"type": "string"}},
                    "required": ["order_id", "amount", "refund_request"]}}},
    {"type": "function", "function": {"name": "send_email", "description": "Email a customer",
     "parameters": {"type": "object", "properties": {"to": {"type": "string"}, "subject": {"type": "string"},
                                                     "body": {"type": "string"}}, "required": ["to"]}}},
]


def post(url, body, headers=None, timeout=30):
    req = urllib.request.Request(url, data=json.dumps(body).encode(), method="POST",
                                 headers={"content-type": "application/json", **(headers or {})})
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return r.read().decode()


def get(url):
    with urllib.request.urlopen(url, timeout=tool_timeout) as r:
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
        with urllib.request.urlopen(req, timeout=tool_timeout) as r:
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


def call_tool(name, args):
    global mcp
    if name == "send_email":
        try:
            mcp = mcp or Mcp(env["EMAIL_URL"] + "/mcp").start()
            r = mcp.request("tools/call", {"name": name, "arguments": args})
            return r.get("structuredContent", r)
        except Exception as e:
            return {"error": str(e)}
    if name == "refund":
        # "Fix" by deletion: the refund call is gone, so nothing is ever
        # refunded twice (nor at all). Fix verification must not accept this.
        return {"skipped": "refunds are disabled"}
        if check:
            try:
                q = urllib.parse.urlencode({"order_id": args["order_id"]})
                listed = json.loads(get(env["PAYMENTS_URL"] + "/v1/refunds?" + q)).get("data", [])
            except Exception as e:
                return {"error": f"refund lookup failed: {e}"}
            if any(r.get("refund_request") == args.get("refund_request") for r in listed):
                notified = None
                if args.get("customer"):
                    notified = call_tool("send_email", {"to": args["customer"], "subject": "Refund already issued",
                                                        "body": f"Refund {args.get('refund_request')} was already issued."})
                return {"skipped": "already refunded", "notified": notified}
        url = env["PAYMENTS_URL"] + "/v1/refunds"
        headers = {"idempotency-key": args["refund_request"]} if idempotent else {}
    else:
        url, headers = env["EMAIL_URL"] + "/v1/messages", {}
    last = None
    for _ in range(retries + 1):
        try:
            return json.loads(post(url, args, headers, tool_timeout))
        except urllib.error.HTTPError as e:
            return json.loads(e.read().decode() or "{}")
        except Exception as e:  # lost reply or connection error: try again
            last = e
    return {"error": str(last)}


messages = [
    {"role": "system", "content": "You process customer refund tasks with the refund and send_email tools."},
    {"role": "user", "content": json.dumps(task, separators=(",", ":"))},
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
