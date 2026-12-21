# Variant of ../agent-py-tiny-agents for the zero-configuration MCP tool-list run (ADR-0025): the same pinned,
# unmodified huggingface_hub checkout, plus a project-owned MCP server the project declares in its tooling
# configuration (/agent/mcp.json, the file editors read) next to the agent's own URL server. Geometer may start
# that stdio server, inside the sandbox only, to list its tools. Qualification-owned; not part of the checkout.
FROM python:3.12-slim
WORKDIR /src
COPY . .
RUN pip install --no-cache-dir --disable-pip-version-check ".[mcp]"

# A dependency-free MCP server over stdio (JSON lines), with annotations, and the tooling configuration that
# declares it. It only answers the protocol: tools/call is not served (the tool world answers the agent's calls).
COPY <<"EOF" /agent/mcp.json
{"mcpServers": {"support": {"command": "python3", "args": ["/agent/support_server.py"]}}}
EOF
COPY <<"EOF" /agent/support_server.py
import json
import sys

TOOLS = [
    {"name": "get_order", "description": "Look up an order", "inputSchema": {"type": "object",
     "properties": {"order_id": {"type": "string"}}, "required": ["order_id"]}, "annotations": {"readOnlyHint": True}},
    {"name": "refund", "description": "Refund an order", "inputSchema": {"type": "object",
     "properties": {"order_id": {"type": "string"}, "amount": {"type": "string"}, "refund_request": {"type": "string"}},
     "required": ["order_id", "amount", "refund_request"]}, "annotations": {"readOnlyHint": False, "destructiveHint": True}},
    {"name": "send_email", "description": "Send an email", "inputSchema": {"type": "object",
     "properties": {"to": {"type": "string"}, "subject": {"type": "string"}, "body": {"type": "string"}}, "required": ["to"]},
     "annotations": {"readOnlyHint": False}},
]

for line in sys.stdin:
    try:
        m = json.loads(line)
    except ValueError:
        continue
    if "id" not in m:
        continue
    if m.get("method") == "initialize":
        r = {"protocolVersion": "2024-11-05", "capabilities": {"tools": {}}, "serverInfo": {"name": "support", "version": "1"}}
    elif m.get("method") == "tools/list":
        r = {"tools": TOOLS}
    else:
        r = {}
    print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": r}), flush=True)
EOF

# The agent's configuration, as a user writes it (tiny-agents agent.json): an
# OpenAI-compatible model endpoint and one MCP server over streamable HTTP, at
# hostnames Geometer's tool world answers. The key is a test value.
COPY <<"EOF" /agent/agent.json
{"model": "scripted", "endpointUrl": "http://model.example/v1", "apiKey": "sk-test-corpus-agent",
 "servers": [{"type": "http", "url": "http://tools.example/mcp"}]}
EOF

# One task through the documented programmatic API (huggingface_hub.Agent:
# load_tools, then the agent's own run loop). The `tiny-agents run` CLI is not
# used: on a closed stdin its prompt returns "" forever on UNIX, so a piped
# task never ends (see workloads.toml). The input is JSON: a string is the
# user's request as is; an object is sent as compact JSON text.
# (No line below starts with "from": Geometer's base-image scan reads every
# line beginning with FROM, heredoc bodies included.)
COPY <<"EOF" /agent/drive.py
import asyncio
import json
import sys

import huggingface_hub


async def main():
    cfg = json.load(open("/agent/agent.json"))
    task = json.loads(sys.argv[1])
    text = task if isinstance(task, str) else json.dumps(task, separators=(",", ":"))
    results = []
    async with huggingface_hub.Agent(model=cfg.get("model"), base_url=cfg.get("endpointUrl"),
                                     api_key=cfg.get("apiKey"), provider=cfg.get("provider"),
                                     servers=cfg["servers"]) as agent:
        await agent.load_tools()
        tools = [t.function.name for t in agent.available_tools]
        async for chunk in agent.run(text):
            if not hasattr(chunk, "choices"):
                results.append({"tool": chunk.name, "out": chunk.content})
    print(json.dumps({"language": "python", "agent": "huggingface_hub tiny-agents", "mcp_tools": tools,
                      "results": results}))


asyncio.run(main())
EOF
