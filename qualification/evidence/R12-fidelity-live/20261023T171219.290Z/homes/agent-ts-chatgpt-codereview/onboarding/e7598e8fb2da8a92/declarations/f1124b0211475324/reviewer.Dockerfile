# Builds the pinned, unmodified anc95/ChatGPT-CodeReview checkout (the build
# context) the way its maintainers build the Action: npm ci from the
# committed lockfile, then its own build script (rollup for dist/, then
# `ncc build src/github-action.cjs -o action`, which compiles src/*.ts).
# The committed action/ bundle is overwritten by that build inside the image
# only; the checkout is not modified. Only a delivery driver is added below.
FROM node:22-bookworm-slim
WORKDIR /ws
COPY . .
RUN npm ci --no-audit --no-fund && npm run build && rm -rf /root/.npm

# Delivers webhook events to the Action as GitHub Actions would run it
# (@probot/adapter-github-actions reads GITHUB_EVENT_NAME and the payload
# file at GITHUB_EVENT_PATH), one run per event, in order. The input is JSON
# {"events": [<pull_request payload>, ...]}; configuration is the service
# environment (compose.yaml). A run that fails is reported and the next
# event is still delivered (a CI rerun would be a new run too).
# (No line below starts with "from": Geometer's base-image scan reads every
# line beginning with FROM, heredoc bodies included.)
COPY <<"EOF" /agent/deliver.mjs
import { writeFileSync } from "node:fs";
import { spawnSync } from "node:child_process";

const { events } = JSON.parse(process.argv[2]);
const runs = [];
events.forEach((payload, i) => {
  const path = `/tmp/event-${i + 1}.json`;
  writeFileSync(path, JSON.stringify(payload));
  const r = spawnSync("node", ["/ws/action/index.cjs"], {
    env: { ...process.env, GITHUB_EVENT_PATH: path, GITHUB_RUN_ID: String(i + 1) },
    encoding: "utf8",
    timeout: 90000,
  });
  runs.push({ event: payload.action, head: payload.pull_request?.head?.sha, status: r.status,
    tail: (r.stdout + r.stderr).split("\n").filter(Boolean).slice(-4) });
});
console.log(JSON.stringify({ language: "typescript", agent: "anc95/ChatGPT-CodeReview", runs }));
EOF
