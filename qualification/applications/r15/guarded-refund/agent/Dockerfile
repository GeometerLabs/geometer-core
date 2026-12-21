FROM python:3.12-slim
WORKDIR /app
COPY agent.py /app/agent.py
CMD ["sh", "-c", "trap 'exit 0' TERM; sleep infinity & wait"]
