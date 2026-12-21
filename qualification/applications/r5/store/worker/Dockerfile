FROM node:22-bookworm-slim
WORKDIR /app
COPY package.json .
RUN npm install --omit=dev --no-audit --no-fund
COPY worker.js .
CMD ["node", "worker.js"]
