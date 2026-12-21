# Builds the pinned, unmodified huggingface.js checkout (the build context) as
# its CI does (.github/workflows/test.yml): corepack pnpm, frozen per-package
# lockfiles, the root workspace (its build tools and the vitest types the
# packages' builds compile against), then the tiny-agents package and its
# workspace dependencies. A slimmer install of only the four build tools fails:
# packages/tasks' build type-checks its spec files, which import vitest. The
# package store is removed in the same layer to bound the image size on a shared
# host. Only configuration and a driver are added, below.
FROM node:22-bookworm-slim
WORKDIR /ws
COPY . .
RUN npm install -g corepack@latest && corepack enable \
 && pnpm install --frozen-lockfile --filter . \
 && pnpm install --frozen-lockfile --filter "@huggingface/tiny-agents..." \
 && pnpm --filter "@huggingface/tiny-agents..." build \
 && rm -rf "$(pnpm store path)" /root/.cache /root/.npm

# The agent's configuration, as a user writes it (tiny-agents agent.json): an
# OpenAI-compatible model endpoint and one MCP server over streamable HTTP, at
# hostnames Geometer's tool world answers. The key is a test value.
COPY <<"EOF" /agent/agent.json
{"model": "scripted", "endpointUrl": "http://model.example/v1", "apiKey": "sk-test-corpus-agent",
 "servers": [{"type": "http", "url": "http://tools.example/mcp"}]}
EOF

# One task through the documented programmatic API (README "Advanced:
# Programmatic Usage": new Agent, loadTools, then the agent's own run loop),
# with the CLI's server formatting (src/cli.ts). The input is JSON: a string is
# the user's request as is; an object is sent as compact JSON text.
COPY <<"EOF" /agent/drive.mjs
import { readFileSync } from "node:fs";
import { Agent } from "/ws/packages/tiny-agents/dist/index.mjs";

const cfg = JSON.parse(readFileSync("/agent/agent.json", "utf8"));
const task = JSON.parse(process.argv[2]);
const text = typeof task === "string" ? task : JSON.stringify(task);
const servers = cfg.servers.map((s) => ({
  type: s.type,
  config: { url: s.url, options: { requestInit: { headers: s.headers } } },
}));
const agent = new Agent({ endpointUrl: cfg.endpointUrl, model: cfg.model, apiKey: cfg.apiKey, servers });
await agent.loadTools();
const tools = agent.availableTools.map((t) => t.function.name);
const results = [];
for await (const chunk of agent.run(text)) {
  if (!("choices" in chunk)) {
    results.push({ tool: chunk.name, out: chunk.content });
  }
}
await agent.cleanup();
console.log(JSON.stringify({ language: "typescript", agent: "huggingface.js tiny-agents", mcp_tools: tools, results }));
EOF
