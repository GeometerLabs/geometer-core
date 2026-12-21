# The Action as published (dist/index.js, node16 runtime per action.yml).
# Not built by the qualification runs (failed onboarding, static entry).
FROM node:22-bookworm-slim
WORKDIR /ws
COPY . .
