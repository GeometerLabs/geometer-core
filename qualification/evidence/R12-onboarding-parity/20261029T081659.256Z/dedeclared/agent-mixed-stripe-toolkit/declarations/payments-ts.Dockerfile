# The toolkit's pnpm workspace (the package and its examples), built from the
# pinned source. Not built by the qualification runs (static entry).
FROM node:22-bookworm-slim
WORKDIR /ws
COPY . .
RUN corepack enable && pnpm install --frozen-lockfile && pnpm run build
