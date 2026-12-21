# inferred by Geometer: action.yml is a node20 GitHub Action, run as Actions runs it (node dist/index.js).
FROM node:20-slim
WORKDIR /action
COPY . .
