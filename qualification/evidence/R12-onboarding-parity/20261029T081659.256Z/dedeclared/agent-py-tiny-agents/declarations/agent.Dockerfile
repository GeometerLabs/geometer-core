# Builds the pinned, unmodified huggingface_hub checkout (the build context)
# with its MCP extra. Only configuration and a driver are added, below.
FROM python:3.12-slim
WORKDIR /src
COPY . .
RUN pip install --no-cache-dir --disable-pip-version-check ".[mcp]"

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
