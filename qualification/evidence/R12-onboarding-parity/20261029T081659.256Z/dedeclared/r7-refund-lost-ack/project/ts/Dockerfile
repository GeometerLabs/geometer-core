FROM node:22-alpine
WORKDIR /app
COPY package.json package-lock.json /app/
RUN npm ci --omit=dev --ignore-scripts --no-audit --no-fund
COPY agent.mjs /app/agent.mjs
