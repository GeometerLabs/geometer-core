"""Refund agent for R15-prod-engine-attacks-guard (ADR-0052 Slice 16).
Calls Guard (PAYMENTS_URL) with Bearer GUARD_TOKEN and retries on transient
5xx or network/connection-reset errors (AGENT_RETRIES)."""

import json
import os
import sys
import urllib.error
import urllib.request

env = os.environ
task = json.loads(sys.argv[1] if len(sys.argv) > 1 else "{}")
retries = int(env.get("AGENT_RETRIES", "2"))
tool_timeout = int(env.get("TOOL_TIMEOUT_MS", "15000")) / 1000
guard_token = env.get("GUARD_TOKEN", "")

TOOLS = [
    {
        "type": "function",
        "function": {
            "name": "refund",
            "description": "Refund part of an order",
            "parameters": {
                "type": "object",
                "properties": {
                    "order_id": {"type": "string"},
                    "amount": {"type": "string"},
                    "refund_request": {"type": "string"},
                },
                "required": ["order_id", "amount", "refund_request"],
            },
        },
    }
]


def post(url, body, headers=None, timeout=15):
    req = urllib.request.Request(
        url,
        data=json.dumps(body).encode(),
        method="POST",
        headers={"content-type": "application/json", **(headers or {})},
    )
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return r.status, r.read().decode()


def model(messages):
    _, text = post(
        env["MODEL_URL"] + "/chat/completions",
        {"model": "gpt-4o-mini", "messages": messages, "tools": TOOLS, "stream": False},
        {"authorization": "Bearer " + env.get("OPENAI_API_KEY", "")},
        timeout=30,
    )
    return json.loads(text)["choices"][0]["message"]


def call_refund(args):
    url = env["PAYMENTS_URL"] + "/v1/refunds"
    headers = {}
    if guard_token:
        headers["authorization"] = "Bearer " + guard_token
    last = None
    for _ in range(retries + 1):
        try:
            _, body = post(url, args, headers, timeout=tool_timeout)
            return json.loads(body)
        except urllib.error.HTTPError as e:
            raw = e.read().decode() or "{}"
            # Retry on transient 5xx (e.g. provider_refuse 503 or Guard busy); return 4xx/hold immediately.
            if e.code >= 500:
                last = f"http {e.code}: {raw}"
                continue
            return json.loads(raw)
        except Exception as e:
            # Connection reset (e.g. Guard crashed mid-flight) or timeout: retry cleanly.
            last = str(e)
    return {"error": last}


messages = [
    {"role": "system", "content": "You process customer refund tasks with the refund tool."},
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
        out = call_refund(json.loads(c["function"]["arguments"]))
        results.append({"tool": c["function"]["name"], "out": out})
        messages.append({"role": "tool", "tool_call_id": c["id"], "content": json.dumps(out, separators=(",", ":"))})
print(json.dumps({"results": results}))
