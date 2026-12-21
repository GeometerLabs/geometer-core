# inferred by Geometer: action.yml is a node16 GitHub Action, run as Actions runs it (node dist/index.js).
FROM node:16-slim
WORKDIR /action
COPY . .
