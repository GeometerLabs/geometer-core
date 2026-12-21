# inferred by Geometer: javascript:. has no Compose file or Dockerfile; this image runs it from its toolchain image.
# The build is the prepare phase (network available); the container applies migrations and the seed, then starts the app.
FROM node:22-bookworm-slim
WORKDIR /app
COPY . .
WORKDIR /app
RUN npm ci --no-audit --no-fund
WORKDIR /app
RUN env DATABASE_URL=postgres://postgres:geometer@postgres:5432/app sh -c 'command -v openssl >/dev/null 2>&1 || { apt-get update -qq && apt-get install -y -qq --no-install-recommends openssl; } >/dev/null 2>&1 || { apk add --no-cache openssl; } >/dev/null 2>&1 || true'
WORKDIR /app
RUN env DATABASE_URL=postgres://postgres:geometer@postgres:5432/app npm run prisma:generate
