FROM node:22-bookworm-slim
WORKDIR /app
RUN npm install --no-audit --no-fund --omit=dev @octokit/rest@21.1.1
COPY clients.mjs /app/clients.mjs
